//! The memory of the rows in flight (rmp #386, #415; [TS-20] Memory): the
//! batches the operators hand each other, and the values expressions build.
//!
//! Every operator holds batches: the one it reads, the one it fills. A
//! statement of many operators over wide rows held gigabytes of them, and a
//! chain of `||` built values of any size, outside the memory cap. Both are
//! now charged to one reservation of the statement ([`Ledger`]), which
//! counts against the cap (51N72) and the transaction's memory limit
//! (51N73):
//!
//! * **Batches.** [`Cx::pull`], through which every operator reads its
//!   input, charges the slots of the batch it returns; the charge ends when
//!   the batch is dropped. An operator charges the batch it fills before it
//!   pulls again ([`Queue::settle`](super::ops::Queue::settle)), so only the
//!   batch of the operator running now can be ahead of its charge.
//! * **Batch size.** A batch holds at most [`BATCH`](super::BATCH) rows and
//!   at most the rows that let one batch of every operator fit a quarter of
//!   the memory the statement may use ([`Ledger::sized`]). DataFusion sizes
//!   a batch by rows alone and leaves the batches in flight uncharged, as
//!   small (`datafusion/execution/src/memory_pool/mod.rs`, "Memory
//!   Management Overview"), which many operators over wide rows disprove;
//!   its `MemoryReservation`, which gives its bytes back when dropped, is
//!   the pattern of [`Charge`].
//! * **Values.** An expression that builds a string, a byte string, a list,
//!   a record or a path asks for its bytes before it allocates them
//!   ([`Env::charge`](crate::query::expr::Env::charge)). What an operator's
//!   call built and did not give back belongs to the batch it returns, and to
//!   every batch filled from that one ([`Batch::inherit`](super::Batch::inherit)),
//!   since they share the values. An operator that builds large values ends
//!   its batch early ([`Cx::full`]), and so does one whose batch shares the
//!   large values of batches it has read to their end: a selective operator
//!   below leaves few rows with the charge of all.
//! * **Spilled rows.** A row read back from a spill file, or from a spool, is
//!   charged for what its values take decoded, before they are
//!   ([`Cx::decode_row`]).
//! * **Encoding buffers.** The buffer a row or a key is encoded into gets
//!   its exact size, counted by the encoder without writing and charged first
//!   ([`Cx::encode`], [`Cx::room`]; rmp #433). An operator frees a large one
//!   before its charge ends.
//! * **Statement values.** The value of an uncorrelated value query is kept
//!   for the statement, and so is its charge ([`Cx::keep`]).
//! * **Status.** The bytes built, encoded, compared and read count towards
//!   the status check ([`Cx::walked`]).
//!
//! PERF: a charge below [`SMALL`] is not made, so a narrow query of few rows
//! makes no reservation; the reservation grows by
//! [`CHUNK`](super::CHUNK)s, and a charge allocates nothing except one
//! counter per batch whose values take [`SMALL`] bytes or more.
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md

use super::ops::{corrupt, fresh, too_large};
use super::{BATCH, Batch, Cx, Held, Operator};
use crate::error::Error;
use crate::storage::btree::node::varint_len;
use crate::storage::error::Error as StorageError;
use crate::sync::Arc;
use crate::sync::atomic::{AtomicU64, Ordering};
use crate::types::Value;
use crate::types::record::{self, Built};

/// The size below which the slots of a batch, its values or an operator's
/// row are not charged (TS-08, "Outside the cap").
pub(crate) const SMALL: u64 = 4096;

/// The bytes from which the encoding buffer of a row or a key is charged.
pub(crate) const SCRATCH: u64 = 64 * 1024;

/// The bytes walked or built between two status checks (TS-20 Limits and
/// cancellation): what the slowest function over text, a normalization,
/// passes in a small part of the second a stop may take.
pub(super) const CHECK_BYTES: u64 = 1 << 20;

/// The bytes of released charges the reservation keeps for the next ones.
const SLACK: u64 = 1 << 20;

/// The bytes of a slot.
const SLOT: u64 = size_of::<Value>() as u64;

/// The charges of a statement's rows in flight (module documentation).
#[derive(Debug)]
pub(crate) struct Ledger {
    /// The bytes of the live [`Charge`]s.
    live: Arc<AtomicU64>,
    /// The bytes the running operators' calls built, not yet in a charge.
    pub(super) built: u64,
    held: Held,
    /// The most rows of a batch.
    rows: usize,
    /// The bytes of values at which a batch ends early.
    values: u64,
    /// The bytes walked since the last status check they caused.
    walked: u64,
}

impl Ledger {
    /// The ledger of a statement of `operators` operators over rows of
    /// `width` slots, which may use `memory` bytes: one batch of every
    /// operator takes at most a quarter of them, down to one row each.
    pub(crate) fn sized(memory: u64, operators: usize, width: usize) -> Ledger {
        let share = memory / 4 / (operators.max(1) as u64);
        let row = SLOT * width.max(1) as u64;
        Ledger {
            rows: usize::try_from(share / row)
                .unwrap_or(BATCH)
                .clamp(1, BATCH),
            values: share.clamp(SCRATCH, 4 * SCRATCH),
            live: Arc::default(),
            built: 0,
            walked: 0,
            held: Held::default(),
        }
    }

    /// The bytes charged now.
    fn total(&self) -> u64 {
        // Relaxed: a statement runs on one thread at a time.
        self.live.load(Ordering::Relaxed).saturating_add(self.built)
    }

    /// The bytes charged (tests).
    #[cfg(test)]
    pub(super) fn charged(&self) -> u64 {
        self.total()
    }
}

impl Default for Ledger {
    /// The ledger of a statement whose memory limits no batch.
    fn default() -> Ledger {
        Ledger::sized(u64::MAX, 1, 1)
    }
}

/// Bytes counted in a [`Ledger`] until dropped.
#[derive(Debug)]
pub(crate) struct Charge {
    live: Arc<AtomicU64>,
    bytes: u64,
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.live.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// The charges of a batch: its slots, and the values it shares with the
/// batches it was filled from. A copy of a batch has none, and they are no
/// part of its value.
#[derive(Debug, Default)]
pub(super) struct Charges {
    slots: Option<Charge>,
    values: Vec<Arc<Charge>>,
}

impl Clone for Charges {
    fn clone(&self) -> Charges {
        Charges::default()
    }
}

impl PartialEq for Charges {
    fn eq(&self, _: &Charges) -> bool {
        true
    }
}

impl Charges {
    /// Adds the value charges of `from`; returns the bytes of those it did
    /// not have.
    pub(super) fn inherit(&mut self, from: &Charges) -> u64 {
        from.values.iter().map(|c| self.share(c)).sum()
    }

    /// Adds the value charge `c`; returns its bytes, 0 if it had it.
    pub(super) fn share(&mut self, c: &Arc<Charge>) -> u64 {
        if self.values.iter().any(|x| Arc::ptr_eq(x, c)) {
            return 0;
        }
        self.values.push(c.clone());
        c.bytes
    }

    /// The bytes of the values it shares.
    pub(super) fn value_bytes(&self) -> u64 {
        self.values.iter().map(|c| c.bytes).sum()
    }

    /// Ends its share of every value: for a batch without a row.
    pub(super) fn clear_values(&mut self) {
        self.values.clear();
    }

    /// Whether the batch shares charged values.
    pub(super) fn has_values(&self) -> bool {
        !self.values.is_empty()
    }
}

/// The bytes `v` holds on the heap besides those of the values it shares.
pub(crate) fn shallow_bytes(v: &Value) -> u64 {
    (match v {
        Value::String(s) => 16 + s.len(),
        Value::Bytes(b) => 16 + b.len(),
        Value::List(l) => 16 + 24 * l.len(),
        Value::Record(r) => 16 + 40 * r.len(),
        Value::Path(p) => 16 + 8 * p.len(),
        Value::Numeric(_) => crate::types::numeric::BYTES,
        _ => 0,
    }) as u64
}

/// The bytes [`record::encode_shared_row`] writes for `row`.
pub(super) fn row_size(row: &[Value]) -> u64 {
    record::shared_row_size(row)
}

impl super::State {
    /// Counts `bytes` that the statement is about to walk, and checks its
    /// status each time they pass [`CHECK_BYTES`]:
    /// [`State::tick`](super::State::tick) counts rows, whatever a row
    /// costs.
    ///
    /// # Errors
    ///
    /// The status check's error.
    pub(crate) fn walked(&mut self, bytes: u64) -> Result<(), Error> {
        let l = &mut self.ledger;
        l.walked = l.walked.saturating_add(bytes);
        if l.walked < CHECK_BYTES {
            return Ok(());
        }
        l.walked = 0;
        self.check_now()
    }
}

impl Cx<'_> {
    /// The next batch of `op`, its slots and the values its call built
    /// charged (module documentation).
    ///
    /// # Errors
    ///
    /// The operator's; 51N72 or 51N73 when the memory refuses.
    pub(crate) fn pull(&mut self, op: &mut dyn Operator) -> Result<Option<Batch>, Error> {
        let mark = self.mark();
        let r = match op.next_batch(self) {
            Ok(r) => r,
            Err(e) => {
                // The statement may go on without the values of the failed
                // call ([`super::deferred`]).
                self.forget(mark);
                return Err(e);
            }
        };
        let built = self.claim(mark);
        let Some(mut b) = r else {
            return Ok(None);
        };
        if let Some(c) = built {
            b.charges.values.push(Arc::new(c));
        }
        self.settle(&mut b.charges, b.data.capacity())?;
        Ok(Some(b))
    }

    /// The bytes built so far, for [`Cx::full`], [`Cx::forget`] and
    /// [`Cx::claim`].
    pub(super) fn mark(&self) -> u64 {
        self.st.ledger.built
    }

    /// Ends the charge of what was built since `mark`: values that were
    /// only needed to compute others.
    pub(super) fn forget(&mut self, mark: u64) {
        let b = &mut self.st.ledger.built;
        *b = mark.min(*b);
    }

    /// Turns what was built since `mark` into a charge of its own; `None`
    /// when it is below [`SMALL`].
    pub(super) fn claim(&mut self, mark: u64) -> Option<Charge> {
        let bytes = self.st.ledger.built.saturating_sub(mark);
        self.forget(mark);
        (bytes >= SMALL).then(|| self.count(bytes))
    }

    /// A charge of `bytes`, not yet reserved.
    fn count(&mut self, bytes: u64) -> Charge {
        let live = self.st.ledger.live.clone();
        live.fetch_add(bytes, Ordering::Relaxed);
        Charge { live, bytes }
    }

    /// Whether a batch of `rows` rows is full: in rows, or with the values
    /// built since `mark`.
    pub(super) fn full(&self, rows: usize, mark: u64) -> bool {
        rows >= self.st.ledger.rows
            || self.st.ledger.built.saturating_sub(mark) >= self.st.ledger.values
    }

    /// The bytes of values at which a batch ends early.
    pub(super) fn batch_values(&self) -> u64 {
        self.st.ledger.values
    }

    /// The most rows of a batch.
    pub(super) fn batch_rows(&self) -> usize {
        self.st.ledger.rows
    }

    /// Charges the `capacity` slots of the batch of `c` where they passed
    /// what is charged.
    pub(super) fn settle(&mut self, c: &mut Charges, capacity: usize) -> Result<(), Error> {
        let bytes = SLOT * capacity as u64;
        let have = c.slots.as_ref().map_or(0, |c| c.bytes);
        if bytes < SMALL || bytes <= have {
            return Ok(());
        }
        c.slots = Some(self.count(bytes));
        self.reserve()
    }

    /// A charge for the copy of a row an operator keeps across calls.
    pub(super) fn keep_row(&mut self) -> Result<Option<Charge>, Error> {
        let bytes = SLOT * self.st.width as u64;
        if bytes < SMALL {
            return Ok(None);
        }
        let c = self.count(bytes);
        self.reserve()?;
        Ok(Some(c))
    }

    /// Encodes `row`, to be read back, into `buf`, which gets the exact size of the encoding,
    /// charged first when it is large ([`Cx::room`]).
    ///
    /// # Errors
    ///
    /// 51N72 or 51N73 when the memory refuses; an invalid argument for a row
    /// that the row codec cannot encode.
    pub(super) fn encode(&mut self, row: &[Value], buf: &mut Vec<u8>) -> Result<(), Error> {
        self.room(buf, row_size(row))?;
        record::encode_shared_row(row, buf).map_err(too_large)
    }

    /// As [`Cx::encode`], for a record that is compared: equal rows give the
    /// same bytes, whatever values they share.
    ///
    /// # Errors
    ///
    /// As [`Cx::encode`].
    pub(super) fn encode_key(&mut self, row: &[Value], buf: &mut Vec<u8>) -> Result<(), Error> {
        let slots = row.iter().map(record::value_size).sum::<u64>();
        self.room(buf, varint_len(row.len() as u64) as u64 + slots)?;
        record::encode_row(row, buf).map_err(too_large)
    }

    /// Empties `buf` and gives it room for `bytes` bytes, charged first when
    /// they are [`SCRATCH`] or more. The operator frees the buffer
    /// ([`fresh`]) before it ends the charge ([`Cx::forget`]).
    ///
    /// # Errors
    ///
    /// 51N72 or 51N73 when the memory refuses.
    pub(super) fn room(&mut self, buf: &mut Vec<u8>, bytes: u64) -> Result<(), Error> {
        fresh(buf);
        self.exact(bytes)?;
        let n = bytes as usize;
        // A small one is a power of two: rows that grow little by little do
        // not move it each time, and it stays within `SCRATCH`.
        buf.reserve_exact(if bytes < SCRATCH {
            n.next_power_of_two()
        } else {
            n
        });
        Ok(())
    }

    /// Charges a buffer allocated at `bytes` bytes, when it is large.
    ///
    /// # Errors
    ///
    /// 51N72 or 51N73 when the memory refuses.
    pub(super) fn exact(&mut self, bytes: u64) -> Result<(), Error> {
        if bytes < SCRATCH {
            self.walked(bytes)
        } else {
            self.build(bytes)
        }
    }

    /// Charges a buffer that the operator lets grow while it encodes `row`
    /// into it, when it is large.
    ///
    /// # Errors
    ///
    /// 51N72 or 51N73 when the memory refuses.
    pub(super) fn scratch(&mut self, row: &[Value]) -> Result<(), Error> {
        self.growing(row_size(row))
    }

    /// Charges a buffer that grows to `bytes` bytes, when it is large.
    ///
    /// # Errors
    ///
    /// 51N72 or 51N73 when the memory refuses.
    pub(super) fn growing(&mut self, bytes: u64) -> Result<(), Error> {
        self.walked(bytes)?;
        if bytes < SCRATCH {
            return Ok(());
        }
        // A growing vector holds up to twice its bytes.
        self.build(bytes.saturating_mul(2))
    }

    /// Counts `bytes` as built by the running call, reserving them first.
    pub(super) fn build(&mut self, bytes: u64) -> Result<(), Error> {
        self.walked(bytes)?;
        let l = &mut self.st.ledger;
        l.built = l.built.saturating_add(bytes);
        if l.built < SMALL {
            return Ok(());
        }
        self.reserve()
    }

    /// Decodes a row that was spilled, its values charged as built by the
    /// running call, before they are: the encoding of a list of small
    /// integers takes a tenth of the list's memory. The row's slots belong to
    /// the batch it goes to.
    ///
    /// # Errors
    ///
    /// 51N72 or 51N73 when the memory refuses; an I/O error for a record that
    /// does not decode.
    pub(super) fn decode_row(&mut self, rec: &[u8]) -> Result<Vec<Value>, Error> {
        self.decode(record::row_built(rec), || record::decode_row(rec))
    }

    /// The value `f` decodes, which takes `built`, charged first.
    ///
    /// # Errors
    ///
    /// As [`Cx::decode_row`].
    pub(super) fn decode<T>(
        &mut self,
        built: Option<Built>,
        f: impl FnOnce() -> Option<T>,
    ) -> Result<T, Error> {
        let Built { bytes, copied } = built.ok_or_else(corrupt)?;
        self.build(bytes + 2 * copied)?;
        let v = f().ok_or_else(corrupt)?;
        // The vectors the slices were read into are gone.
        self.st.ledger.built = self.st.ledger.built.saturating_sub(2 * copied);
        Ok(v)
    }

    /// Counts `bytes` of a value the statement keeps until it ends.
    ///
    /// # Errors
    ///
    /// 51N72 or 51N73 when the memory refuses.
    pub(super) fn keep(&mut self, bytes: u64) -> Result<(), Error> {
        self.st.ledger.live.fetch_add(bytes, Ordering::Relaxed);
        self.reserve()
    }

    /// As [`State::walked`](super::State::walked).
    ///
    /// # Errors
    ///
    /// The status check's error.
    pub(super) fn walked(&mut self, bytes: u64) -> Result<(), Error> {
        self.st.walked(bytes)
    }

    /// Makes the reservation cover the charges, and gives back what it
    /// holds far beyond them.
    fn reserve(&mut self) -> Result<(), Error> {
        let total = self.st.ledger.total();
        let used = self.st.ledger.held.used();
        if total > used {
            // The limits come first: the sum that `Held` keeps must not
            // overflow with a size no memory can hold.
            self.within_memory(total)?;
            // Taken out of the state while it reserves, which needs the
            // whole context.
            let mut held = std::mem::take(&mut self.st.ledger.held);
            let r = held.grow(self, total - used);
            self.st.ledger.held = held;
            return r;
        }
        if used - total > SLACK {
            self.st.ledger.held.shrink_to(total);
        }
        Ok(())
    }

    /// Gives back what the reservation holds past the charges: those that
    /// ended since it last grew; and the element cache.
    pub(super) fn trim(&mut self) {
        self.drop_elements();
        let l = &mut self.st.ledger;
        let total = l.total();
        if l.held.reserved() > total {
            l.held.shrink_to(total);
        }
    }

    /// Fails when `bytes` alone pass what the statement may ever hold.
    ///
    /// # Errors
    ///
    /// 51N73 past the transaction's memory limit, 51N72 past the cap.
    pub(super) fn within_memory(&self, bytes: u64) -> Result<(), Error> {
        if let Some(limit) = self.tx.memory_limit.filter(|l| bytes > *l) {
            return Err(StorageError::TransactionMemoryLimit { limit }.into());
        }
        if bytes > self.tx.engine().core().accountant.cap() {
            return Err(StorageError::MemoryLimit { requested: bytes }.into());
        }
        Ok(())
    }
}
