//! Binding tables as values (GE02, rmp #581).
//!
//! A [`Table`] is immutable and reference-counted. Its rows are one stream
//! of records, a length and [`record::encode_row`], in memory or in a spill
//! file, so that any number of readers go through it at once.
//!
//! - **Equality.** Two tables are equal when they have the same columns, in
//!   any order, and the same rows, in any order and as often, a value equal
//!   to another one as in `DISTINCT` (a NULL equals a NULL). They are
//!   compared by a 128-bit digest of their contents, made while the rows are
//!   added: the sum over the rows of a hash of their key encodings
//!   ([`key`]), which no order of the rows changes.
//! - **In a row that spills.** A row holds a table by its number in
//!   [`LIVE`], so a spilled row does not copy the table. The statement that
//!   spills the row keeps the table until it ends ([`Pins`]).
//!
//! The rows of a binding table have an order only where the query that made
//! it gave one; the table keeps the order it was made in.

use std::collections::HashMap;
use std::hash::Hasher;
use std::sync::{LazyLock, Mutex, PoisonError, Weak};

use super::limits;
use super::{Value, key, record};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::storage::spill::{BLOCK, SpillFile, WRITE_BUFFER};
use crate::sync::Arc;

/// The live tables by number. The locks here are `std`'s, not the facade's:
/// one of `loom` cannot be in a static, and no model holds a table. For the rows that hold one in their encoding.
static LIVE: LazyLock<Mutex<Live>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct Live {
    next: u64,
    tables: HashMap<u64, Weak<Table>>,
}

fn live() -> std::sync::MutexGuard<'static, Live> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The tables that the spilled rows of one statement hold.
#[derive(Debug, Default)]
pub(crate) struct Pins(Mutex<HashMap<u64, Arc<Table>>>);

/// The rows of a table, one record after the other.
pub(crate) enum Rows {
    Memory(Box<[u8]>),
    File(SpillFile),
}

/// A binding table: named columns and rows. [`Value::Table`] holds one, as a
/// parameter (GE04), in a statement or in a result column.
///
/// ```
/// use lpg::{Table, Value};
///
/// let ages = Table::new(
///     ["name", "age"],
///     [
///         vec![Value::string("Ana"), Value::Int(41)],
///         vec![Value::string("Rui"), Value::Null],
///     ],
/// )?;
/// assert_eq!((ages.columns().len(), ages.len()), (2, 2));
/// let parameter = Value::Table(ages);
/// # Ok::<(), lpg::Error>(())
/// ```
pub struct Table {
    id: u64,
    columns: Arc<[Arc<str>]>,
    len: u64,
    digest: [u64; 2],
    rows: Rows,
    /// The tables its rows hold: a row holds their numbers only.
    _inner: HashMap<u64, Arc<Table>>,
    /// Whether a row holds a node, an edge or a path.
    elements: bool,
    /// The levels of tables inside tables, this one included.
    depth: usize,
    /// Of the statement that made it.
    pins: Weak<Pins>,
    /// The memory reserved for the rows, until the table is dropped.
    _held: Option<crate::query::exec::Workspace>,
}

impl std::fmt::Debug for Table {
    /// The columns and the number of rows: never a value.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Table")
            .field("columns", &self.columns)
            .field("rows", &self.len)
            .finish_non_exhaustive()
    }
}

impl Drop for Table {
    fn drop(&mut self) {
        live().tables.remove(&self.id);
    }
}

impl PartialEq for Table {
    /// Equality of the contents (module documentation).
    fn eq(&self, o: &Table) -> bool {
        self.identity() == o.identity()
    }
}

/// The two hashes of a table's digest.
struct Digest([std::hash::DefaultHasher; 2]);

impl Digest {
    fn new() -> Digest {
        let of = |seed: u8| {
            let mut h = std::hash::DefaultHasher::new();
            h.write_u8(seed);
            h
        };
        Digest([of(0), of(1)])
    }

    fn finish(self) -> [u64; 2] {
        self.0.map(|h| h.finish())
    }
}

impl key::Out for Digest {
    fn push(&mut self, b: u8) {
        self.0.iter_mut().for_each(|h| h.write_u8(b));
    }

    fn extend_from_slice(&mut self, b: &[u8]) {
        self.0.iter_mut().for_each(|h| h.write(b));
    }
}

/// What a table's rows add up to while it is made.
#[derive(Debug)]
pub(crate) struct Shape {
    columns: Arc<[Arc<str>]>,
    /// The columns in the order of their names.
    order: Vec<usize>,
    len: u64,
    digest: [u64; 2],
    /// The tables that the rows hold, by number.
    inner: HashMap<u64, Arc<Table>>,
    elements: bool,
    depth: usize,
}

impl Shape {
    /// A table of `columns`, whose names are distinct, without rows.
    pub(crate) fn new(columns: Arc<[Arc<str>]>) -> Shape {
        let mut order: Vec<usize> = (0..columns.len()).collect();
        order.sort_by(|a, b| columns[*a].as_bytes().cmp(columns[*b].as_bytes()));
        Shape {
            columns,
            order,
            len: 0,
            digest: [0; 2],
            inner: HashMap::new(),
            elements: false,
            depth: 1,
        }
    }

    /// Counts `row`, one value per column.
    ///
    /// # Errors
    ///
    /// 22N11 for a table nested more than [`limits::MAX_DEPTH`] levels deep.
    pub(crate) fn add(&mut self, row: &[Value]) -> Result<(), Error> {
        let mut d = Digest::new();
        for &c in &self.order {
            key::encode(&row[c], &mut d);
        }
        for (sum, h) in self.digest.iter_mut().zip(d.finish()) {
            *sum = sum.wrapping_add(h);
        }
        self.len += 1;
        for v in row {
            self.reach(v);
        }
        if self.depth > limits::MAX_DEPTH {
            return Err(Error::new(
                codes::C22N11,
                format!(
                    "invalid argument: a TABLE nests more than {} levels deep",
                    limits::MAX_DEPTH
                ),
            ));
        }
        Ok(())
    }

    /// Notes the tables and the elements that `v` holds.
    fn reach(&mut self, v: &Value) {
        match v {
            Value::Node(_) | Value::Edge(_) | Value::Path(_) => self.elements = true,
            Value::Table(t) => {
                self.elements |= t.elements;
                self.depth = self.depth.max(t.depth + 1);
                self.inner.entry(t.id).or_insert_with(|| t.clone());
            }
            Value::List(l) => l.iter().for_each(|v| self.reach(v)),
            Value::Record(r) => r.iter().for_each(|(_, v)| self.reach(v)),
            _ => {}
        }
    }

    /// The table of the rows added, written to `rows`.
    pub(crate) fn finish(
        self,
        rows: Rows,
        held: Option<crate::query::exec::Workspace>,
        pins: Weak<Pins>,
    ) -> Arc<Table> {
        let mut live = live();
        live.next += 1;
        let id = live.next;
        let t = Arc::new(Table {
            id,
            columns: self.columns,
            len: self.len,
            digest: self.digest,
            rows,
            _inner: self.inner,
            elements: self.elements,
            depth: self.depth,
            pins,
            _held: held,
        });
        live.tables.insert(id, Arc::downgrade(&t));
        t
    }
}

/// Appends the record of `row` to `out`.
///
/// # Errors
///
/// [`record::TooLarge`] for a value that no record holds.
pub(crate) fn put_row(row: &[Value], out: &mut Vec<u8>) -> Result<(), record::TooLarge> {
    let at = out.len();
    out.extend_from_slice(&[0; 8]);
    record::encode_row(row, out)?;
    let n = (out.len() - at - 8) as u64;
    out[at..at + 8].copy_from_slice(&n.to_le_bytes());
    Ok(())
}

impl Table {
    /// A table of `columns` and `rows`, each row with one value per column.
    ///
    /// # Errors
    ///
    /// 22N11 for a column name that is empty or occurs twice, a row with
    /// another number of values, and a value past the limits of a parameter.
    pub fn new<C, R>(columns: C, rows: R) -> Result<Arc<Table>, Error>
    where
        C: IntoIterator,
        C::Item: Into<String>,
        R: IntoIterator<Item = Vec<Value>>,
    {
        let bad = |what: String| Error::new(codes::C22N11, format!("invalid argument: {what}"));
        let names: Vec<Arc<str>> = columns
            .into_iter()
            .map(|c| Arc::from(c.into().as_str()))
            .collect();
        if names.iter().any(|n| n.is_empty() || n.contains('\0')) {
            return Err(bad("a column name that is empty or holds U+0000".into()));
        }
        if limits::repeats(names.iter().map(|n| &**n)) {
            return Err(bad("a table with two columns of one name".into()));
        }
        let mut shape = Shape::new(names.into());
        let mut out = Vec::new();
        for row in rows {
            if row.len() != shape.columns.len() {
                return Err(bad(format!(
                    "a row of {} values in a table of {} columns",
                    row.len(),
                    shape.columns.len()
                )));
            }
            for v in &row {
                limits::enter(v, limits::MAX_BYTES)
                    .map_err(|r| crate::query::exec::refused("a value of a table", r))?;
            }
            shape.add(&row)?;
            put_row(&row, &mut out)
                .map_err(|_| bad("a value of a table that no record holds".into()))?;
        }
        Ok(shape.finish(Rows::Memory(out.into_boxed_slice()), None, Weak::new()))
    }

    /// The columns, in order.
    #[must_use]
    pub fn columns(&self) -> &[Arc<str>] {
        &self.columns
    }

    /// The number of rows.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether it has no row.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The rows, in their order, one value per column. A large table reads
    /// them from a file as the iterator goes on, which blocks the thread.
    ///
    /// An item is an error when the file cannot be read or is damaged; no
    /// row follows it.
    pub fn rows(self: &Arc<Self>) -> impl Iterator<Item = Result<Vec<Value>, Error>> + use<> {
        let mut r = Some(Reader::new(self.clone()));
        std::iter::from_fn(move || {
            let row = r.as_mut()?.row(&mut |_| Ok(())).transpose();
            if !matches!(row, Some(Ok(_))) {
                r = None;
            }
            row
        })
    }

    /// Whether a row holds a node, an edge or a path.
    pub(crate) fn has_elements(&self) -> bool {
        self.elements
    }

    /// Whether its rows are in a file.
    pub(crate) fn in_file(&self) -> bool {
        matches!(self.rows, Rows::File(_))
    }

    /// The bytes of its rows in memory.
    pub(crate) fn bytes(&self) -> u64 {
        match &self.rows {
            Rows::Memory(b) => b.len() as u64,
            Rows::File(_) => 0,
        }
    }

    /// What equal tables share, and only they (module documentation).
    pub(crate) fn identity(&self) -> (u64, [u64; 2], Vec<&[u8]>) {
        let mut names: Vec<&[u8]> = self.columns.iter().map(|c| c.as_bytes()).collect();
        names.sort_unstable();
        (self.len, self.digest, names)
    }

    /// Its number, for a row that is encoded; `keep` when the row will be
    /// read back.
    pub(crate) fn number(self: &Arc<Self>, keep: bool) -> u64 {
        if keep && let Some(p) = self.pins.upgrade() {
            p.0.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(self.id)
                .or_insert_with(|| self.clone());
        }
        self.id
    }

    /// The live table of [`Table::number`] `id`.
    pub(crate) fn by_number(id: u64) -> Option<Arc<Table>> {
        live().tables.get(&id)?.upgrade()
    }
}

/// The memory a [`Reader`] of a table in a file takes for its blocks; more
/// while it is at a longer row.
pub(crate) const READER_MEMORY: usize = WRITE_BUFFER;

/// A walk through the rows of a table, in their order.
#[derive(Debug)]
pub(crate) struct Reader {
    table: Arc<Table>,
    /// The next byte of a table in memory.
    at: usize,
    /// Of one in a file: the payload read and not passed yet, from `at` on,
    /// and the next block.
    buf: Vec<u8>,
    block: u64,
}

impl Reader {
    pub(crate) fn new(table: Arc<Table>) -> Reader {
        Reader {
            table,
            at: 0,
            buf: Vec::new(),
            block: 0,
        }
    }

    /// The bytes the buffer needs for the record of `n` bytes that comes
    /// next, when it is longer than [`READER_MEMORY`].
    fn blocks_for(&self, n: usize) -> u64 {
        let more = n.saturating_sub(self.buf.len() - self.at);
        more.div_ceil(crate::storage::spill::PAYLOAD) as u64
    }

    /// Reads blocks until the buffer holds `n` bytes from `at` on; `false`
    /// at the end of the file. `room` is asked for the bytes of a buffer
    /// longer than [`READER_MEMORY`].
    fn fill(
        &mut self,
        n: usize,
        room: &mut dyn FnMut(u64) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        if self.buf.len() - self.at >= n {
            return Ok(true);
        }
        let Rows::File(f) = &self.table.rows else {
            return Ok(false);
        };
        let left = f.blocks() - self.block;
        let need = self.blocks_for(n);
        if need > left {
            return Ok(false);
        }
        self.buf.drain(..self.at);
        self.at = 0;
        let fit = (READER_MEMORY.saturating_sub(self.buf.len()) / BLOCK) as u64;
        let blocks = need.max(fit).min(left);
        let size = self.buf.len() + blocks as usize * BLOCK;
        if size > READER_MEMORY && size > self.buf.capacity() {
            room(size as u64)?;
        }
        self.buf.reserve_exact(blocks as usize * BLOCK);
        let first = self.block;
        f.read_blocks(first, blocks, &mut self.buf)?;
        self.block += blocks;
        Ok(true)
    }

    /// The record of the next row, `None` after the last. `room` is called
    /// before a buffer for a long record is made, with its bytes.
    ///
    /// # Errors
    ///
    /// Those of `room`; an I/O error of the file; one for a damaged record.
    pub(crate) fn next(
        &mut self,
        room: &mut dyn FnMut(u64) -> Result<(), Error>,
    ) -> Result<Option<&[u8]>, Error> {
        let bad = || {
            Error::from(crate::storage::error::Error::Corruption(
                "a row of a binding table does not decode".into(),
            ))
        };
        let len = |b: &[u8]| {
            let n = b.get(..8)?.try_into().ok()?;
            usize::try_from(u64::from_le_bytes(n)).ok()
        };
        if self.table.in_file() {
            if !self.fill(8, room)? {
                return Ok(None);
            }
            let n = len(&self.buf[self.at..]).ok_or_else(bad)?;
            let whole = n.checked_add(8).ok_or_else(bad)?;
            if !self.fill(whole, room)? {
                return Err(bad());
            }
            let start = self.at + 8;
            self.at += whole;
            return Ok(Some(&self.buf[start..start + n]));
        }
        let Rows::Memory(b) = &self.table.rows else {
            return Ok(None);
        };
        if self.at == b.len() {
            return Ok(None);
        }
        let start = self.at + 8;
        let n = len(&b[self.at..]).ok_or_else(bad)?;
        let end = start.checked_add(n).ok_or_else(bad)?;
        let rec = b.get(start..end).ok_or_else(bad)?;
        self.at = end;
        Ok(Some(rec))
    }

    /// The next row, one value per column.
    ///
    /// # Errors
    ///
    /// As [`Reader::next`].
    pub(crate) fn row(
        &mut self,
        room: &mut dyn FnMut(u64) -> Result<(), Error>,
    ) -> Result<Option<Vec<Value>>, Error> {
        match self.next(room)? {
            None => Ok(None),
            Some(rec) => match record::decode_row(rec) {
                Some(row) => Ok(Some(row)),
                None => Err(crate::storage::error::Error::Corruption(
                    "a row of a binding table does not decode".into(),
                )
                .into()),
            },
        }
    }
}
