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
