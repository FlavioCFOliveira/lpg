//! The record model every importer reads into (TS-26 Records), the report
//! of invalid records (TS-26 item C), the checks shared by both import
//! modes, and the memory charge of an import (TS-26 Memory).

use std::collections::HashMap;
use std::io::Write as _;
use std::path::Path;

use super::files::{ITEM, Outputs, io_error};
use super::{OnInvalid, SkippedDefinition};
use crate::api::{ConstraintKind, IndexKind};
use crate::catalog::{MAX_NAME, TokenKind};
use crate::error::Error;
use crate::gqlstatus::{GqlStatus, codes};
use crate::index::{
    Element, Entity, SchemaDef, SchemaKind, check_constraint, exempt_from_unique, index_keys,
};
use crate::storage::Storage;
use crate::storage::engine::Engine;
use crate::storage::memory::Reservation;
use crate::sync::Arc;
use crate::tx::status::Status;
use crate::types::Value;
use crate::types::lexical::is_property_value;

/// Where a record lies in its file, for the report (TS-26 Report): the
/// line of a CSV or JSON Lines record, the element ordinal of a GraphML
/// record, the block and record ordinals of a native dump record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pos {
    /// A line, from 1.
    Line(u64),
    /// The graph of the document that holds the element, from 1 (0 for an
    /// element outside a graph), and the element's ordinal in the document,
    /// from 1.
    Ordinal(u64, u64),
    /// A block ordinal and a record ordinal in it, from 1.
    Dump(u64, u64),
}

impl Pos {
    fn json(self) -> serde_json::Value {
        match self {
            Pos::Line(n) | Pos::Ordinal(_, n) => n.into(),
            Pos::Dump(b, r) => serde_json::Value::Array(vec![b.into(), r.into()]),
        }
    }

    /// The graph of the document that holds the record, for a format whose
    /// files hold several graphs that share one id space (GraphML). A node
    /// identifier of two of them stops the import ([`SHARED_ID`]).
    pub(crate) fn graph(self) -> Option<u64> {
        match self {
            Pos::Ordinal(g, _) => Some(g),
            Pos::Line(_) | Pos::Dump(..) => None,
        }
    }
}

/// A node record (TS-26 Records): its input identifier in its id space
/// (none: no edge can name it), labels and properties.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NodeIn {
    /// The file it was read from.
    pub(crate) file: Arc<str>,
    /// Its place in the file.
    pub(crate) pos: Pos,
    /// Its input identifier.
    pub(crate) id: Option<String>,
    /// The id space of `id`; empty for the default space.
    pub(crate) space: String,
    /// Its labels.
    pub(crate) labels: Vec<String>,
    /// Its properties, by name.
    pub(crate) props: Vec<(String, Value)>,
}

/// An edge record: its input identifier (for the report only), its start
/// and end nodes by input identifier and id space, its type and its
/// properties.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EdgeIn {
    /// The file it was read from.
    pub(crate) file: Arc<str>,
    /// Its place in the file.
    pub(crate) pos: Pos,
    /// Its input identifier, if the format has one.
    pub(crate) id: Option<String>,
    /// The id space and input identifier of its start node.
    pub(crate) start: (String, String),
    /// The id space and input identifier of its end node.
    pub(crate) end: (String, String),
    /// Whether it is directed. The start and end node of an edge that is not
    /// are its two ends.
    pub(crate) directed: bool,
    /// Its edge type.
    pub(crate) ty: String,
    /// Its properties, by name.
    pub(crate) props: Vec<(String, Value)>,
}

/// An invalid record (TS-26 Invalid records): where it is and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Invalid {
    pub(crate) file: Arc<str>,
    pub(crate) pos: Pos,
    /// Its input identifier, if it could be read. That of a node belongs to
    /// the record from then on (TS-26 Invalid records), in the id space
    /// `space`, so a reader finds it whatever else is wrong with the record.
    pub(crate) id: Option<String>,
    /// The id space of a node's `id`; empty for the default space.
    pub(crate) space: String,
    /// Its GQLSTATUS and reason, boxed: an invalid record is returned in
    /// the `Err` of every record reader, whose `Ok` it must not enlarge.
    pub(crate) error: Box<Error>,
}

impl Invalid {
    /// An invalid record at `pos` of `file` with status `status`.
    pub(crate) fn new(
        file: &Arc<str>,
        pos: Pos,
        id: Option<&str>,
        status: GqlStatus,
        reason: &str,
    ) -> Invalid {
        Invalid {
            file: file.clone(),
            pos,
            id: id.map(str::to_owned),
            space: String::new(),
            error: Box::new(Error::new(status, reason)),
        }
    }
}

/// Labels and properties by name: a node's contents as an export or a
/// lexical form shows them.
pub(crate) type Labelled = (Vec<String>, Vec<(String, Value)>);

/// The callback a [`Source`] calls for each record: a record, or an
/// invalid one the reader found; an `Err` stops the reading.
pub(crate) type Sink<'a, T> = dyn FnMut(Result<&T, Invalid>) -> Result<(), Error> + 'a;

/// Hands `item` to `f`, lent: the caller drops the record after `f`
/// returns (a parallel read drops it on the thread that made it, rmp
/// #216).
///
/// # Errors
///
/// Those of `f`.
pub(crate) fn give<T>(f: &mut Sink<'_, T>, item: Result<T, Invalid>) -> Result<(), Error> {
    match item {
        Ok(t) => f(Ok(&t)),
        Err(inv) => f(Err(inv)),
    }
}

/// The records of an import, nodes first, then edges (TS-26 Records). A
/// format that allows edges before nodes reads its input twice (GraphML).
pub(crate) trait Source {
    /// Calls `f` with every node record, in file order.
    ///
    /// # Errors
    ///
    /// A malformed header or a damaged native dump (TS-26: not records),
    /// I/O failures, and the errors of `f`.
    fn nodes(&mut self, f: &mut Sink<'_, NodeIn>) -> Result<(), Error>;

    /// Calls `f` with every edge record, in file order.
    ///
    /// # Errors
    ///
    /// As [`Source::nodes`].
    fn edges(&mut self, f: &mut Sink<'_, EdgeIn>) -> Result<(), Error>;

    /// Whether the graph and its type are those of the input, as in the dump
    /// of a database. The values are then checked against a closed type and
    /// stored unchanged; those of any other input are adjusted to it, as
    /// `INSERT` adjusts them.
    fn stored(&self) -> bool {
        false
    }
}

/// The report file of an import (TS-26 item C): one JSON object per
/// invalid record, keys `file`, `record`, `id`, `gqlstatus`, `reason`, and
/// one per definition that the import did not create, with the key
/// `definition` besides; written as an export file.
pub(crate) struct Report<'s> {
    out: Outputs<'s>,
    file: usize,
    on_invalid: OnInvalid,
    /// Invalid records so far.
    pub(crate) count: u64,
}

impl<'s> Report<'s> {
    /// Creates the report `name` in `location`.
    ///
    /// # Errors
    ///
    /// 22N11 if it exists; 50N00.
    pub(crate) fn create(
        storage: &'s dyn Storage,
        location: &Path,
        name: &str,
        on_invalid: OnInvalid,
    ) -> Result<Report<'s>, Error> {
        let mut out = Outputs::new(storage, location, &[name])?;
        let file = out.create(name)?;
        Ok(Report {
            out,
            file,
            on_invalid,
            count: 0,
        })
    }

    /// Whether the import stops at its first invalid record.
    pub(crate) fn aborts(&self) -> bool {
        self.on_invalid == OnInvalid::Abort
    }

    /// Reports `inv` and counts it; with abort, returns its error, which
    /// stops the import (FR-IMP-004).
    ///
    /// # Errors
    ///
    /// The record's error under abort; 50N00 if the line cannot be
    /// written.
    pub(crate) fn invalid(&mut self, inv: Invalid) -> Result<(), Error> {
        self.record(&inv)?;
        match self.on_invalid {
            OnInvalid::Abort => Err(*inv.error),
            OnInvalid::Skip => Ok(()),
        }
    }

    /// Reports `inv`, which stops the import whichever option is set, and
    /// returns its error; 50N00 if the line cannot be written.
    pub(crate) fn refuse(&mut self, inv: Invalid) -> Error {
        match self.record(&inv) {
            Ok(()) => *inv.error,
            Err(e) => e,
        }
    }

    /// Counts `inv` and writes its line.
    fn record(&mut self, inv: &Invalid) -> Result<(), Error> {
        self.count += 1;
        let line = serde_json::json!({
            "file": &*inv.file,
            "record": inv.pos.json(),
            "id": inv.id,
            "gqlstatus": inv.error.code(),
            "reason": inv.error.message(),
        });
        self.line(&line)
    }

    /// Reports the definition `d` at `pos` of file `file`, which the import
    /// did not create (rmp #460), with the words of `SHOW INDEXES` and
    /// `SHOW CONSTRAINTS`. It is no invalid record: it is not counted and
    /// stops nothing.
    ///
    /// # Errors
    ///
    /// 50N00 if the line cannot be written.
    pub(crate) fn skipped(
        &mut self,
        file: &str,
        pos: Pos,
        d: &SkippedDefinition,
    ) -> Result<(), Error> {
        let side = |entity: &crate::api::Entity| match entity {
            crate::api::Entity::Node => "NODE",
            crate::api::Entity::Relationship => "RELATIONSHIP",
        };
        let (what, kind, entity, label, properties, types) = match d {
            SkippedDefinition::Index {
                kind,
                entity,
                label,
                properties,
            } => {
                let kind = match kind {
                    IndexKind::Lookup => "LOOKUP",
                    IndexKind::Point => "POINT",
                    _ => "RANGE",
                };
                ("INDEX", kind.to_owned(), entity, label, properties, None)
            }
            SkippedDefinition::Constraint {
                kind,
                entity,
                label,
                properties,
            } => {
                let side = side(entity);
                let (kind, types) = match kind {
                    ConstraintKind::Unique => (format!("{side}_PROPERTY_UNIQUENESS"), None),
                    ConstraintKind::Exists => (format!("{side}_PROPERTY_EXISTENCE"), None),
                    ConstraintKind::NodeKey => ("NODE_KEY".to_owned(), None),
                    ConstraintKind::PropertyType(t) => {
                        (format!("{side}_PROPERTY_TYPE"), super::describe(t))
                    }
                };
                ("CONSTRAINT", kind, entity, label, properties, types)
            }
        };
        self.line(&serde_json::json!({
            "file": file,
            "record": pos.json(),
            "id": null,
            "gqlstatus": codes::C01000.code(),
            "reason": "an index or constraint of the dump that the import did not create",
            "definition": {
                "object": what,
                "kind": kind,
                "entity": side(entity),
                "label": label,
                "properties": properties,
                "types": types,
            },
        }))
    }

    /// Writes one line.
    fn line(&mut self, line: &serde_json::Value) -> Result<(), Error> {
        let w = self.out.writer(self.file);
        serde_json::to_writer(&mut *w, line).map_err(|e| io_error(e.into()))?;
        w.write_all(b"\n").map_err(io_error)
    }

    /// Commits the report file.
    ///
    /// # Errors
    ///
    /// 50N00.
    pub(crate) fn commit(self) -> Result<(), Error> {
        self.out.commit()
    }
}

/// Memory an import charges to the cap: its identifier map, and the sets
/// of values and identifiers it checks (TS-26 Memory). Released when
/// dropped.
pub(crate) struct Charge {
    engine: Engine,
    held: Option<Reservation>,
}

/// Bytes charged per map entry besides its key: a hash-map slot with its
/// value and allocation overhead, a fixed estimate as the write set's
/// `WRITE_OVERHEAD` is.
pub(crate) const ENTRY_OVERHEAD: u64 = 48;

impl Charge {
    pub(crate) fn new(engine: &Engine) -> Charge {
        Charge {
            engine: Engine::handle(engine.core_arc()),
            held: None,
        }
    }

    /// Reserves `bytes` more.
    ///
    /// # Errors
    ///
    /// 51N72 when the cap cannot hold them.
    pub(crate) fn add(&mut self, bytes: u64) -> Result<(), Error> {
        let r = self.engine.core().pool.reserve(bytes)?;
        match &mut self.held {
            Some(h) => h.absorb(r),
            None => self.held = Some(r),
        }
        Ok(())
    }

    /// Gives back every byte reserved.
    fn clear(&mut self) {
        self.held = None;
    }
}

/// Memory of a name in a [`Names`] map, or among the new names of a batch,
/// besides its text: its slot in a table that doubles as it grows, and its
/// allocation.
const NAME_MEMORY: u64 = 144;

/// The most memory a [`Names`] takes; at small memory caps a sixty-fourth
/// of the cap is less.
const NAMES_BYTES: u64 = 4 << 20;

/// Names an import has met and what it knows of each: a cache in front of
/// the catalog's token map, charged to the memory cap. When its memory
/// reaches its bound, or the cap refuses more, it forgets every name, and
/// the catalog is asked again.
struct Names<V> {
    maps: HashMap<TokenKind, HashMap<String, V>>,
    charge: Charge,
    bytes: u64,
    bound: u64,
}

impl<V: Copy> Names<V> {
    fn new(engine: &Engine) -> Names<V> {
        Names {
            maps: HashMap::new(),
            charge: Charge::new(engine),
            bytes: 0,
            bound: NAMES_BYTES.min(engine.core().accountant.cap() / 64),
        }
    }

    fn get(&self, kind: TokenKind, name: &str) -> Option<V> {
        self.maps.get(&kind)?.get(name).copied()
    }

    fn insert(&mut self, kind: TokenKind, name: &str, v: V) {
        let bytes = NAME_MEMORY + name.len() as u64;
        if self.bytes + bytes > self.bound {
            self.clear();
        }
        if self.charge.add(bytes).is_err() {
            self.clear();
            return;
        }
        self.bytes += bytes;
        self.maps
            .entry(kind)
            .or_default()
            .insert(name.to_owned(), v);
    }

    fn clear(&mut self) {
        self.maps = HashMap::new();
        self.charge.clear();
        self.bytes = 0;
    }
}

/// Properties of a record handled between two checks for a stop of the
/// import: a record may hold as many as the memory cap allows.
pub(crate) const CHECK_EVERY: usize = 1024;

/// Token identifiers of names, created at once when missing by an inner
/// commit of their own (TS-17 Tokens; TS-26 Records: tokens left by an
/// aborted import stay unused). [`Ahead`] creates the new names of an
/// import before the record that needs them comes here.
pub(crate) struct Tokens {
    /// Without the request's status: a token's commit is not the import's.
    engine: Engine,
    cache: Names<u64>,
    status: Option<Arc<Status>>,
}

impl Tokens {
    pub(crate) fn new(engine: &Engine) -> Tokens {
        Tokens {
            engine: Engine::handle(engine.core_arc()),
            cache: Names::new(engine),
            status: engine.status().cloned(),
        }
    }

    /// The token of `(kind, name)`.
    ///
    /// # Errors
    ///
    /// 22N11 for a name too long for a token; commit errors.
    pub(crate) fn get(&mut self, kind: TokenKind, name: &str) -> Result<u64, Error> {
        if let Some(id) = self.cache.get(kind, name) {
            return Ok(id);
        }
        let id = self.engine.token(kind, name)?;
        self.cache.insert(kind, name, id);
        Ok(id)
    }

    /// Fails once the import is stopped.
    fn check_stopped(&self) -> Result<(), Error> {
        self.status.as_ref().map_or(Ok(()), |s| s.check())
    }
}

/// Records of an import batch ([`Ahead`]), at most.
const AHEAD_RECORDS: usize = 1024;

/// Estimated bytes of the records of an import batch, at most: a fixed
/// buffer outside the memory cap, as a read buffer is (TS-26 Memory).
const AHEAD_BYTES: usize = 256 << 10;

/// The names a record needs as tokens, in the order [`resolve`] asks for
/// them, and its size.
trait Named: Clone {
    /// The kind of [`Named::heads`].
    const HEAD: TokenKind;
    /// A node's labels, an edge's type.
    fn heads(&self) -> &[String];
    fn props(&self) -> &[(String, Value)];
    /// Bytes of the record's identifiers.
    fn ids(&self) -> usize;

    /// The bytes a copy of the record holds, an estimate.
    fn bytes(&self) -> usize {
        let heads: usize = self.heads().iter().map(|h| 24 + h.len()).sum();
        let props: usize = self
            .props()
            .iter()
            .map(|(n, v)| 24 + n.len() + crate::query::exec::value_bytes(v))
            .sum();
        256 + self.ids() + heads + props
    }
}

impl Named for NodeIn {
    const HEAD: TokenKind = TokenKind::Label;
    fn heads(&self) -> &[String] {
        &self.labels
    }
    fn props(&self) -> &[(String, Value)] {
        &self.props
    }
    fn ids(&self) -> usize {
        self.space.len() + self.id.as_ref().map_or(0, String::len)
    }
}

impl Named for EdgeIn {
    const HEAD: TokenKind = TokenKind::EdgeType;
    fn heads(&self) -> &[String] {
        std::slice::from_ref(&self.ty)
    }
    fn props(&self) -> &[(String, Value)] {
        &self.props
    }
    fn ids(&self) -> usize {
        let (s, e) = (&self.start, &self.end);
        s.0.len() + s.1.len() + e.0.len() + e.1.len() + self.id.as_ref().map_or(0, String::len)
    }
}

/// A [`Source`] whose new names (labels, edge types, property keys) are
/// tokens before its records reach the sink, created by one commit per
/// import batch instead of one per name (rmp #400).
///
/// A record whose names all exist goes straight to the sink. The first one
/// with a new name opens a batch: it and the records after it are held, at
/// most [`AHEAD_RECORDS`] and [`AHEAD_BYTES`], then every new name of the
/// batch is created ([`Engine::create_tokens`]) and the records are given
/// in the same order. PostgreSQL's `COPY FROM` holds rows the same way, at
/// most `MAX_BUFFERED_TUPLES` or `MAX_BUFFERED_BYTES`, to insert them
/// together (`src/backend/commands/copyfrom.c`; studied, nothing copied).
/// A name stays when the import fails, as before, whether or not its
/// record was reached.
pub(crate) struct Ahead<'s> {
    source: &'s mut dyn Source,
    engine: Engine,
    /// Names that exist, or are among the new ones of the open batch.
    known: Names<()>,
}

impl<'s> Ahead<'s> {
    pub(crate) fn new(engine: &Engine, source: &'s mut dyn Source) -> Ahead<'s> {
        Ahead {
            source,
            engine: Engine::handle(engine.core_arc()),
            known: Names::new(engine),
        }
    }

    fn read<T: Named>(
        &mut self,
        read: impl FnOnce(&mut dyn Source, &mut Sink<'_, T>) -> Result<(), Error>,
        f: &mut Sink<'_, T>,
    ) -> Result<(), Error> {
        let mut batch = Batch {
            engine: &self.engine,
            known: &mut self.known,
            new: Vec::new(),
            charge: Charge::new(&self.engine),
            held: Vec::new(),
            bytes: 0,
        };
        let mut stopped = false;
        let r = read(self.source, &mut |item| {
            let r = batch.take(item, f);
            stopped = r.is_err();
            r
        });
        if !stopped {
            // The records before an error of the source come first, as they
            // do without a batch.
            batch.flush(f)?;
        }
        r
    }
}

impl Source for Ahead<'_> {
    fn nodes(&mut self, f: &mut Sink<'_, NodeIn>) -> Result<(), Error> {
        self.read(|s, g| s.nodes(g), f)
    }

    fn edges(&mut self, f: &mut Sink<'_, EdgeIn>) -> Result<(), Error> {
        self.read(|s, g| s.edges(g), f)
    }

    fn stored(&self) -> bool {
        self.source.stored()
    }
}

/// A batch of [`Ahead`].
struct Batch<'a, T> {
    engine: &'a Engine,
    known: &'a mut Names<()>,
    /// The new names, in the order the records name them.
    new: Vec<(TokenKind, String)>,
    /// The memory of `new`: one record may bring any number.
    charge: Charge,
    held: Vec<Result<T, Invalid>>,
    bytes: usize,
}

impl<T: Named> Batch<'_, T> {
    /// Adds the new names of `t` to the batch; `false` if it has none. A
    /// name too long for a token is left to [`resolve`], which refuses the
    /// record.
    ///
    /// # Errors
    ///
    /// 51N72 when the memory cap cannot hold the new names.
    fn note(&mut self, t: &T) -> Result<bool, Error> {
        let before = self.new.len();
        let heads = t.heads().iter().map(|n| (T::HEAD, n));
        let props = t.props().iter().map(|(n, _)| (TokenKind::PropertyKey, n));
        for (kind, name) in heads.chain(props) {
            if name.len() > MAX_NAME || self.known.get(kind, name).is_some() {
                continue;
            }
            self.known.insert(kind, name, ());
            if self.engine.token_id(kind, name).is_none() {
                self.charge.add(NAME_MEMORY + name.len() as u64)?;
                self.new.push((kind, name.clone()));
            }
        }
        Ok(self.new.len() > before)
    }

    /// Creates the new names, then gives the records held to `f`.
    fn flush(&mut self, f: &mut Sink<'_, T>) -> Result<(), Error> {
        self.engine.create_tokens(&std::mem::take(&mut self.new))?;
        self.charge.clear();
        self.bytes = 0;
        for item in self.held.drain(..) {
            give(f, item)?;
        }
        Ok(())
    }

    fn take(&mut self, item: Result<&T, Invalid>, f: &mut Sink<'_, T>) -> Result<(), Error> {
        let (item, bytes) = match item {
            Ok(t) => {
                if !self.note(t)? && self.held.is_empty() {
                    return f(Ok(t));
                }
                let bytes = t.bytes();
                if self.bytes + bytes > AHEAD_BYTES {
                    // Given as it is, never copied: it may be as large as
                    // the memory cap allows a record to be.
                    self.flush(f)?;
                    return f(Ok(t));
                }
                (Ok(t.clone()), bytes)
            }
            Err(inv) if self.held.is_empty() => return f(Err(inv)),
            Err(inv) => {
                let bytes = 256 + inv.id.as_ref().map_or(0, String::len);
                (Err(inv), bytes)
            }
        };
        self.bytes += bytes;
        self.held.push(item);
        if self.held.len() >= AHEAD_RECORDS || self.bytes >= AHEAD_BYTES {
            self.flush(f)?;
        }
        Ok(())
    }
}

/// An element as the stores and the constraint checks take it: tokens
/// (sorted labels, or the edge type) and properties sorted by key token.
pub(crate) struct Resolved {
    pub(crate) tokens: Vec<u64>,
    pub(crate) props: Vec<(u64, Value)>,
}

impl Resolved {
    pub(crate) fn element(&self) -> Element {
        Element {
            tokens: self.tokens.clone(),
            props: self.props.clone(),
        }
    }
}

/// Resolves the labels or type `names` (`kind`) and the properties
/// `props` of a record to tokens; of two properties of one name the later
/// one stays. A property value that a property cannot
/// hold (IV011) is an invalid record with 22G03; a name too long for a
/// token one with the token's error.
///
/// # Errors
///
/// The record's reason, to be wrapped into an [`Invalid`]; commit errors
/// of the token creation and a stop of the import are returned as they
/// are, with `true`.
pub(crate) fn resolve(
    tokens: &mut Tokens,
    kind: TokenKind,
    names: &[String],
    props: &[(String, Value)],
) -> Result<Resolved, (Error, bool)> {
    let mut t = Vec::with_capacity(names.len());
    for n in names {
        t.push(tokens.get(kind, n).map_err(fatal_or_record)?);
    }
    t.sort_unstable();
    t.dedup();
    let mut p = Vec::with_capacity(props.len());
    for (i, (name, v)) in props.iter().enumerate() {
        if i % CHECK_EVERY == CHECK_EVERY - 1 {
            tokens.check_stopped().map_err(|e| (e, true))?;
        }
        if !is_property_value(v) {
            return Err((
                Error::new(
                    codes::C22G03,
                    "invalid value type: a property cannot hold this value",
                ),
                false,
            ));
        }
        let k = tokens
            .get(TokenKind::PropertyKey, name)
            .map_err(fatal_or_record)?;
        p.push((k, v.clone()));
    }
    // The sort is stable, so the last of the values of a key is the latest.
    p.sort_by_key(|(k, _): &(u64, Value)| *k);
    p.dedup_by(|later, kept| {
        let same = later.0 == kept.0;
        if same {
            std::mem::swap(later, kept);
        }
        same
    });
    Ok(Resolved {
        tokens: t,
        props: p,
    })
}

/// A token error: a name too long (22N11) is the record's fault; any other
/// failure stops the import.
fn fatal_or_record(e: Error) -> (Error, bool) {
    let fatal = e.code() != "22N11";
    (e, fatal)
}

/// The constraints of a graph that an import checks, from the latest
/// committed catalog (TS-18): existence, type and node-key existence per
/// record ([`Constraints::check`]), uniqueness by the owned index's keys
/// ([`Constraints::unique_keys`]).
pub(crate) struct Constraints {
    defs: Vec<SchemaDef>,
    /// Owned indexes, by the constraint that owns them.
    owned: HashMap<u64, SchemaDef>,
}

impl Constraints {
    /// The constraints of graph `graph`.
    pub(crate) fn of(engine: &Engine, graph: u64) -> Constraints {
        let cache = engine.core().catalog.schema();
        let defs: Vec<SchemaDef> = cache
            .values()
            .filter(|d| d.graph == graph && !d.kind.is_index())
            .cloned()
            .collect();
        let owned = defs
            .iter()
            .filter(|d| d.kind.owns_index())
            .filter_map(|d| cache.get(&d.link).map(|ix| (d.id, ix.clone())))
            .collect();
        Constraints { defs, owned }
    }

    /// Fails with the constraint violation of `el`, an element of
    /// `entity`, against every existence, type and node-key existence
    /// constraint (TS-18).
    ///
    /// # Errors
    ///
    /// 22N77 or 22N78.
    pub(crate) fn check(&self, entity: Entity, el: &Element) -> Result<(), Error> {
        for d in &self.defs {
            if d.entity == entity && el.tokens.contains(&d.token) {
                check_constraint(d, el)?;
            }
        }
        Ok(())
    }

    /// The owned-index keys of element `id`, `el`, under each uniqueness
    /// and node-key constraint of `entity` that does not exempt it
    /// ([`exempt_from_unique`]): two elements violate one when their keys
    /// share the prefix without the element ([`crate::index::prefix_of`]).
    pub(crate) fn unique_keys(&self, entity: Entity, id: u64, el: &Element) -> Vec<(u64, Vec<u8>)> {
        let mut out = Vec::new();
        for d in &self.defs {
            if d.entity == entity
                && matches!(d.kind, SchemaKind::Unique | SchemaKind::NodeKey)
                && let Some(ix) = self.owned.get(&d.id)
                && !exempt_from_unique(ix, el)
            {
                for k in index_keys(ix, id, el) {
                    out.push((d.id, k));
                }
            }
        }
        out
    }

    /// Whether any uniqueness or node-key constraint applies to `entity`.
    pub(crate) fn has_unique(&self, entity: Entity) -> bool {
        self.defs
            .iter()
            .any(|d| d.entity == entity && d.kind.owns_index())
    }
}

/// The reason of a node whose input identifier an earlier record has, valid
/// or not (TS-26 Invalid records).
pub(crate) const DUPLICATE_ID: &str = "a duplicate input identifier in its id space";
/// The reason of a node identifier that a node of another graph of the
/// document has. It stops the import whichever option is set: skipping the
/// node would leave the edges of its graph on the other node (rmp #465).
pub(crate) const SHARED_ID: &str =
    "a node identifier that a node of another graph of the document has";
/// The reason of an edge whose endpoint no node has.
pub(crate) const UNKNOWN_ENDPOINT: &str = "an edge endpoint that no node of the input has";
/// The reason of an edge whose endpoint was skipped.
pub(crate) const SKIPPED_ENDPOINT: &str = "an edge endpoint whose node record was skipped";

/// The error of a text that is not a lexical form of its type (TS-26
/// GQLSTATUS table): 22007 for a temporal instant, 22G0H for a duration,
/// 22018 for any other type.
pub(crate) fn lexical_error(t: &crate::types::lexical::TypeName) -> Error {
    use crate::types::lexical::TypeName as T;
    match t {
        T::Date | T::LocalTime | T::ZonedTime | T::LocalDateTime | T::ZonedDateTime => Error::new(
            codes::C22007,
            "invalid datetime format: a text that is not a lexical form of its type",
        ),
        T::Duration | T::YearToMonth | T::DayToSecond => Error::new(
            codes::C22G0H,
            "invalid duration format: a text that is not a lexical form of its type",
        ),
        _ => Error::new(
            codes::C22018,
            "invalid character value for cast: a text that is not a lexical form of its type",
        ),
    }
}

/// The memory the items of `text`, a lexical form of the type named `ty`,
/// take besides the text: none for a type whose values hold no others.
pub(crate) fn nested_memory(ty: &str, text: &str) -> u64 {
    let nested = ["LIST<", "RECORD", "NODE", "RELATIONSHIP", "PATH"];
    if nested.iter().any(|n| ty.starts_with(n)) {
        ITEM * (1 + text.bytes().filter(|b| *b == b',').count() as u64)
    } else {
        0
    }
}

/// Reads `<type name>:<lexical form>` (an `lpg:annotated` CSV field):
/// 22N05 for an unknown type name, else the error of
/// [`lexical_error`].
pub(crate) fn annotated_value(text: &str) -> Result<Value, Error> {
    use crate::types::lexical::{TypeName, parse};
    let (t, rest) = text
        .split_once(':')
        .ok_or_else(|| super::invalid_input("an annotated value without a type name"))?;
    let t = TypeName::parse(t).ok_or_else(|| super::invalid_input("an unknown type name"))?;
    parse(&t, rest).ok_or_else(|| lexical_error(&t))
}

/// Reads the lexical form `text` of type `t`, with the error of
/// [`lexical_error`].
pub(crate) fn typed_value(t: &crate::types::lexical::TypeName, text: &str) -> Result<Value, Error> {
    crate::types::lexical::parse(t, text).ok_or_else(|| lexical_error(t))
}
