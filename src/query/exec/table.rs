//! Binding tables in a statement (GE02, rmp #581): `TABLE { … }` makes one,
//! and `FOR r IN TABLE t` reads one.
//!
//! A table's rows go to memory that the statement reserves, up to the quota
//! of an operator, and past it to a spill file, as those of a
//! [`RowSpool`](crate::storage::spill::RowSpool) do. Rows within one block
//! never go to a file. The reservation and the file belong to the table: they
//! last as long as its last holder, and the file is open only while it is
//! written or read.

use super::charge::row_size;
use super::ops::{end_row, too_large};
use super::{Cx, Workspace};
use crate::error::Error;
use crate::query::expr::Slot;
use crate::storage::spill::{BLOCK, OP_KIND, SpillWriter, WRITE_BUFFER};
use crate::sync::Arc;
use crate::types::table::{self, READER_MEMORY, Rows, Shape};
use crate::types::{Table, Value};

/// The columns of a table and the slots of the query that fill them.
pub(crate) type Columns = Arc<[(Arc<str>, Slot)]>;

/// Where the rows of a table being made are.
enum Out {
    Memory(Vec<u8>),
    /// In a file, with the buffer a row is encoded in.
    File(Box<SpillWriter>, Vec<u8>),
}

/// A table being made.
pub(crate) struct Builder {
    shape: Shape,
    out: Out,
    ws: Workspace,
}

impl Builder {
    pub(crate) fn new(columns: Arc<[Arc<str>]>) -> Builder {
        Builder {
            shape: Shape::new(columns),
            out: Out::Memory(Vec::new()),
            ws: Workspace::default(),
        }
    }

    /// Adds `row`, one value per column.
    ///
    /// # Errors
    ///
    /// 51N72 or 51N73 when neither one block nor the buffers of a file fit;
    /// I/O errors;
    /// 22N11 for tables nested too deep.
    pub(crate) fn push(&mut self, row: &[Value], cx: &mut Cx<'_>) -> Result<(), Error> {
        cx.st.tick()?;
        let need = 8 + row_size(row);
        cx.walked(need)?;
        self.shape.add(row)?;
        if let Out::Memory(buf) = &mut self.out {
            let need = need as usize;
            let mut fits = buf.len() + need <= buf.capacity();
            if !fits {
                // As `RowSpool::push`: the buffer doubles, both are held while
                // it moves, and the write buffer of a file stays granted.
                let target = (buf.len() + need).max(2 * buf.capacity()).max(BLOCK);
                let more =
                    ((target + buf.capacity() + WRITE_BUFFER) as u64).saturating_sub(self.ws.used);
                fits = more == 0 || self.ws.try_grow(cx, more)?;
                if !fits && target == BLOCK {
                    // The rows fit in one block, and a file would ask for a
                    // larger buffer to write it: they stay in memory.
                    let more = (target + buf.capacity()) as u64;
                    self.ws.must_grow(cx, more.saturating_sub(self.ws.used))?;
                    fits = true;
                }
                if fits {
                    buf.reserve_exact(target - buf.len());
                }
            }
            if fits {
                return table::put_row(row, buf).map_err(too_large);
            }
            self.spill(cx)?;
        }
        let Out::File(w, buf) = &mut self.out else {
            return Err(crate::query::expr::internal("a table that did not spill"));
        };
        let mark = cx.mark();
        cx.encode(row, buf)?;
        w.write(&(buf.len() as u64).to_le_bytes())?;
        w.write(buf)?;
        end_row(cx, mark, [buf]);
        Ok(())
    }

    /// Moves the rows in memory to a file, which takes the next ones.
    fn spill(&mut self, cx: &mut Cx<'_>) -> Result<(), Error> {
        let Out::Memory(buf) = std::mem::replace(&mut self.out, Out::Memory(Vec::new())) else {
            return Err(crate::query::expr::internal("a table that spills twice"));
        };
        let need = (buf.capacity() + WRITE_BUFFER) as u64;
        if self.ws.used < need {
            let more = need - self.ws.used;
            self.ws.must_grow(cx, more)?;
        }
        let file = cx.tx.engine().spill_dir(OP_KIND).create()?;
        let mut w = SpillWriter::new(file, Vec::with_capacity(WRITE_BUFFER))?;
        w.write(&buf)?;
        drop(buf);
        let extra = self.ws.used.saturating_sub(WRITE_BUFFER as u64);
        self.ws.give_back(extra);
        self.ws.trim();
        self.out = Out::File(Box::new(w), Vec::new());
        Ok(())
    }

    /// The table of the rows pushed.
    ///
    /// # Errors
    ///
    /// I/O errors of its file.
    pub(crate) fn finish(mut self, cx: &mut Cx<'_>) -> Result<Arc<Table>, Error> {
        let pins = Arc::downgrade(&cx.st.pins);
        let (rows, held) = match self.out {
            Out::Memory(buf) => {
                let buf = buf.into_boxed_slice();
                let extra = self.ws.used.saturating_sub(buf.len() as u64);
                self.ws.give_back(extra);
                self.ws.trim();
                (Rows::Memory(buf), Some(self.ws))
            }
            Out::File(w, _) => {
                let mut file = w.finish()?.0;
                // Its readers open it for each read: no number of tables
                // reaches the limit of open files.
                file.rest();
                (Rows::File(file), None)
            }
        };
        Ok(self.shape.finish(rows, held, pins))
    }
}

/// A walk through a table, with the memory of its buffer.
pub(crate) struct Reader {
    rows: table::Reader,
    names: Arc<[Arc<str>]>,
    ws: Workspace,
}

impl Reader {
    /// # Errors
    ///
    /// 51N72 or 51N73 when the buffer of a table in a file does not fit.
    pub(crate) fn new(t: Arc<Table>, cx: &mut Cx<'_>) -> Result<Reader, Error> {
        let mut ws = Workspace::default();
        if t.in_file() {
            ws.must_grow(cx, READER_MEMORY as u64)?;
        }
        Ok(Reader {
            names: t.columns().into(),
            rows: table::Reader::new(t),
            ws,
        })
    }

    /// The next row, its values charged as built by the running call.
    ///
    /// # Errors
    ///
    /// 51N72 or 51N73; I/O errors.
    pub(crate) fn row(&mut self, cx: &mut Cx<'_>) -> Result<Option<Vec<Value>>, Error> {
        let ws = &mut self.ws;
        let rec = self.rows.next(&mut |n| {
            let more = n.saturating_sub(ws.used);
            ws.must_grow(cx, more)
        })?;
        rec.map(|rec| cx.decode_row(rec)).transpose()
    }

    /// The next row as a record with one field per column, and the bytes
    /// that it takes.
    ///
    /// # Errors
    ///
    /// As [`Reader::row`].
    pub(crate) fn record(&mut self, cx: &mut Cx<'_>) -> Result<Option<(Value, u64)>, Error> {
        let Some(row) = self.row(cx)? else {
            return Ok(None);
        };
        cx.build(16 + 40 * row.len() as u64)?;
        let fields: Vec<_> = self.names.iter().cloned().zip(row).collect();
        let r = Value::Record(fields.into());
        let bytes = super::value_bytes(&r) as u64;
        Ok(Some((r, bytes)))
    }
}

impl Cx<'_> {
    /// The table of the rows of subplan `sub` run for `row`, the slots
    /// `columns` of each. It runs again for every evaluation, except one that
    /// the planner marks uncorrelated ([`super::State::once`]).
    ///
    /// # Errors
    ///
    /// The subplan's errors; those of [`Builder`].
    pub(super) fn table_of(
        &mut self,
        sub: usize,
        columns: &Columns,
        row: &[Value],
    ) -> Result<Value, Error> {
        let once = self.st.once.get(sub).copied().unwrap_or(false);
        if once && let Some(Some(v)) = self.st.sub_values.get(sub) {
            return Ok(v.clone());
        }
        let mut op = self.st.subs[sub]
            .take()
            .ok_or_else(|| crate::query::expr::internal("a subquery that runs inside itself"))?;
        let at = self.push_arg(row);
        op.0.reset();
        let r = self.collect_table(&mut *op.0, columns);
        self.pop_arg(at);
        self.st.subs[sub] = Some(op);
        let t = r?;
        if let Some(p) = &mut self.st.profile {
            p.evaluated(sub, !t.is_empty());
        }
        let v = Value::Table(t);
        if once && let Some(slot) = self.st.sub_values.get_mut(sub) {
            *slot = Some(v.clone());
        }
        Ok(v)
    }

    fn collect_table(
        &mut self,
        op: &mut dyn super::Operator,
        columns: &Columns,
    ) -> Result<Arc<Table>, Error> {
        let mut b = Builder::new(columns.iter().map(|(n, _)| n.clone()).collect());
        let mut row = Vec::with_capacity(columns.len());
        while let Some(batch) = self.pull(op)? {
            for r in batch.rows() {
                row.clear();
                row.extend(columns.iter().map(|(_, s)| r[*s].clone()));
                b.push(&row, self)?;
            }
        }
        b.finish(self)
    }
}

/// The bytes of the rows in memory of the tables that `v` is or holds, which
/// [`value_bytes`](super::value_bytes) leaves out.
pub(crate) fn table_bytes(v: &Value) -> u64 {
    match v {
        Value::Table(t) => t.bytes(),
        Value::List(l) => l.iter().map(table_bytes).sum(),
        Value::Record(r) => r.iter().map(|(_, v)| table_bytes(v)).sum(),
        _ => 0,
    }
}

/// Whether `v` is a graph or a table, or holds one: a value that no property,
/// export or procedure result has.
pub(crate) fn holds_reference(v: &Value) -> bool {
    match v {
        Value::Graph(_) | Value::Table(_) => true,
        Value::List(l) => l.iter().any(holds_reference),
        Value::Record(r) => r.iter().any(|(_, v)| holds_reference(v)),
        _ => false,
    }
}
