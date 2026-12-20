use std::path::Path;

use rand::{Rng, SeedableRng};

use super::*;
use crate::obs::recording::RecordingSink;
use crate::storage::engine::Engine;
use crate::storage::spill::{Fixed, TMP};
use crate::storage::{FsStorage, Storage};
use crate::sync::Arc;
use crate::test_support::{OWNER, graph_dir};

const CAP: u64 = 16 << 20;

fn engine(dir: &Path) -> Engine {
    let storage: Arc<dyn Storage> = Arc::new(FsStorage);
    Engine::create(dir, storage, CAP, OWNER, Arc::new(RecordingSink::default())).unwrap()
}

fn tmp_len(dir: &Path) -> usize {
    std::fs::read_dir(dir.join(TMP)).unwrap().count()
}

/// rmp #93: arrays of every width round-trip across block boundaries;
/// `read` of any range and `get` equal the written elements; a cursor
/// reads them in order with one read per block; the files are named
/// `proj-<n>-<array>` and removed when the arrays are dropped.
#[test]
fn block_arrays_round_trip() {
    let d = graph_dir();
    let e = engine(d.path());
    let mut dir = e.spill_dir("proj");
    let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(93);
    for n in [0u64, 1, 510, 511, 512, 1021, 1022, 1023, 5000] {
        let xs: Vec<u64> = (0..n).map(|_| r.next_u64()).collect();
        let mut w = ArrayWriter::<u64>::new(&mut dir, "ids").unwrap();
        let mut w32 = ArrayWriter::<u32>::new(&mut dir, "col").unwrap();
        let mut wf = ArrayWriter::<f64>::new(&mut dir, "w").unwrap();
        for x in &xs {
            w.push(*x).unwrap();
            w32.push(*x as u32).unwrap();
            wf.push(f64::from_bits(*x)).unwrap();
        }
        let (a, a32, af) = (
            w.finish().unwrap(),
            w32.finish().unwrap(),
            wf.finish().unwrap(),
        );
        assert_eq!((a.len(), a32.len(), af.len()), (n, n, n));
        if n > 0 {
            let name = a
                .path()
                .unwrap()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            assert!(
                name.starts_with("proj-") && name.ends_with("-ids"),
                "{name}"
            );
        }
        for _ in 0..20.min(n) {
            let i = r.next_u64() % n;
            assert_eq!(a.get(i).unwrap(), xs[i as usize]);
            assert_eq!(a32.get(i).unwrap(), xs[i as usize] as u32);
            assert_eq!(af.get(i).unwrap().to_bits(), xs[i as usize]);
            let len = (r.next_u64() % (n - i + 1)) as usize;
            let mut out = vec![0u64; len];
            a.read(i, &mut out).unwrap();
            assert_eq!(out, xs[i as usize..i as usize + len]);
            let mut out = vec![0u32; len];
            a32.read(i, &mut out).unwrap();
            assert!(
                out.iter()
                    .zip(&xs[i as usize..])
                    .all(|(g, x)| *g == *x as u32)
            );
        }
        assert!(a.get(n).is_err());
        let before = a.reads();
        let mut c = a.cursor(0);
        let mut got = Vec::new();
        while let Some(x) = c.next_elem().unwrap() {
            got.push(x);
        }
        assert_eq!(got, xs);
        assert_eq!(a.reads() - before, n.div_ceil(511), "one read per block");
    }
    assert_eq!(
        tmp_len(d.path()),
        0,
        "every array file removed with its array"
    );
}

/// rmp #93: a flipped byte in an array file fails the reads of its block
/// with an `InvalidData` error, not the other blocks.
#[test]
fn a_damaged_block_fails_its_reads() {
    let d = graph_dir();
    let e = engine(d.path());
    let mut dir = e.spill_dir("proj");
    let mut w = ArrayWriter::<u64>::new(&mut dir, "ids").unwrap();
    for x in 0..2000u64 {
        w.push(x).unwrap();
    }
    let a = w.finish().unwrap();
    let path = a.path().unwrap().to_path_buf();
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[BLOCK + 100] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(a.get(10).unwrap(), 10);
    let err = a.get(600).unwrap_err();
    assert!(
        matches!(&err, Error::Io(io) if io.kind() == std::io::ErrorKind::InvalidData),
        "{err:?}"
    );
    assert!(a.read(500, &mut [0u64; 20]).is_err());
}

/// The in-memory model of a [`CsrBuilder`].
fn model(n: u64, entries: &[(u64, u64, u64, f64)], equal: Equal) -> (Vec<u64>, Vec<u64>, Vec<f64>) {
    let mut es = entries.to_vec();
    es.sort_by_key(|a| (a.0, a.1, a.2));
    let mut row = vec![0u64];
    let (mut col, mut w) = (Vec::new(), Vec::new());
    for v in 0..n {
        let mut last = None;
        for e in es.iter().filter(|e| e.0 == v) {
            match (equal, last) {
                (Equal::Dedupe, Some(t)) if t == e.1 => {}
                (Equal::Sum, Some(t)) if t == e.1 => *w.last_mut().unwrap() += e.3,
                _ => {
                    col.push(e.1);
                    w.push(e.3);
                }
            }
            last = Some(e.1);
        }
        row.push(col.len() as u64);
    }
    (row, col, w)
}

fn all<T: Elem>(a: &BlockArray<T>) -> Vec<T> {
    let mut out = vec![T::default(); a.len() as usize];
    a.read(0, &mut out).unwrap();
    out
}

/// rmp #94: the CSR builder equals its in-memory model for every way of
/// treating equal entries, in memory and with the sort spilled to runs
/// (a budget of the sorter's minimum); sums are bit-equal, added in `tie`
/// order; no file is left.
#[test]
fn csr_builder_equals_its_model() {
    let d = graph_dir();
    let e = engine(d.path());
    let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(94);
    for (n, m) in [(1u64, 0usize), (7, 30), (300, 20_000)] {
        let entries: Vec<(u64, u64, u64, f64)> = (0..m as u64)
            .map(|seq| {
                let x =
                    f64::from(r.next_u32() % 1000) / 7.0 * if seq % 3 == 0 { 1e16 } else { 1.0 };
                (r.next_u64() % n, r.next_u64() % n.min(9), seq, x)
            })
            .collect();
        for equal in [Equal::Keep, Equal::Dedupe, Equal::Sum] {
            for memory in [8u64 << 20, crate::storage::sort::MIN_MEMORY] {
                let mut b = Fixed::reserve(&e.core().pool, memory).unwrap();
                let mut csr = CsrBuilder::new(e.op_sorter(), n, true, equal);
                for x in &entries {
                    csr.push(x.0, x.1, x.2, x.3.to_bits(), &mut b).unwrap();
                }
                let mut dir = e.spill_dir("proj");
                let got = csr.finish(&mut dir, &mut b).unwrap();
                let (row, col, w) = model(n, &entries, equal);
                assert_eq!(all(&got.row), row);
                assert_eq!(all(&got.col), col);
                let gw: Vec<u64> = all(got.w.as_ref().unwrap());
                let ww: Vec<u64> = w.iter().map(|x| x.to_bits()).collect();
                assert_eq!(gw, ww, "{equal:?} n {n}");
                assert_eq!(got.nodes(), n);
                for v in [0, n / 2, n - 1] {
                    assert_eq!(
                        got.range(v).unwrap(),
                        (row[v as usize], row[v as usize + 1])
                    );
                }
            }
        }
    }
    assert_eq!(tmp_len(d.path()), 0);
}

/// rmp #240: a CSR whose cache is on ([`DiskCsr::cache`]) reads each
/// block of its `row`, `col` and payload arrays once over two full passes
/// of element reads; uncached, every element read is a block read.
#[test]
fn cached_csr_reads_each_block_once() {
    let d = graph_dir();
    let e = engine(d.path());
    let n = 700u64;
    let mut b = Fixed::reserve(&e.core().pool, 8 << 20).unwrap();
    let build = |b: &mut Fixed| {
        let mut csr = CsrBuilder::new(e.op_sorter(), n, true, Equal::Keep);
        for seq in 0..4000u64 {
            let u = seq.wrapping_mul(0x9E37_79B9) % n;
            csr.push(u, (u * 7 + seq) % n, seq, seq, b).unwrap();
        }
        let mut dir = e.spill_dir("proj");
        csr.finish(&mut dir, b).unwrap()
    };
    let pass = |c: &DiskCsr| {
        let mut sum = 0u64;
        for v in 0..n {
            let (lo, hi) = c.range(v).unwrap();
            for i in lo..hi {
                sum = sum
                    .wrapping_add(c.col.get(i).unwrap())
                    .wrapping_add(c.w.as_ref().unwrap().get(i).unwrap());
            }
        }
        sum
    };
    let reads = |c: &DiskCsr| c.row.reads() + c.col.reads() + c.w.as_ref().unwrap().reads();
    let blocks = |c: &DiskCsr| c.row.len().div_ceil(511) + 2 * c.col.len().div_ceil(511);
    let mut cached = build(&mut b);
    cached.cache(&e.core_arc(), &CacheBudget::new(1 << 20));
    let first = pass(&cached);
    assert_eq!(pass(&cached), first);
    assert_eq!(
        reads(&cached),
        blocks(&cached),
        "one read per block over two passes"
    );
    let plain = build(&mut b);
    assert_eq!(pass(&plain), first);
    // Row 510 and 511 lie in two blocks: one range reads both.
    assert_eq!(
        reads(&plain),
        n + 1 + 2 * plain.col.len(),
        "uncached: one read per access"
    );
    drop((cached, plain));
    assert_eq!(tmp_len(d.path()), 0);
}

/// rmp #240: with its budget spent, an array read in order by refills of
/// 32 elements reads each block once, through its overflow slots, which
/// the cap alone pays for and which are released with the array; before,
/// such an array read each block 16 times.
#[test]
fn blocks_past_the_budget_read_in_order_once_per_block() {
    let d = graph_dir();
    let e = engine(d.path());
    let mut dir = e.spill_dir("proj");
    let n = 5110u64;
    let mut w = ArrayWriter::<u64>::new(&mut dir, "col").unwrap();
    for i in 0..n {
        w.push(i).unwrap();
    }
    let mut a = w.finish().unwrap();
    let blocks = a.blocks();
    assert_eq!(blocks, 10);
    let base = e.accountant().used();
    a.cache(e.core_arc(), CacheBudget::new(0));
    let mut buf = [0u64; 32];
    let mut i = 0;
    while i < n {
        let k = (n - i).min(32) as usize;
        a.read(i, &mut buf[..k]).unwrap();
        assert!(buf[..k].iter().zip(i..).all(|(x, j)| *x == j));
        i += k as u64;
    }
    assert_eq!(a.reads(), blocks, "one read per block");
    assert_eq!(e.accountant().used(), base + blocks * BLOCK as u64);
    drop(a);
    assert_eq!(
        e.accountant().used(),
        base,
        "the overflow slots are released"
    );
}

/// rmp #218: with its cache on, an array read element by element in order
/// reads each block once, and reads it no more, in any order, on one
/// thread or on eight at once, while its slot holds it; every element
/// equals the written one; a block that fails its CRC-32C is not kept, so
/// it fails again; the slots' buffers are reserved from the cap and
/// released with the array, their budget given back; past the budget,
/// blocks go through the overflow slots.
#[test]
fn cached_arrays_read_each_block_once() {
    let d = graph_dir();
    let e = engine(d.path());
    let mut dir = e.spill_dir("proj");
    let n = 5000u64;
    let xs: Vec<u64> = (0..n)
        .map(|i| i.wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .collect();
    let write = |dir: &mut SpillDir| {
        let mut w = ArrayWriter::<u64>::new(dir, "ids").unwrap();
        for x in &xs {
            w.push(*x).unwrap();
        }
        w.finish().unwrap()
    };
    let base = e.accountant().used();
    let blocks = n.div_ceil(511);
    let budget = CacheBudget::new(blocks * BLOCK as u64);
    let mut a = write(&mut dir);
    a.cache(e.core_arc(), budget.clone());
    for i in 0..n {
        assert_eq!(a.get(i).unwrap(), xs[i as usize]);
    }
    assert_eq!(a.reads(), blocks, "one read per block");
    let mut r = [0u64; 2];
    a.read(n - 2, &mut r).unwrap();
    assert_eq!(r, [xs[n as usize - 2], xs[n as usize - 1]]);
    assert_eq!(a.get(0).unwrap(), xs[0]);
    std::thread::scope(|s| {
        for t in 0..8u64 {
            let (a, xs) = (&a, &xs);
            s.spawn(move || {
                for k in 0..n {
                    let i = (k * 7919 + t) % n;
                    assert_eq!(a.get(i).unwrap(), xs[i as usize]);
                }
            });
        }
    });
    assert_eq!(a.reads(), blocks, "random reads on eight threads hit");
    assert_eq!(e.accountant().used(), base + blocks * BLOCK as u64);
    assert!(!budget.take(1), "the budget is spent");
    drop(a);
    assert_eq!(e.accountant().used(), base, "the slots are released");
    assert!(
        budget.take(blocks * BLOCK as u64),
        "and their budget given back"
    );
    budget.give(blocks * BLOCK as u64);
    // A budget of two blocks.
    let small = CacheBudget::new(2 * BLOCK as u64);
    let mut a = write(&mut dir);
    a.cache(e.core_arc(), small);
    for _ in 0..2 {
        for i in 0..n {
            assert_eq!(a.get(i).unwrap(), xs[i as usize]);
        }
    }
    // Blocks 0 and 1 fill the two slots the budget pays for; the other 8
    // go through the array's 16 overflow slots (rmp #240), read once each.
    assert_eq!(a.reads(), blocks, "two blocks kept, eight in the overflow");
    // A damaged block fails, and fails again: block 5 is not kept in an
    // overflow slot either.
    drop(a);
    let mut a = write(&mut dir);
    a.cache(e.core_arc(), CacheBudget::new(0));
    let path = a.path().unwrap().to_path_buf();
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[5 * BLOCK + BLOCK_HEAD + 3] ^= 0xFF;
    std::fs::write(&path, &bytes).unwrap();
    assert!(a.get(5 * 511).is_err());
    assert!(a.get(5 * 511).is_err(), "a failed block is not kept");
    // In a cached slot, a damaged block fails and leaves the slot empty.
    let budget = CacheBudget::new(blocks * BLOCK as u64);
    let mut c = write(&mut dir);
    c.cache(e.core_arc(), budget);
    let path = c.path().unwrap().to_path_buf();
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[3 * BLOCK + BLOCK_HEAD + 3] ^= 0xFF;
    std::fs::write(&path, &bytes).unwrap();
    assert!(c.get(3 * 511).is_err());
    assert!(c.get(3 * 511).is_err(), "a failed block is not kept");
    assert_eq!(c.get(0).unwrap(), xs[0]);
}

/// A free share that grants `left` blocks' worth of bytes and then
/// refuses, reserving from the engine's accountant.
#[derive(Debug)]
struct Grants {
    accountant: Arc<crate::storage::memory::MemoryAccountant>,
    left: std::sync::Mutex<u64>,
    given: std::sync::atomic::AtomicU64,
}

impl FreeMem for Grants {
    fn take(&self, bytes: u64) -> Option<Reservation> {
        let mut l = self.left.lock().unwrap();
        if *l < bytes {
            return None;
        }
        *l -= bytes;
        self.accountant.try_reserve(bytes)
    }

    fn give(&self, bytes: u64) {
        self.given
            .fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
    }
}

/// rmp #240 round 2 (A8): a resident array holds its elements in memory
/// and writes no file; one whose memory runs out part-way writes what it
/// held to its file and goes on there; both equal an array written to its
/// file, by `get`, `read` and a cursor; the memory taken is reserved
/// while the array lives and given back when it is dropped.
#[test]
fn resident_arrays_equal_arrays_on_disk() {
    let d = graph_dir();
    let e = engine(d.path());
    let mut dir = e.spill_dir("proj");
    let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(240);
    let base = e.accountant().used();
    for (n, blocks) in [(5000u64, 100u64), (5000, 3), (1, 1), (0, 0)] {
        let xs: Vec<u64> = (0..n).map(|_| r.next_u64()).collect();
        let g = std::sync::Arc::new(Grants {
            accountant: e.core().accountant.clone(),
            left: std::sync::Mutex::new(blocks * RESIDENT_BLOCK),
            given: std::sync::atomic::AtomicU64::new(0),
        });
        let from: std::sync::Arc<dyn FreeMem> = g.clone();
        let mut m = ArrayWriter::<u64>::resident(&mut dir, "ids", Some(&from)).unwrap();
        let mut f = ArrayWriter::<u64>::new(&mut dir, "ids").unwrap();
        for x in &xs {
            m.push(*x).unwrap();
            f.push(*x).unwrap();
        }
        let (m, f) = (m.finish().unwrap(), f.finish().unwrap());
        let per = BlockArray::<u64>::PER_BLOCK;
        let fits = n.div_ceil(per) <= blocks;
        assert_eq!(m.is_resident(), fits && n > 0, "n {n}, blocks {blocks}");
        assert_eq!(m.path().is_some(), !fits, "n {n}, blocks {blocks}");
        assert_eq!(all(&m), all(&f));
        assert_eq!(all(&m), xs);
        for i in (0..n).step_by(97) {
            assert_eq!(m.get(i).unwrap(), xs[i as usize]);
        }
        let mut c = m.cursor(0);
        for x in &xs {
            assert_eq!(c.next_elem().unwrap(), Some(*x));
        }
        if fits && n > 0 {
            assert_eq!(m.reads(), 0, "no block read from a file");
            assert!(e.accountant().used() > base);
        }
        drop((m, f));
        assert_eq!(e.accountant().used(), base, "n {n}: released");
        let taken = blocks * RESIDENT_BLOCK - *g.left.lock().unwrap();
        assert_eq!(
            g.given.load(std::sync::atomic::Ordering::Relaxed),
            taken,
            "every byte taken given back"
        );
    }
}
