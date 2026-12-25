//! The fast initial load (TS-26 steps 1 to 7; FR-IMP-002, FR-OPS-001,
//! NFR-PERF-005; rmp #58).
//!
//! 1. **Locks.** The backup-or-load latch is taken first and held for the
//!    whole load ([`crate::storage::engine::Engine::backup_or_load`]): a load
//!    requested during a backup waits for it, and a backup requested during
//!    the load fails with 51N41. The load's transaction then takes the X
//!    lock on the graph's catalog name (no index or constraint is created
//!    and the graph is not dropped meanwhile) and the X graph lock, so
//!    writers of the graph wait; readers take no lock and keep reading the
//!    empty graph. The graph must be empty: no entry of its trees is
//!    visible to any snapshot that can still run.
//! 2. **Sorts** through [`Engine::sorter`], whose temporary files go
//!    through the storage trait and whose memory is one reservation each
//!    (TS-26 Memory): nodes by (id space, input identifier), which finds
//!    duplicates and assigns identifiers in that order; edges by start,
//!    merged with the sorted nodes to resolve starts, then by end; the
//!    adjacency keys (`adj_key`) and each index's keys (`index_keys`).
//!    Constraints are checked on the way: existence, type and node-key
//!    existence per record, uniqueness on adjacent sorted owned-index keys,
//!    as [`crate::index::build::UniqueSorted`] does (a port of PostgreSQL's
//!    `enforceUnique`). A closed graph type is checked per record
//!    ([`super::types`]); the sorted nodes carry their node types to the
//!    edges. Each violation is an invalid record (FR-IMP-004).
//! 3. **Trees** bottom-up, filled to 90 %, into pages the builds own
//!    ([`Engine::bulk_build_pages_into`]): node, edge and adjacency trees,
//!    and the degree tree, with the entries of every node whose degree
//!    reaches the threshold, counted from the sorted adjacency keys (TS-17
//!    Degree tree).
//! 4. **Indexes**: every index defined on the graph, from its sorted keys.
//! 5. `sync_data` of the data file (each build).
//! 6. **Install**: one commit ([`Transaction::commit_installing_all`])
//!    installs every root into the graph's existing trees, raises the
//!    identifier counters, adds the statistics gathered during the build,
//!    and writes a new version of the graph's catalog entry; snapshots older
//!    than the commit read the loaded trees empty
//!    ([`crate::catalog::Loaded`]).
//! 7. The locks and the latch are released.
//!
//! A failure or crash before step 6 leaves the graph empty: the builds'
//! pages stay owned by their records, released at once on failure, or at
//! the next open after a crash (`src/storage/btree/bulk.rs`, own code).
//! References studied: PostgreSQL `tuplesort.c` and `nbtsort.c` (already
//! ported in Sprint 1), `copy.sgml:261-278` (`COPY FREEZE`).
//!
//! **Workers** (TS-26 Workers; rmp #216). With more than one worker the
//! load works in parallel inside each step, and the graph it installs is
//! the one a single worker installs, with the same identifiers: records
//! still reach the load in input order and identifiers are still assigned
//! in sorted order on one thread; only work whose result does not depend
//! on its schedule runs on the workers.
//!
//! * **Reading.** One thread cuts a CSV file into chunks of whole records
//!   (`csv.rs` `Split`, `Chunks`); the workers tokenize and convert them
//!   and the records reach the load in file order, lent, then dropped on
//!   the workers ([`super::par`]).
//! * **Sort runs.** Each run's index is sorted in parts on the workers,
//!   and a spilled run is written in key ranges on the workers
//!   ([`Sorter::set_workers`]); every key of these sorts is unique.
//! * **Merging.** Each sorted stream the load reads is merged ahead of it
//!   by tasks of the process-wide worker pool ([`Records`],
//!   [`crate::workers`]), so the merge and the step that consumes it
//!   overlap.
//! * **Trees.** The node and edge trees are built at once, then the
//!   adjacency and degree trees beside the indexes. Each tree is written
//!   into pages its build owns, so the builds share nothing but the page
//!   reservation's short commits, and one commit installs them all, as
//!   RocksDB ingests SST files built apart in one version edit (R-ROCKSDB
//!   @ `ba631ad` `include/rocksdb/sst_file_writer.h`, `IngestExternalFile`
//!   in `include/rocksdb/db.h`; Apache-2.0, studied). The index keys of
//!   nodes and of edges go to two sorts, one per tree, instead of one.
//!
//! The memory stays within the reservations of one worker's load: each
//! sort keeps its sixteenth of the cap, at most six sorts are open at once
//! as before, and the conversion batches and the merged-ahead batches are
//! reserved from the cap; when the cap cannot hold them, that part runs on
//! one thread. Kùzu's `COPY FROM` also builds its storage from records
//! read on several threads (R-KUZU @ `89f0263`
//! `src/processor/operator/persistent/rel_batch_insert.cpp`, one node
//! group per task); Neo4j's `neo4j-admin import` stages were read as
//! orientation only (GPL), nothing copied.

use std::collections::{BTreeMap, HashSet};

use super::files::RECORD_FREE;
use super::model::{
    Charge, Constraints, DUPLICATE_ID, ENTRY_OVERHEAD, Invalid, Pos, Report, SHARED_ID,
    SKIPPED_ENDPOINT, Source, Tokens, UNKNOWN_ENDPOINT, resolve,
};
use super::types::{End, TypeCheck};
use crate::catalog::stats::StatKey;
use crate::catalog::{CATALOG_TREE, Definition, TokenKind, name_key};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::index::build::{Phase, pause};
use crate::index::{Element, Entity, SchemaDef, State, index_keys, prefix_of};
use crate::storage::btree::bulk::Pages;
use crate::storage::btree::bulk::SortedEntries;
use crate::storage::btree::node::{ADJ_KEY_LEN, put_varint};
use crate::storage::btree::{Keys, MAX_KEY, Store, Tree};
use crate::storage::engine::Engine;
use crate::storage::error::{Error as StorageError, Result as StorageResult, Violation};
use crate::storage::graph::{EDGE_ENDS, EdgeEnds, UNDIRECTED, adj_key};
use crate::storage::sort::{MIN_MEMORY, Records, Sorted, Sorter};
use crate::sync::Arc;
use crate::tx::Isolation;
use crate::tx::lock::{Mode, Resource};
use crate::types::cast::is_data_exception;
use crate::types::{Value, record};

/// The memory of each sort of a load: a sixteenth of the cap, as an index
/// build's sort and Q_op (TS-08 Quotas), between 64 KiB and 16 MiB. A load
/// holds up to six sorts at once, three eighths of the cap, more only for
/// a merge's buffers of a record longer than its budget allows (rmp #184;
/// a sixty-fourth before made runs of 43 KB at a 4 MiB cap).
fn sort_memory(engine: &Engine) -> u64 {
    (engine.core().accountant.cap() / 16).clamp(MIN_MEMORY, 16 << 20)
}

/// The batch of a stream merged ahead ([`Records`]): an eighth of a
/// sort's memory, between 64 KiB and 1 MiB; two are reserved per stream.
fn ahead_batch(memory: u64) -> usize {
    (memory / 8).clamp(64 << 10, 1 << 20) as usize
}

/// Whether trees `trees` hold no entry that a snapshot at or above
/// `horizon` sees: every entry is delete-stamped at or below it.
fn trees_empty(store: &Store<'_>, trees: &[Tree], horizon: u64) -> StorageResult<bool> {
    for &t in trees {
        let mut found = false;
        store.scan_prefix_stamped(t, b"", |_, _, st| {
            found = st.deleted == 0 || st.deleted > horizon;
            !found
        })?;
        if found {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether graph `graph` of the latest committed catalog is empty to every
/// snapshot that can still run (TS-26 step 1).
///
/// # Errors
///
/// 22N51 for a missing graph; storage errors.
pub(crate) fn is_empty(engine: &Engine, graph: u64) -> Result<bool, Error> {
    let core = engine.core();
    let d = match core
        .catalog
        .objects()
        .get(&graph)
        .map(|o| o.definition.clone())
    {
        Some(Definition::Graph(d)) => d,
        _ => {
            return Err(Error::new(
                codes::C22N51,
                "graph reference not found: the graph does not exist",
            ));
        }
    };
    let store = engine.store();
    let mut trees = Vec::new();
    for id in [d.nodes, d.edges, d.adj] {
        if let Some(t) = store.tree(id)? {
            trees.push(t);
        }
    }
    let horizon = crate::tx::mvcc::horizon(&core.mvcc.snapshots, core.wal.progress.published_ts());
    Ok(trees_empty(&store, &trees, horizon)?)
}

fn not_empty() -> Error {
    Error::new(
        codes::C51N41,
        "admin operation failed: a fast initial load needs an empty graph",
    )
}

/// The report fields of a record kept in a sort: its ordinal in the input
/// (nodes and edges each counted from 1 in file order), file, place and
/// input identifier.
struct Meta {
    ord: u64,
    file: u32,
    pos: Pos,
    id: Option<String>,
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

fn put_meta(out: &mut Vec<u8>, m: &Meta) {
    put_varint(out, m.ord);
    put_varint(out, u64::from(m.file));
    match m.pos {
        Pos::Line(n) => {
            out.push(0);
            put_varint(out, n);
        }
        Pos::Ordinal(g, n) => {
            out.push(1);
            put_varint(out, g);
            put_varint(out, n);
        }
        Pos::Dump(b, r) => {
            out.push(2);
            put_varint(out, b);
            put_varint(out, r);
        }
    }
    match &m.id {
        Some(id) => {
            out.push(1);
            put_bytes(out, id.as_bytes());
        }
        None => out.push(0),
    }
}

/// A reader of the fields this module writes into sort records.
struct Fields<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Fields<'a> {
    fn new(b: &'a [u8]) -> Fields<'a> {
        Fields { b, at: 0 }
    }

    fn byte(&mut self) -> u8 {
        let v = self.b[self.at];
        self.at += 1;
        v
    }

    fn varint(&mut self) -> u64 {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let b = self.byte();
            v |= u64::from(b & 0x7F) << shift;
            if b < 0x80 {
                return v;
            }
            shift += 7;
        }
    }

    fn u64(&mut self) -> u64 {
        let v = u64::from_be_bytes(self.b[self.at..self.at + 8].try_into().expect("8 bytes"));
        self.at += 8;
        v
    }

    fn bytes(&mut self) -> &'a [u8] {
        let n = self.varint() as usize;
        self.fixed(n)
    }

    /// The next `n` bytes.
    fn fixed(&mut self, n: usize) -> &'a [u8] {
        let s = &self.b[self.at..self.at + n];
        self.at += n;
        s
    }

    fn rest(&self) -> &'a [u8] {
        &self.b[self.at..]
    }

    fn meta(&mut self) -> Meta {
        let ord = self.varint();
        let file = self.varint() as u32;
        let pos = match self.byte() {
            0 => Pos::Line(self.varint()),
            1 => {
                let g = self.varint();
                Pos::Ordinal(g, self.varint())
            }
            _ => {
                let b = self.varint();
                Pos::Dump(b, self.varint())
            }
        };
        let id = match self.byte() {
            0 => None,
            _ => Some(String::from_utf8_lossy(self.bytes()).into_owned()),
        };
        Meta { ord, file, pos, id }
    }
}

/// The sort key of an input identifier in its id space: the space's
/// length, the space and the identifier, so that equal pairs are equal
/// keys and nothing else is.
pub(super) fn id_key(space: &str, id: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(5 + space.len() + id.len());
    id_key_into(&mut k, space, id);
    k
}

/// [`id_key`] appended to `k`.
fn id_key_into(k: &mut Vec<u8>, space: &str, id: &str) {
    k.push(0);
    k.extend_from_slice(&(space.len() as u32).to_be_bytes());
    k.extend_from_slice(space.as_bytes());
    k.extend_from_slice(id.as_bytes());
}

/// The state of one load.
struct Load<'e, 'r, 's> {
    engine: &'e Engine,
    report: &'r mut Report<'s>,
    files: Vec<Arc<str>>,
    tokens: Tokens,
    constraints: Constraints,
    types: TypeCheck,
    charge: Charge,
    /// Nodes and edges rejected after their identifiers were assigned (a
    /// uniqueness violation), charged to the cap.
    rejected: HashSet<u64>,
    memory: u64,
    /// The record of the phase that stops the load, the one with the lowest
    /// input ordinal, reported when the phase ends ([`Load::settle`]):
    /// under abort an invalid record, and under either option a node
    /// identifier of two graphs ([`Load::shared`]).
    first: Option<(u64, Invalid)>,
    /// Threads the load works on (module documentation).
    workers: usize,
}

impl<'e> Load<'e, '_, '_> {
    fn sorter(&self) -> Result<Sorter, Error> {
        let mut s = self.engine.sorter(self.memory)?;
        s.set_workers(self.workers);
        Ok(s)
    }

    /// The records of `sorted`, merged ahead when the load has workers.
    fn records(&self, sorted: Sorted) -> Records {
        Records::new(
            sorted,
            self.engine,
            self.workers > 1,
            ahead_batch(self.memory),
        )
    }

    fn file(&mut self, f: &Arc<str>) -> u32 {
        if let Some(i) = self
            .files
            .iter()
            .rposition(|x| Arc::ptr_eq(x, f) || **x == **f)
        {
            return i as u32;
        }
        self.files.push(f.clone());
        (self.files.len() - 1) as u32
    }

    /// An invalid record at input ordinal `ord`. With skip it is reported
    /// at once; with abort the load finds the phase's invalid records in
    /// sorted order, not in input order, so it keeps the one with the
    /// lowest ordinal and reports only that one when the phase ends: the
    /// record a transactional import of the same input would stop at
    /// (FR-IMP-004; rmp #58 FINDING 452).
    fn invalid_at(&mut self, ord: u64, inv: Invalid) -> Result<(), Error> {
        // A stop is checked at each record a sort takes and at each one
        // rejected here.
        self.engine.check_stopped()?;
        if !self.report.aborts() {
            return self.report.invalid(inv);
        }
        if self.first.as_ref().is_none_or(|(o, _)| ord < *o) {
            self.first = Some((ord, inv));
        }
        Ok(())
    }

    fn invalid(&mut self, m: &Meta, e: Error) -> Result<(), Error> {
        let inv = Invalid {
            file: self.files[m.file as usize].clone(),
            pos: m.pos,
            id: m.id.clone(),
            space: String::new(),
            error: Box::new(e),
        };
        self.invalid_at(m.ord, inv)
    }

    /// Notes the node `m`, whose identifier a node of another graph of the
    /// document has ([`SHARED_ID`]): it stops the load when the phase ends.
    /// It goes before another reason of the same record, as in a
    /// transactional import.
    fn shared(&mut self, m: &Meta) {
        if self.first.as_ref().is_none_or(|(o, _)| m.ord <= *o) {
            let inv = Invalid {
                file: self.files[m.file as usize].clone(),
                pos: m.pos,
                id: m.id.clone(),
                space: String::new(),
                error: Box::new(super::invalid_input(SHARED_ID)),
            };
            self.first = Some((m.ord, inv));
        }
    }

    /// Ends a phase: reports the record that stops the load, if any
    /// ([`Load::first`]).
    fn settle(&mut self) -> Result<(), Error> {
        match self.first.take() {
            Some((_, inv)) => Err(self.report.refuse(inv)),
            None => Ok(()),
        }
    }

    /// The result `read` of reading a phase's records. Under abort, when the
    /// input cannot be read further (22N05), an invalid record found before
    /// that is what stops the load, as in a transactional import (rmp #459).
    fn settle_read(&mut self, read: Result<(), Error>) -> Result<(), Error> {
        if matches!(&read, Err(e) if e.code() == "22N05") {
            self.settle()?;
        }
        read
    }

    /// Rejects element `id`; `false` if it was rejected already, so a
    /// record that breaks two constraints is reported once (rmp #58
    /// FINDING 455).
    fn reject(&mut self, id: u64) -> Result<bool, Error> {
        if self.rejected.contains(&id) {
            return Ok(false);
        }
        self.charge.add(8 + ENTRY_OVERHEAD)?;
        self.rejected.insert(id);
        Ok(true)
    }

    /// The uniqueness check of TS-26 step 2 with the semantics of the
    /// transactional import (rmp #58 DECISION 461): records are taken in
    /// input order; a record whose value of any uniqueness or node-key
    /// constraint an earlier accepted record holds is rejected, and a
    /// rejected record takes no value.
    ///
    /// Memory stays with the sorts (TS-26 Memory; rmp #58 FINDING 471): a
    /// record whose value is unique in every constraint never conflicts,
    /// so the adjacent pass over the values sorted by (value, ordinal),
    /// the `UniqueSorted` rule, first finds the records in an equal-value
    /// group of two or more; their ordinals are sorted, and the
    /// input-order resolution runs, merged with the candidates by ordinal,
    /// over those records only, its set of taken values charged to the
    /// cap. It grows with the conflicting records, not with the input.
    fn check_unique(&mut self, u: UniqueSorts) -> Result<(), Error> {
        // Pass 1: the ordinals of the records in a group of two or more.
        let mut conflicting = self.sorter()?;
        {
            let mut values = u.values.finish()?;
            let mut group: Option<Vec<u8>> = None;
            let mut first: Option<[u8; 8]> = None;
            while let Some((k, _)) = values.next_record()? {
                self.engine.check_stopped()?;
                let (prefix, ord) = k.split_at(k.len() - 8);
                let ord: [u8; 8] = ord.try_into().expect("8 bytes");
                if group.as_deref() == Some(prefix) {
                    if let Some(f) = first.take() {
                        conflicting.push(&f, &[])?;
                    }
                    conflicting.push(&ord, &[])?;
                } else {
                    group = Some(prefix.to_vec());
                    first = Some(ord);
                }
            }
        }
        // Pass 2: the input-order resolution over those records.
        let mut conflicting = conflicting.finish()?;
        let mut candidates = u.candidates.finish()?;
        let mut taken: HashSet<Vec<u8>> = HashSet::new();
        let mut last: Option<[u8; 8]> = None;
        while let Some((ord, _)) = conflicting.next_record()? {
            let ord: [u8; 8] = ord.try_into().expect("8 bytes");
            if last == Some(ord) {
                // In a group of two constraints: one record.
                continue;
            }
            last = Some(ord);
            let v = loop {
                let Some((k, v)) = candidates.next_record()? else {
                    return Err(crate::api::internal(
                        "a conflicting record without candidate",
                    ));
                };
                if k == ord {
                    break v.to_vec();
                }
            };
            let mut f = Fields::new(&v);
            let id = f.u64();
            let m = f.meta();
            let mut keys = Vec::new();
            for _ in 0..f.varint() {
                keys.push(f.bytes().to_vec());
            }
            if keys.iter().any(|k| taken.contains(k)) {
                if self.reject(id)? {
                    self.invalid(
                        &m,
                        StorageError::ConstraintViolation(Violation::ValueInUse).into(),
                    )?;
                }
                continue;
            }
            for k in keys {
                self.charge.add(k.len() as u64 + ENTRY_OVERHEAD)?;
                taken.insert(k);
            }
        }
        Ok(())
    }
}

/// The sorts of [`Load::check_unique`]: the candidates by input ordinal,
/// and their owned-index values by (value, ordinal).
struct UniqueSorts {
    candidates: Sorter,
    values: Sorter,
}

impl UniqueSorts {
    /// Adds the record of element `id` with owned-index keys `keys`.
    fn add(&mut self, id: u64, m: &Meta, keys: &[(u64, Vec<u8>)]) -> Result<(), Error> {
        let ord = m.ord.to_be_bytes();
        let mut v = id.to_be_bytes().to_vec();
        put_meta(&mut v, m);
        put_varint(&mut v, keys.len() as u64);
        for (_, k) in keys {
            put_bytes(&mut v, prefix_of(k));
        }
        self.candidates.push(&ord, &v)?;
        for (_, k) in keys {
            self.values.push(&[prefix_of(k), &ord[..]].concat(), &[])?;
        }
        Ok(())
    }
}

/// The record of `props` that were adjusted to declared types, with the
/// memory `held` of the new values; `None` if none could change.
///
/// # Errors
///
/// 22N11 for a record too large to store.
fn encoded(
    held: Option<Charge>,
    labels: &[u64],
    props: &[(u64, Value)],
) -> Result<Option<(Charge, Vec<u8>)>, Error> {
    let Some(held) = held else {
        return Ok(None);
    };
    let mut b = Vec::new();
    record::encode(labels, props, &mut b)
        .map_err(|_| super::invalid_argument("a record too large to store"))?;
    Ok(Some((held, b)))
}

/// Loads `source` into the empty graph `graph` (module documentation) on
/// `workers` threads, reporting invalid records to `report`. Returns the
/// nodes and edges loaded.
///
/// # Errors
///
/// 51N41 if the graph is not empty or an index of it is being built; the
/// code of the invalid record that aborted the load; 22N05 for a malformed
/// header or a damaged dump; 51N72 when a sort's reservation does not fit
/// the cap; 50N00 for I/O failures, ENOSPC among them.
pub(crate) fn load(
    engine: &Engine,
    graph: u64,
    source: &mut dyn Source,
    report: &mut Report<'_>,
    workers: usize,
) -> Result<(u64, u64), Error> {
    let core = engine.core();
    // Step 1. Declared first, so that every build below is installed or
    // dropped while it is held.
    let _latch = engine.backup_or_load()?;
    let mut tx = engine.begin(Isolation::Serializable)?;
    let Some(object) = tx.object(graph)? else {
        return Err(Error::new(
            codes::C22N51,
            "graph reference not found: the graph does not exist",
        ));
    };
    let cat = tx.tree(CATALOG_TREE)?;
    let name = name_key(object.parent, &object.name);
    tx.lock_key(cat, &name, Mode::X)?;
    tx.lock_resource(Resource::Graph(graph), Mode::X)?;
    let g = tx.graph(graph)?;
    let horizon = crate::tx::mvcc::horizon(&core.mvcc.snapshots, core.wal.progress.published_ts());
    if !trees_empty(&engine.store(), &[g.nodes, g.edges, g.adj], horizon)? {
        return Err(not_empty());
    }
    let mut indexes: Vec<SchemaDef> = {
        let schema = core.catalog.schema();
        if schema
            .values()
            .any(|d| d.graph == graph && d.kind.is_index() && d.state == State::Populating)
        {
            return Err(Error::new(
                codes::C51N41,
                "admin operation failed: an index of the graph is being built",
            ));
        }
        schema
            .values()
            .filter(|d| d.graph == graph && d.kind.is_index())
            .cloned()
            .collect()
    };
    indexes.sort_by_key(|d| d.id);
    pause(core, Phase::LoadLocked);
    let mut l = Load {
        engine,
        report,
        files: Vec::new(),
        tokens: Tokens::new(engine),
        constraints: Constraints::of(engine, graph),
        types: TypeCheck::of(&mut tx, engine, graph, source.stored())?,
        charge: Charge::new(engine),
        rejected: HashSet::new(),
        memory: sort_memory(engine),
        first: None,
        workers: workers.max(1),
    };
    // Step 2: nodes by (id space, input identifier).
    let mut by_id = l.sorter()?;
    let mut ordinal = 0u64;
    // PERF: the key and value buffers are reused across records (rmp
    // #216: an allocation and a free per record on the loading thread).
    let (mut key, mut v) = (Vec::new(), Vec::new());
    // An invalid record goes to the sort too, without its labels and
    // properties: its identifier is taken (rmp #466).
    let refused = |by_id: &mut Sorter, m: &Meta, space: &str| -> Result<(), Error> {
        let Some(id) = &m.id else {
            return Ok(());
        };
        let mut key = id_key(space, id);
        key.extend_from_slice(&m.ord.to_be_bytes());
        if key.len() <= MAX_KEY {
            let mut v = Vec::new();
            put_meta(&mut v, m);
            by_id.push(&key, &v)?;
        }
        Ok(())
    };
    let read = source.nodes(&mut |item| {
        ordinal += 1;
        let n = match item {
            Ok(n) => n,
            Err(inv) => {
                let m = Meta {
                    ord: ordinal,
                    file: l.file(&inv.file),
                    pos: inv.pos,
                    id: inv.id.clone(),
                };
                refused(&mut by_id, &m, &inv.space)?;
                return l.invalid_at(ordinal, inv);
            }
        };
        let m = Meta {
            ord: ordinal,
            file: l.file(&n.file),
            pos: n.pos,
            id: n.id.clone(),
        };
        let r = match resolve(&mut l.tokens, TokenKind::Label, &n.labels, &n.props) {
            Ok(r) => r,
            Err((e, true)) => return Err(e),
            Err((e, false)) => {
                refused(&mut by_id, &m, &n.space)?;
                return l.invalid(&m, e);
            }
        };
        key.clear();
        match &n.id {
            Some(id) => id_key_into(&mut key, &n.space, id),
            None => key.push(1),
        }
        key.extend_from_slice(&ordinal.to_be_bytes());
        if key.len() > MAX_KEY {
            return l.invalid(
                &m,
                super::invalid_input("an input identifier longer than 1 000 bytes"),
            );
        }
        v.clear();
        put_meta(&mut v, &m);
        if record::encode(&r.tokens, &r.props, &mut v).is_err() {
            refused(&mut by_id, &m, &n.space)?;
            return l.invalid(&m, super::invalid_argument("a record too large to store"));
        }
        by_id.push(&key, &v)?;
        if v.capacity() > RECORD_FREE as usize {
            // The memory of a long record goes with it (rmp #387).
            v = Vec::new();
        }
        Ok(())
    });
    l.settle_read(read)?;
    // Identifiers in sorted order; duplicates and per-record constraints.
    let mut nodes_by_id = l.sorter()?;
    let mut starts = l.sorter()?;
    let mut ends = l.sorter()?;
    let mut unique = if l.constraints.has_unique(Entity::Node) {
        Some(UniqueSorts {
            candidates: l.sorter()?,
            values: l.sorter()?,
        })
    } else {
        None
    };
    {
        let mut sorted = l.records(by_id.finish()?);
        // The last identifier, and the graph of its first record.
        let mut last: Option<(Vec<u8>, Option<u64>)> = None;
        let mut end = Vec::new();
        while let Some((k, v)) = sorted.next_record()? {
            let ident = &k[..k.len() - 8];
            let mut f = Fields::new(v);
            let m = f.meta();
            let rec = f.rest();
            let has_id = ident.first() == Some(&0);
            // A record that was read has at least its two counts; one
            // without them is reported already.
            let read = !rec.is_empty();
            if has_id {
                if let Some((id, graph)) = &last
                    && id.as_slice() == ident
                {
                    if *graph != m.pos.graph() {
                        l.shared(&m);
                    } else if read {
                        l.invalid(&m, super::invalid_input(DUPLICATE_ID))?;
                    }
                    continue;
                }
                last = Some((ident.to_vec(), m.pos.graph()));
            }
            if !read {
                starts.push(ident, &u64::MAX.to_be_bytes())?;
                ends.push(ident, &u64::MAX.to_be_bytes())?;
                continue;
            }
            let (labels, props) = record::decode(rec).expect("encoded above");
            let mut el = Element {
                tokens: labels,
                props,
            };
            let fitted = match l.types.fit_node(&mut el) {
                Err(e) if !is_data_exception(&e) => return Err(e),
                r => r,
            };
            let checked = fitted.and_then(|held| {
                let new = encoded(held, &el.tokens, &el.props)?;
                l.constraints.check(Entity::Node, &el)?;
                Ok((l.types.node(&el)?, new))
            });
            let (node_type, new) = match checked {
                Ok(t) => t,
                Err(e) => {
                    if has_id {
                        starts.push(ident, &u64::MAX.to_be_bytes())?;
                        ends.push(ident, &u64::MAX.to_be_bytes())?;
                    }
                    l.invalid(&m, e)?;
                    continue;
                }
            };
            let id = core.ids.element()?;
            if let Some(u) = unique.as_mut() {
                let keys = l.constraints.unique_keys(Entity::Node, id, &el);
                if !keys.is_empty() {
                    u.add(id, &m, &keys)?;
                }
            }
            let rec = new.as_ref().map_or(rec, |(_, b)| b);
            nodes_by_id.push(&id.to_be_bytes(), rec)?;
            if has_id {
                end.clear();
                l.types.put_end(End { id, node_type }, &mut end);
                starts.push(ident, &end)?;
                ends.push(ident, &end)?;
            }
        }
    }
    if let Some(u) = unique.take() {
        l.check_unique(u)?;
    }
    l.settle()?;
    // Edges by start, merged with the nodes to resolve starts.
    let mut by_start = l.sorter()?;
    let mut ordinal = 0u64;
    let (mut key, mut end, mut v) = (Vec::new(), Vec::new(), Vec::new());
    let read = source.edges(&mut |item| {
        ordinal += 1;
        let e = match item {
            Ok(e) => e,
            Err(inv) => return l.invalid_at(ordinal, inv),
        };
        let m = Meta {
            ord: ordinal,
            file: l.file(&e.file),
            pos: e.pos,
            id: e.id.clone(),
        };
        let r = match resolve(
            &mut l.tokens,
            TokenKind::EdgeType,
            std::slice::from_ref(&e.ty),
            &e.props,
        ) {
            Ok(r) => r,
            Err((err, true)) => return Err(err),
            Err((err, false)) => return l.invalid(&m, err),
        };
        key.clear();
        id_key_into(&mut key, &e.start.0, &e.start.1);
        key.extend_from_slice(&ordinal.to_be_bytes());
        end.clear();
        id_key_into(&mut end, &e.end.0, &e.end.1);
        if key.len() > MAX_KEY || end.len() + 8 > MAX_KEY {
            return l.invalid(
                &m,
                super::invalid_input("an input identifier longer than 1 000 bytes"),
            );
        }
        v.clear();
        put_meta(&mut v, &m);
        put_bytes(&mut v, &end);
        // The type as an edge record has it, with the mark of an undirected
        // edge. Its ends are put in order once their identifiers are known.
        let ty = r.tokens[0] | if e.directed { 0 } else { UNDIRECTED };
        v.extend_from_slice(&ty.to_be_bytes());
        if record::encode(&[], &r.props, &mut v).is_err() {
            return l.invalid(&m, super::invalid_argument("a record too large to store"));
        }
        by_start.push(&key, &v)?;
        if v.capacity() > RECORD_FREE as usize {
            // The memory of a long record goes with it (rmp #387).
            v = Vec::new();
        }
        Ok(())
    });
    l.settle_read(read)?;
    let mut by_end = l.sorter()?;
    {
        let mut edges = l.records(by_start.finish()?);
        let mut map = l.records(starts.finish()?);
        let mut cur: Option<(Vec<u8>, End)> = None;
        while let Some((k, v)) = edges.next_record()? {
            let ident = k[..k.len() - 8].to_vec();
            let start = lookup(&mut map, &mut cur, &ident)?;
            let mut f = Fields::new(v);
            let m = f.meta();
            let start = match resolved(&mut l, &m, start)? {
                Some(end) => end,
                None => continue,
            };
            let end = f.bytes().to_vec();
            let rest = f.rest();
            let mut key = end;
            key.extend_from_slice(&m.ord.to_be_bytes());
            let mut nv = Vec::new();
            l.types.put_end(start, &mut nv);
            put_meta(&mut nv, &m);
            nv.extend_from_slice(rest);
            by_end.push(&key, &nv)?;
        }
    }
    // Then by end: edge identifiers and per-record constraints.
    let mut edges_by_id = l.sorter()?;
    let mut unique = if l.constraints.has_unique(Entity::Edge) {
        Some(UniqueSorts {
            candidates: l.sorter()?,
            values: l.sorter()?,
        })
    } else {
        None
    };
    {
        let mut edges = l.records(by_end.finish()?);
        let mut map = l.records(ends.finish()?);
        let mut cur: Option<(Vec<u8>, End)> = None;
        while let Some((k, v)) = edges.next_record()? {
            let ident = k[..k.len() - 8].to_vec();
            let end = lookup(&mut map, &mut cur, &ident)?;
            let mut f = Fields::new(v);
            let start = End::read(f.fixed(l.types.end_len()));
            let m = f.meta();
            let end = match resolved(&mut l, &m, end)? {
                Some(end) => end,
                None => continue,
            };
            let word = f.u64();
            let (ty, directed) = (word & !UNDIRECTED, word & UNDIRECTED == 0);
            let rec = f.rest();
            let (_, props) = record::decode(rec).expect("encoded above");
            let mut el = Element {
                tokens: vec![ty],
                props,
            };
            let fitted = match l.types.fit_edge(&mut el, directed, start, end) {
                Err(e) if !is_data_exception(&e) => return Err(e),
                r => r,
            };
            let checked = fitted.and_then(|held| {
                let new = encoded(held, &[], &el.props)?;
                l.constraints.check(Entity::Edge, &el)?;
                l.types.edge(&el, directed, start, end)?;
                Ok(new)
            });
            let new = match checked {
                Ok(new) => new,
                Err(e) => {
                    l.invalid(&m, e)?;
                    continue;
                }
            };
            let rec = new.as_ref().map_or(rec, |(_, b)| b);
            let id = core.ids.element()?;
            if let Some(u) = unique.as_mut() {
                let keys = l.constraints.unique_keys(Entity::Edge, id, &el);
                if !keys.is_empty() {
                    u.add(id, &m, &keys)?;
                }
            }
            let mut tv = Vec::with_capacity(EDGE_ENDS + rec.len());
            tv.extend_from_slice(&EdgeEnds::new(start.id, end.id, ty, directed).encode());
            tv.extend_from_slice(rec);
            edges_by_id.push(&id.to_be_bytes(), &tv)?;
        }
    }
    if let Some(u) = unique.take() {
        l.check_unique(u)?;
    }
    l.settle()?;
    // Steps 3 to 5: the node tree, gathering the index keys of every
    // index in one sort keyed by index identifier first (rmp #58 FINDING
    // 454: one reservation whatever the number of indexes; with workers,
    // one sort per tree), the labels and the node statistics.
    let node_indexes: Vec<SchemaDef> = indexes
        .iter()
        .filter(|d| d.entity == Entity::Node)
        .cloned()
        .collect();
    let edge_indexes: Vec<SchemaDef> = indexes
        .iter()
        .filter(|d| d.entity == Entity::Edge)
        .cloned()
        .collect();
    let mut index_keys_sort = l.sorter()?;
    let mut stats = crate::catalog::stats::Delta::default();
    let mut built = Vec::new();
    let mut labels = l.sorter()?;
    let rejected = &l.rejected;
    let (node_tree, edge_tree, adj, edge_keys_sort) = if l.workers > 1 {
        // The node and edge trees at once (module documentation).
        let mut edge_keys = l.sorter()?;
        let mut adj = l.sorter()?;
        let nodes = l.records(nodes_by_id.finish()?);
        let edges = l.records(edges_by_id.finish()?);
        let (n, e) = std::thread::scope(|s| {
            let n = s.spawn(|| {
                let src = Elements::nodes(
                    nodes,
                    rejected,
                    &node_indexes,
                    &mut index_keys_sort,
                    &mut labels,
                );
                build_elements(engine, src, g.nodes.id())
            });
            let src = Elements::edges(edges, rejected, &edge_indexes, &mut edge_keys, &mut adj);
            let e = build_elements(engine, src, g.edges.id());
            (joined(n), e)
        });
        (n?, e?, adj, Some(edge_keys))
    } else {
        let src = Elements::nodes(
            l.records(nodes_by_id.finish()?),
            rejected,
            &node_indexes,
            &mut index_keys_sort,
            &mut labels,
        );
        let n = build_elements(engine, src, g.nodes.id())?;
        // The edge tree, gathering the adjacency and index keys.
        let mut adj = l.sorter()?;
        let src = Elements::edges(
            l.records(edges_by_id.finish()?),
            rejected,
            &edge_indexes,
            &mut index_keys_sort,
            &mut adj,
        );
        let e = build_elements(engine, src, g.edges.id())?;
        (n, e, adj, None)
    };
    for (&label, &n) in &node_tree.1 {
        stats.add(StatKey::Nodes { graph, label }, n as i64);
    }
    let loaded = (node_tree.2, edge_tree.2);
    built.push((node_tree.0.built(), g.nodes));
    built.push((edge_tree.0.built(), g.edges));
    // The adjacency tree, with the edge statistics of labelled endpoints
    // and the degree entries of dense nodes, then the degree tree; with
    // workers, beside the indexes (step 4: each index in identifier
    // order, from its run of the sorted key stream of its entity, with its
    // statistics).
    let degree_tree = tx.tree(g.degree)?;
    let mut trees = vec![g.nodes.id(), g.edges.id(), g.adj.id()];
    let mut old = Vec::with_capacity(indexes.len());
    for d in &indexes {
        old.push(tx.tree(d.tree)?);
        trees.push(d.tree);
    }
    let adjacency = AdjacencyTrees {
        sorted: l.records(adj.finish()?),
        labels: l.records(labels.finish()?),
        degrees: l.sorter()?,
        graph,
        adj: g.adj.id(),
        degree: g.degree,
    };
    let streams = KeyStreams {
        nodes: KeyStream::new(l.records(index_keys_sort.finish()?)),
        edges: match edge_keys_sort {
            Some(k) => Some(KeyStream::new(l.records(k.finish()?))),
            None => None,
        },
    };
    let ((adj_pages, degree_pages), index_pages) = if l.workers > 1 {
        let mut adj_stats = crate::catalog::stats::Delta::default();
        let (a, i) = std::thread::scope(|s| {
            let a = s.spawn(|| adjacency.build(engine, &mut adj_stats));
            let i = streams.build(engine, graph, &indexes, &mut stats);
            (joined(a), i)
        });
        stats.merge(&adj_stats);
        (a?, i?)
    } else {
        let a = adjacency.build(engine, &mut stats)?;
        (a, streams.build(engine, graph, &indexes, &mut stats)?)
    };
    built.push((adj_pages.built(), g.adj));
    built.push((degree_pages.built(), degree_tree));
    for (p, o) in index_pages.into_iter().zip(old) {
        built.push((p.built(), o));
    }
    pause(core, Phase::LoadBuilt);
    // Step 6: one commit installs every tree, the counters, the
    // statistics and a new version of the graph's catalog entry.
    let entry = tx
        .get(cat, &name)?
        .ok_or_else(|| crate::api::internal("the loaded graph's catalog entry"))?;
    tx.put(cat, &name, &entry)?;
    tx.schema_stats.merge(&stats);
    tx.loaded_trees = trees;
    tx.commit_installing_all(built)?;
    Ok(loaded)
}

/// The adjacency tree's sorted keys and the nodes' labels, the sort of the
/// degree entries, and the trees they fill.
struct AdjacencyTrees {
    sorted: Records,
    labels: Records,
    degrees: Sorter,
    graph: u64,
    adj: u64,
    degree: u64,
}

impl AdjacencyTrees {
    /// The adjacency tree, then the degree tree, adding the edge
    /// statistics to `stats`.
    ///
    /// # Errors
    ///
    /// As [`Engine::bulk_build_into_pages`].
    fn build<'e>(
        mut self,
        engine: &'e Engine,
        stats: &mut crate::catalog::stats::Delta,
    ) -> Result<(Pages<'e>, Pages<'e>), Error> {
        let a = {
            let mut src = Adjacency {
                sorted: self.sorted,
                labels: self.labels,
                current: None,
                graph: self.graph,
                stats,
                degree: None,
                degrees: &mut self.degrees,
            };
            engine.bulk_build_into_pages(&mut src, self.adj, Keys::Fields)?
        };
        let mut sorted = self.degrees.finish()?;
        let d = engine.bulk_build_into_pages(&mut sorted, self.degree, Keys::Prefix)?;
        Ok((a, d))
    }
}

/// The sorted index keys of nodes and, with workers, of edges apart.
struct KeyStreams {
    nodes: KeyStream,
    edges: Option<KeyStream>,
}

impl KeyStreams {
    /// The trees of `indexes`, in their order, each from its run of its
    /// entity's stream, adding their statistics to `stats`.
    ///
    /// # Errors
    ///
    /// As [`Engine::bulk_build_into_pages`].
    fn build<'e>(
        mut self,
        engine: &'e Engine,
        graph: u64,
        indexes: &[SchemaDef],
        stats: &mut crate::catalog::stats::Delta,
    ) -> Result<Vec<Pages<'e>>, Error> {
        let mut out = Vec::with_capacity(indexes.len());
        for d in indexes {
            let stream = match (&mut self.edges, d.entity) {
                (Some(e), Entity::Edge) => e,
                _ => &mut self.nodes,
            };
            let mut src = Counted {
                stream,
                index: d.id,
                strip: d.kind == crate::index::SchemaKind::Lookup,
                last: None,
                entries: 0,
                distinct: 0,
                out: Vec::new(),
            };
            let b = engine.bulk_build_into_pages(&mut src, d.tree, Keys::Prefix)?;
            for (distinct, n) in [(false, src.entries), (true, src.distinct)] {
                stats.add(
                    StatKey::Index {
                        graph,
                        index: d.id,
                        distinct,
                    },
                    n as i64,
                );
            }
            out.push(b);
        }
        Ok(out)
    }
}

/// A tree built from `src` into tree `id`, with its source's node counts
/// per label and its element count.
///
/// # Errors
///
/// As [`Engine::bulk_build_into_pages`].
fn build_elements<'e>(
    engine: &'e Engine,
    mut src: Elements<'_>,
    id: u64,
) -> Result<(Pages<'e>, BTreeMap<u64, u64>, u64), Error> {
    let p = engine.bulk_build_into_pages(&mut src, id, Keys::Prefix)?;
    Ok((p, src.counts, src.n))
}

/// The result of a scoped thread; its panic is resumed on this thread.
fn joined<T>(h: std::thread::ScopedJoinHandle<'_, T>) -> T {
    match h.join() {
        Ok(v) => v,
        Err(p) => std::panic::resume_unwind(p),
    }
}

/// Resolves an endpoint looked up in the identifier map: the node, or an
/// invalid record for an unknown or a skipped one.
fn resolved(l: &mut Load<'_, '_, '_>, m: &Meta, found: Option<End>) -> Result<Option<End>, Error> {
    match found {
        Some(End { id: u64::MAX, .. }) => {
            l.invalid(
                m,
                Error::new(
                    codes::C22N05,
                    format!("input failed validation: {SKIPPED_ENDPOINT}"),
                ),
            )?;
            Ok(None)
        }
        Some(end) if l.rejected.contains(&end.id) => {
            l.invalid(
                m,
                Error::new(
                    codes::C22N05,
                    format!("input failed validation: {SKIPPED_ENDPOINT}"),
                ),
            )?;
            Ok(None)
        }
        Some(end) => Ok(Some(end)),
        None => {
            l.invalid(
                m,
                Error::new(
                    codes::C22N05,
                    format!("input failed validation: {UNKNOWN_ENDPOINT}"),
                ),
            )?;
            Ok(None)
        }
    }
}

/// The node of input identifier key `ident` in the sorted identifier map
/// `map`, merged in order: `cur` holds the map record read last. The map
/// holds one record per identifier (the node, or `u64::MAX` for an invalid
/// record); the identifiers asked come in
/// ascending order.
fn lookup(
    map: &mut Records,
    cur: &mut Option<(Vec<u8>, End)>,
    ident: &[u8],
) -> Result<Option<End>, Error> {
    loop {
        if let Some((k, v)) = cur
            && k.as_slice() >= ident
        {
            return Ok((k.as_slice() == ident).then_some(*v));
        }
        match map.next_record()? {
            Some((k, v)) => {
                *cur = Some((k.to_vec(), End::read(v)));
            }
            None => {
                *cur = Some((vec![0xFF; MAX_KEY + 1], End::read(&[0; 8])));
            }
        }
    }
}

/// The sorted records of the node or edge tree, without the rejected
/// elements, as a bulk build's source; each element's index keys go to
/// their sorts, a node's labels to `labels`, an edge's adjacency keys to
/// `adj`.
struct Elements<'a> {
    sorted: Records,
    rejected: &'a HashSet<u64>,
    entity: Entity,
    indexes: &'a [SchemaDef],
    /// The one sort of every index's keys, each key led by its index's
    /// identifier (a lookup index's keys get it added).
    keys: &'a mut Sorter,
    labels: Option<&'a mut Sorter>,
    adj: Option<&'a mut Sorter>,
    /// Nodes per label.
    counts: BTreeMap<u64, u64>,
    /// Elements written.
    n: u64,
}

impl<'a> Elements<'a> {
    /// The node tree's source: labels to `labels`, index keys to `keys`.
    fn nodes(
        sorted: Records,
        rejected: &'a HashSet<u64>,
        indexes: &'a [SchemaDef],
        keys: &'a mut Sorter,
        labels: &'a mut Sorter,
    ) -> Elements<'a> {
        Elements {
            sorted,
            rejected,
            entity: Entity::Node,
            indexes,
            keys,
            labels: Some(labels),
            adj: None,
            counts: BTreeMap::new(),
            n: 0,
        }
    }

    /// The edge tree's source: adjacency keys to `adj`, index keys to
    /// `keys`.
    fn edges(
        sorted: Records,
        rejected: &'a HashSet<u64>,
        indexes: &'a [SchemaDef],
        keys: &'a mut Sorter,
        adj: &'a mut Sorter,
    ) -> Elements<'a> {
        Elements {
            sorted,
            rejected,
            entity: Entity::Edge,
            indexes,
            keys,
            labels: None,
            adj: Some(adj),
            counts: BTreeMap::new(),
            n: 0,
        }
    }
}

impl SortedEntries for Elements<'_> {
    fn next_entry(&mut self) -> StorageResult<Option<(&[u8], &[u8])>> {
        loop {
            let Some((k, v)) = self.sorted.next_record()? else {
                return Ok(None);
            };
            let id = u64::from_be_bytes(k.try_into().expect("8 bytes"));
            if self.rejected.contains(&id) {
                continue;
            }
            let el = match self.entity {
                Entity::Node => {
                    let (tokens, props) = record::decode(v).expect("encoded by the load");
                    if !tokens.is_empty() {
                        for &t in &tokens {
                            *self.counts.entry(t).or_insert(0) += 1;
                        }
                        if let Some(l) = self.labels.as_deref_mut() {
                            let mut b = Vec::new();
                            for &t in &tokens {
                                put_varint(&mut b, t);
                            }
                            l.push(k, &b)?;
                        }
                    }
                    Element { tokens, props }
                }
                Entity::Edge => {
                    let ends = EdgeEnds::decode(v).expect("encoded by the load");
                    if let Some(a) = self.adj.as_deref_mut() {
                        for e in ends.entries(id) {
                            a.push(&adj_key(e), &[])?;
                        }
                    }
                    let (_, props) = record::decode(&v[EDGE_ENDS..]).expect("encoded by the load");
                    Element {
                        tokens: vec![ends.ty],
                        props,
                    }
                }
            };
            for d in self.indexes {
                for key in index_keys(d, id, &el) {
                    crate::index::check_index_key(&key)?;
                    if d.kind == crate::index::SchemaKind::Lookup {
                        self.keys
                            .push(&[&d.id.to_be_bytes()[..], &key].concat(), &[])?;
                    } else {
                        // A range or point key starts with its index's
                        // identifier already.
                        self.keys.push(&key, &[])?;
                    }
                }
            }
            self.n += 1;
            // Re-borrowed: the record read above.
            return self.sorted.current();
        }
    }
}

/// One node's adjacency counts per `(direction, type)`, and their total.
type NodeDegree = (u64, BTreeMap<(u8, u64), u64>, u64);

/// The sorted adjacency keys as a bulk build's source; each key at a
/// labelled node adds to the `(label, type, direction)` statistics, the
/// labels read in the same node order from `labels`; each node whose
/// adjacency reaches the degree threshold gets its degree entries in
/// `degrees`, in key order.
struct Adjacency<'a> {
    sorted: Records,
    labels: Records,
    current: Option<(u64, Vec<u64>)>,
    graph: u64,
    stats: &'a mut crate::catalog::stats::Delta,
    /// The counts of the node whose keys are being read.
    degree: Option<NodeDegree>,
    degrees: &'a mut Sorter,
}

impl Adjacency<'_> {
    /// Writes the degree entries of the node counted so far, if dense.
    fn flush_degree(&mut self) -> StorageResult<()> {
        use crate::storage::graph::degree;
        if let Some((node, counts, total)) = self.degree.take()
            && total >= degree::DEGREE_THRESHOLD
        {
            for ((dir, ty), c) in counts {
                self.degrees
                    .push(&degree::key(node, dir, ty), &degree::value(c, 0))?;
            }
        }
        Ok(())
    }
}

impl SortedEntries for Adjacency<'_> {
    fn next_entry(&mut self) -> StorageResult<Option<(&[u8], &[u8])>> {
        let Some((k, _)) = self.sorted.next_record()? else {
            self.flush_degree()?;
            return Ok(None);
        };
        debug_assert_eq!(k.len(), ADJ_KEY_LEN);
        let a = crate::storage::graph::decode_adj(k).expect("built by the load");
        if self.degree.as_ref().is_some_and(|d| d.0 != a.node) {
            self.flush_degree()?;
        }
        let d = self
            .degree
            .get_or_insert_with(|| (a.node, BTreeMap::new(), 0));
        *d.1.entry((a.dir, a.ty)).or_insert(0) += 1;
        d.2 += 1;
        while self.current.as_ref().is_none_or(|(n, _)| *n < a.node) {
            match self.labels.next_record()? {
                Some((lk, lv)) => {
                    let node = u64::from_be_bytes(lk.try_into().expect("8 bytes"));
                    let mut f = Fields::new(lv);
                    let mut ls = Vec::new();
                    while f.at < lv.len() {
                        ls.push(f.varint());
                    }
                    self.current = Some((node, ls));
                }
                None => {
                    self.current = Some((u64::MAX, Vec::new()));
                    break;
                }
            }
        }
        if let Some((node, ls)) = &self.current
            && *node == a.node
        {
            for &label in ls {
                self.stats.add(
                    StatKey::Edges {
                        graph: self.graph,
                        label,
                        ty: a.ty,
                        dir: a.dir,
                    },
                    1,
                );
            }
        }
        self.sorted.current()
    }
}

/// The sorted keys of every index, each led by its index's identifier:
/// the runs of consecutive indexes, read one after another.
struct KeyStream {
    sorted: Records,
    /// The first key of the next index's run, read past the end of the
    /// previous run.
    head: Option<Vec<u8>>,
    done: bool,
}

impl KeyStream {
    fn new(sorted: Records) -> KeyStream {
        KeyStream {
            sorted,
            head: None,
            done: false,
        }
    }

    /// The next key if it belongs to index `index`.
    fn next_of(&mut self, index: u64) -> StorageResult<Option<Vec<u8>>> {
        if self.head.is_none() && !self.done {
            match self.sorted.next_record()? {
                Some((k, _)) => self.head = Some(k.to_vec()),
                None => self.done = true,
            }
        }
        match &self.head {
            Some(k) if k[..8] == index.to_be_bytes() => Ok(self.head.take()),
            _ => Ok(None),
        }
    }
}

/// The run of index `index` of a [`KeyStream`] as a bulk build's source,
/// counting its entries and distinct keys (TS-17).
struct Counted<'a> {
    stream: &'a mut KeyStream,
    index: u64,
    /// Whether the stream added the index identifier (a lookup index).
    strip: bool,
    last: Option<Vec<u8>>,
    entries: u64,
    distinct: u64,
    out: Vec<u8>,
}

impl SortedEntries for Counted<'_> {
    fn next_entry(&mut self) -> StorageResult<Option<(&[u8], &[u8])>> {
        let Some(k) = self.stream.next_of(self.index)? else {
            return Ok(None);
        };
        self.out = if self.strip { k[8..].to_vec() } else { k };
        self.entries += 1;
        let p = prefix_of(&self.out);
        if self.last.as_deref() != Some(p) {
            self.distinct += 1;
            self.last = Some(p.to_vec());
        }
        Ok(Some((&self.out, &[])))
    }
}
