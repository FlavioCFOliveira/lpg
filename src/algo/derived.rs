//! Derived graphs on disk (TS-25 Projection; design Q5 §5.4 of M-S8Q;
//! rmp #94): the edge-sized graphs an entry computes from its projection
//! (the simple graph, the sorted target lists, the community net) are
//! compressed sparse row arrays written by one [`CsrBuilder`] sort
//! ([`RunCsr`]) and read like the projection: positioned reads of whole
//! blocks through an inline buffer of [`BUF`] entries, errors kept in the
//! projection's [`Sticky`] cell.
//!
//! * **Simple graph** ([`simple`]): the distinct other ends of each
//!   node's edges, sorted, the node itself left out (rmp #67, #68), as
//!   the in-memory `Simple` of commit `57c9f23` sorted and deduplicated
//!   each node's list.
//! * **Sorted targets** ([`targets`]): the distinct targets of each node's
//!   outgoing edges, the node itself included.
//! * **Sorted edges** ([`sorted_edges`]): every outgoing edge of each node,
//!   by target then forward position, the position as the payload.
//!
//! Every builder pushes its entries in the order the in-memory code
//! pushed them, with a running sequence number as the tie-breaker, so a
//! stable order (and so a floating-point sum) is the in-memory one.

use std::sync::Arc;

use super::mem::Mem;
use super::projection::{BUF, DiskProjection, Ix, RunCsr, Sticky};
use crate::error::Error;
use crate::storage::spill::array::{DiskCsr, Equal};

/// A derived graph on disk (module documentation).
#[derive(Debug)]
pub(crate) struct Derived {
    csr: DiskCsr,
    sticky: Arc<Sticky>,
}

impl Derived {
    /// The derived graph of the CSR `csr`, whose read errors go to
    /// `sticky`.
    pub(crate) fn new(csr: DiskCsr, sticky: Arc<Sticky>) -> Derived {
        Derived { csr, sticky }
    }

    /// The number of nodes.
    pub(crate) fn len(&self) -> usize {
        self.csr.nodes() as usize
    }

    /// The number of entries.
    pub(crate) fn entries(&self) -> usize {
        self.csr.entries() as usize
    }

    /// The error cell the graph's read errors go to.
    pub(crate) fn sticky(&self) -> Arc<Sticky> {
        self.sticky.clone()
    }

    /// The first read error kept in the graph's cell.
    ///
    /// # Errors
    ///
    /// That error.
    pub(crate) fn check(&self) -> Result<(), Error> {
        self.sticky.check()
    }

    fn range(&self, v: usize) -> (u64, u64) {
        self.csr.range(v as u64).unwrap_or_else(|e| {
            self.sticky.fail(e.into());
            (0, 0)
        })
    }

    /// The entries of node `v`.
    pub(crate) fn of(&self, v: usize) -> Nbrs<'_> {
        let (start, end) = self.range(v);
        Nbrs {
            d: self,
            start,
            end,
        }
    }

    /// Whether `b` is among the entries of `a` (which are sorted).
    pub(crate) fn adjacent(&self, a: usize, b: usize) -> bool {
        self.of(a).position(b).is_some()
    }

    /// The payload of the entry `a → b`, if there is one (the entries of
    /// `a` sorted).
    pub(crate) fn payload(&self, a: usize, b: usize) -> Option<u64> {
        let ns = self.of(a);
        let i = ns.position(b)?;
        self.payload_at(ns.start + i as u64)
    }

    /// The entries of node `v` into `cols` and their payloads (0 without
    /// any) into `pays`, both cleared first, by reads of whole blocks: one
    /// read per block instead of one per [`BUF`] entries, for rows read
    /// often (rmp #167). Neither vector grows past a capacity of the row's
    /// length. A read error goes to the graph's cell and leaves both empty.
    pub(crate) fn row_into(&self, v: usize, cols: &mut Vec<u64>, pays: &mut Vec<u64>) {
        let (start, end) = self.range(v);
        let len = (end - start) as usize;
        cols.clear();
        cols.resize(len, 0);
        pays.clear();
        pays.resize(len, 0);
        let mut r = self.csr.col.read(start, cols);
        if r.is_ok()
            && let Some(w) = &self.csr.w
        {
            r = w.read(start, pays);
        }
        if let Err(e) = r {
            self.sticky.fail(e.into());
            cols.clear();
            pays.clear();
        }
    }

    fn payload_at(&self, pos: u64) -> Option<u64> {
        let w = self.csr.w.as_ref()?;
        match w.get(pos) {
            Ok(x) => Some(x),
            Err(e) => {
                self.sticky.fail(e.into());
                None
            }
        }
    }

    fn col_at(&self, pos: u64) -> usize {
        match self.csr.col.get(pos) {
            Ok(x) => x as usize,
            Err(e) => {
                self.sticky.fail(e.into());
                0
            }
        }
    }
}

/// The entries of one node of a [`Derived`] graph: a range of positions.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Nbrs<'a> {
    d: &'a Derived,
    start: u64,
    end: u64,
}

impl<'a> Nbrs<'a> {
    /// The number of entries.
    pub(crate) fn len(&self) -> usize {
        (self.end - self.start) as usize
    }

    /// The entries from index `i` on.
    pub(crate) fn from(&self, i: usize) -> Nbrs<'a> {
        Nbrs {
            d: self.d,
            start: (self.start + i as u64).min(self.end),
            end: self.end,
        }
    }

    /// Entry `i`: one block read.
    pub(crate) fn get(&self, i: usize) -> Option<usize> {
        (i < self.len()).then(|| self.d.col_at(self.start + i as u64))
    }

    /// The index of `x` among sorted entries, by binary search.
    pub(crate) fn position(&self, x: usize) -> Option<usize> {
        let (mut lo, mut hi) = (0usize, self.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.d.col_at(self.start + mid as u64).cmp(&x) {
                std::cmp::Ordering::Equal => return Some(mid),
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        None
    }

    /// Whether `x` is an entry (the entries sorted).
    pub(crate) fn contains(&self, x: usize) -> bool {
        self.position(x).is_some()
    }

    /// The entries in order.
    pub(crate) fn iter(&self) -> NbrIter<'a> {
        NbrIter::new(self.d, self.start, self.end, false)
    }

    /// The entries in order with their payloads.
    pub(crate) fn with_payload(&self) -> NbrIter<'a> {
        NbrIter::new(self.d, self.start, self.end, true)
    }
}

impl<'a> IntoIterator for Nbrs<'a> {
    type Item = usize;
    type IntoIter = NbrIter<'a>;

    fn into_iter(self) -> NbrIter<'a> {
        self.iter()
    }
}

impl<'a> IntoIterator for &Nbrs<'a> {
    type Item = usize;
    type IntoIter = NbrIter<'a>;

    fn into_iter(self) -> NbrIter<'a> {
        self.iter()
    }
}

/// The entries of a range of a [`Derived`] graph, through an inline
/// buffer (module documentation).
#[derive(Debug, Clone)]
pub(crate) struct NbrIter<'a> {
    d: &'a Derived,
    pos: u64,
    end: u64,
    payload: bool,
    col: [u64; BUF],
    pay: [u64; BUF],
    at: usize,
    len: usize,
    /// The entries `at .. len` in place in the arrays' caches, when both
    /// arrays read have the block in their cache (rmp #240).
    run: Option<(&'a [u64], Option<&'a [u64]>)>,
}

impl<'a> NbrIter<'a> {
    fn new(d: &'a Derived, start: u64, end: u64, payload: bool) -> NbrIter<'a> {
        NbrIter {
            d,
            pos: start,
            end,
            payload: payload && d.csr.w.is_some(),
            col: [0; BUF],
            pay: [0; BUF],
            at: 0,
            len: 0,
            run: None,
        }
    }

    /// The next `left` entries at most, in place: up to the end of the
    /// first block that ends.
    #[allow(clippy::type_complexity, reason = "a pair of slices")]
    fn cached_run(
        &self,
        left: usize,
    ) -> crate::storage::error::Result<Option<(&'a [u64], Option<&'a [u64]>)>> {
        let Some(col) = self.d.csr.col.cached_run(self.pos, left)? else {
            return Ok(None);
        };
        if !self.payload {
            return Ok(Some((col, None)));
        }
        let Some(w) = self.d.csr.w.as_ref() else {
            return Ok(None);
        };
        let Some(pay) = w.cached_run(self.pos, col.len())? else {
            return Ok(None);
        };
        let n = col.len().min(pay.len());
        Ok(Some((&col[..n], Some(&pay[..n]))))
    }

    fn refill(&mut self) -> bool {
        let left = (self.end - self.pos) as usize;
        if left == 0 {
            return false;
        }
        let run = match self.cached_run(left) {
            Ok(run) => run,
            Err(e) => {
                self.d.sticky.fail(e.into());
                self.pos = self.end;
                self.len = 0;
                self.at = 0;
                self.run = None;
                return false;
            }
        };
        if let Some(run) = run {
            let n = run.0.len();
            self.run = Some(run);
            self.pos += n as u64;
            self.len = n;
            self.at = 0;
            return true;
        }
        self.run = None;
        let n = left.min(BUF);
        let mut r = self.d.csr.col.read(self.pos, &mut self.col[..n]);
        if r.is_ok()
            && self.payload
            && let Some(w) = &self.d.csr.w
        {
            r = w.read(self.pos, &mut self.pay[..n]);
        }
        if let Err(e) = r {
            self.d.sticky.fail(e.into());
            self.pos = self.end;
            self.len = 0;
            self.at = 0;
            return false;
        }
        self.pos += n as u64;
        self.len = n;
        self.at = 0;
        true
    }

    /// The next entry and its payload (0 without one).
    pub(crate) fn next_pair(&mut self) -> Option<(usize, u64)> {
        if self.at == self.len && !self.refill() {
            return None;
        }
        let i = self.at;
        self.at += 1;
        if let Some((col, pay)) = self.run {
            return Some((col[i] as usize, pay.map_or(0, |p| p[i])));
        }
        Some((self.col[i] as usize, self.pay[i]))
    }
}

impl Iterator for NbrIter<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        self.next_pair().map(|(c, _)| c)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.len - self.at + (self.end - self.pos) as usize;
        (n, Some(n))
    }
}

/// The simple graph of `p` (module documentation) in the run's
/// orientation, or of both directions of every edge if `both` (K-1
/// colouring, rmp #68).
///
/// # Errors
///
/// As [`RunCsr`]; the projection's read errors.
pub(crate) fn simple<I: Ix>(
    p: &DiskProjection<I>,
    mem: &mut Mem<'_>,
    both: bool,
) -> Result<Derived, Error> {
    let n = p.node_count();
    let mut b = RunCsr::new(mem, n, false, Equal::Dedupe);
    let mut seq = 0u64;
    for v in 0..n {
        mem.st.tick()?;
        if both {
            for (w, _) in p.forward(v).chain(p.reverse(v)) {
                if w.index() != v {
                    b.push(mem, v, w.index(), seq, 0)?;
                    seq += 1;
                }
            }
        } else {
            for (w, _) in p.out(v) {
                if w.index() != v {
                    b.push(mem, v, w.index(), seq, 0)?;
                    seq += 1;
                }
            }
        }
    }
    p.check()?;
    Ok(Derived::new(b.finish(mem)?, p.sticky_arc()))
}

/// The sorted distinct targets of every node's outgoing edges
/// (module documentation).
///
/// # Errors
///
/// As [`simple`].
pub(crate) fn targets<I: Ix>(p: &DiskProjection<I>, mem: &mut Mem<'_>) -> Result<Derived, Error> {
    let n = p.node_count();
    let mut b = RunCsr::new(mem, n, false, Equal::Dedupe);
    let mut seq = 0u64;
    for v in 0..n {
        mem.st.tick()?;
        for (w, _) in p.out(v) {
            b.push(mem, v, w.index(), seq, 0)?;
            seq += 1;
        }
    }
    p.check()?;
    Ok(Derived::new(b.finish(mem)?, p.sticky_arc()))
}

/// Every outgoing edge of every node by target, then forward position;
/// the position is the payload (module documentation).
///
/// # Errors
///
/// As [`simple`].
pub(crate) fn sorted_edges<I: Ix>(
    p: &DiskProjection<I>,
    mem: &mut Mem<'_>,
) -> Result<Derived, Error> {
    let n = p.node_count();
    let mut b = RunCsr::new(mem, n, true, Equal::Keep);
    for v in 0..n {
        mem.st.tick()?;
        for (w, slot) in p.out(v) {
            b.push(mem, v, w.index(), slot as u64, slot as u64)?;
        }
    }
    p.check()?;
    Ok(Derived::new(b.finish(mem)?, p.sticky_arc()))
}
