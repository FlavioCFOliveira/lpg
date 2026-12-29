//! Tests of the operator workspace and of the spill primitives used
//! through it (rmp #86; TS-20 Memory).

use std::path::Path;

use super::{CHUNK, Counters, Cx, MAX_QUOTA, MIN_WORKSPACE, State, Workspace};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::obs::recording::RecordingSink;
use crate::query::binder::SessionCtx;
use crate::storage::engine::Engine;
use crate::storage::fault::{Fault, FaultStorage, Kind};
use crate::storage::sort::MIN_MEMORY;
use crate::storage::spill::{Budget, OP_KIND, RowSpool, SpillMap, TMP};
use crate::storage::{FsStorage, Storage};
use crate::sync::Arc;
use crate::test_support::{OWNER, graph_dir, no_flush};
use crate::tx::{Isolation, Transaction};

/// A database with the memory cap `cap` on `storage`.
fn engine(dir: &Path, storage: Arc<dyn Storage>, cap: u64) -> Engine {
    Engine::create(dir, storage, cap, OWNER, Arc::new(RecordingSink::default())).unwrap()
}

/// A statement's state with no plan, and the status check `check`.
pub(super) fn state(check: Option<super::Check>) -> State {
    State {
        width: 0,
        params: Vec::new(),
        graphs: Vec::new(),
        graph_ids: Vec::new(),
        late: Vec::new(),
        dropped: false,
        graph_types: Vec::new(),
        args: Vec::new(),
        ledger: Default::default(),
        spare_args: Vec::new(),
        tables: Vec::new(),
        constants: Vec::new(),
        pins: Default::default(),
        once: Vec::new(),
        sub_values: Vec::new(),
        subs: Vec::new(),
        levels: 0,
        now: crate::types::temporal::now(),
        session: SessionCtx::new(OWNER),
        check,
        iterations: 0,
        scan_rows: 0,
        type_checks: 0,
        counters: Counters::default(),
        external: Default::default(),
        warnings: Vec::new(),
        peak_memory: 0,
        profile: None,
        algo_phases: Default::default(),
        elements: None,
        adjacency: Default::default(),
        label_sets: Default::default(),
    }
}

fn set_quota(e: &Engine, q: Option<u64>) {
    *e.core().spill_quota_override.lock().unwrap() = q;
}

/// The names in the database's `tmp/`.
fn tmp_names(e: &Engine) -> Vec<String> {
    let core = e.core();
    core.storage
        .list(&core.location.join(TMP))
        .unwrap()
        .into_iter()
        .map(|n| n.into_string().unwrap())
        .collect()
}

/// rmp #86: Q_op = min(64 MiB, cap / 16), and the tests' override
/// replaces it.
#[test]
fn the_quota_is_the_smaller_of_64_mib_and_a_sixteenth_of_the_cap() {
    for (cap, want) in [(32u64 << 20, 2u64 << 20), (2 << 30, MAX_QUOTA)] {
        let dir = graph_dir();
        let e = engine(dir.path(), no_flush(), cap);
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let mut st = state(None);
        let cx = Cx {
            tx: &mut tx,
            st: &mut st,
        };
        assert_eq!(Workspace::quota(&cx), want);
        set_quota(&e, Some(5));
        assert_eq!(Workspace::quota(&cx), 5);
    }
}

/// rmp #86: a workspace grows in chunks of 128 KiB, charged to the
/// accountant and to the transaction's operator bytes; `try_grow` returns
/// `false`, holding what it held, past the quota, at the cap (51N72
/// refused) and at the transaction's memory limit (51N73 refused);
/// `must_grow` grants past the quota, reserves at least the 128 KiB
/// minimum workspace, and fails with 51N72 at the cap and 51N73 at the
/// transaction's limit. Everything is given back when it is dropped.
#[test]
fn try_grow_refuses_past_the_quota_the_cap_and_the_transaction_limit() {
    let dir = graph_dir();
    let cap = 32 << 20;
    let e = engine(dir.path(), no_flush(), cap);
    let base = e.accountant().used();
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut st = state(None);
    let mut cx = Cx {
        tx: &mut tx,
        st: &mut st,
    };
    // The quota.
    set_quota(&e, Some(300 << 10));
    let mut ws = Workspace::default();
    assert!(ws.try_grow(&mut cx, 1).unwrap());
    assert_eq!(ws.reserved(), CHUNK, "one chunk");
    assert_eq!(cx.tx.memory_held(), CHUNK, "charged to the transaction");
    assert!(ws.try_grow(&mut cx, 200 << 10).unwrap());
    assert!(ws.reserved() <= 300 << 10);
    assert!(!ws.try_grow(&mut cx, 100 << 10).unwrap(), "past the quota");
    assert_eq!(ws.used(), 1 + (200 << 10));
    assert!(ws.peak() <= 300 << 10);
    ws.must_grow(&mut cx, 100 << 10).unwrap();
    assert!(ws.reserved() > (300 << 10), "past the quota");
    drop(ws);
    assert_eq!(e.accountant().used(), base);
    assert_eq!(cx.tx.memory_held(), 0);
    // The minimum workspace.
    set_quota(&e, Some(0));
    let mut ws = Workspace::default();
    assert!(!ws.try_grow(&mut cx, 1).unwrap());
    ws.must_grow(&mut cx, MIN_MEMORY).unwrap();
    assert_eq!(ws.reserved(), MIN_WORKSPACE);
    assert!(
        ws.try_grow(&mut cx, MIN_MEMORY).unwrap(),
        "within the minimum"
    );
    assert!(!ws.try_grow(&mut cx, 1).unwrap());
    drop(ws);
    // The cap.
    set_quota(&e, None);
    let hog = e
        .pool()
        .reserve(e.accountant().cap() - e.accountant().used())
        .ok();
    let mut ws = Workspace::default();
    // The pool frees cache frames before it refuses; take what they gave.
    let more = e
        .pool()
        .reserve(e.accountant().cap() - e.accountant().used())
        .ok();
    assert!(!ws.try_grow(&mut cx, 1).unwrap(), "at the cap");
    let err = ws.must_grow(&mut cx, 1).unwrap_err();
    assert_eq!(err.status(), codes::C51N72, "{err}");
    drop((hog, more, ws));
    // The transaction's memory limit.
    cx.tx.memory_limit = Some(CHUNK + 1000);
    let mut ws = Workspace::default();
    assert!(ws.try_grow(&mut cx, 1).unwrap());
    assert!(!ws.try_grow(&mut cx, CHUNK).unwrap(), "at the limit");
    let err = ws.must_grow(&mut cx, CHUNK + 5_000).unwrap_err();
    assert_eq!(err.status(), codes::C51N73, "{err}");
    drop(ws);
    assert_eq!(cx.tx.memory_held(), 0);
    drop(tx);
    assert_eq!(e.accountant().used(), base);
}

/// Takes everything the pool can still give, cache frames included: the
/// pool evicts them before it refuses, so the second call takes what the
/// first freed.
fn hog(e: &Engine) -> Vec<crate::storage::memory::Reservation> {
    (0..2)
        .filter_map(|_| {
            e.pool()
                .reserve(e.accountant().cap() - e.accountant().used())
                .ok()
        })
        .collect()
}

/// Reads `n` absent keys two apart in `tree`: under Serializable, `n`
/// separate read intervals, charged to the pool (TS-15).
fn read_points(tx: &mut Transaction, tree: crate::storage::btree::Tree, n: u64) {
    for i in 0..n {
        assert_eq!(tx.get(tree, &(2 * i).to_be_bytes()).unwrap(), None);
    }
}

/// rmp #156: when the serializable read set has taken the pool down to
/// less than [`MIN_WORKSPACE`], `must_grow` and `Held::grow` merge the read
/// intervals on the pool's refusal and succeed; when the memory is held by
/// something the read set cannot free (every tree at one interval, the
/// rest reserved elsewhere), `must_grow` still fails with 51N72.
#[test]
fn a_refused_minimum_workspace_merges_the_read_set_before_failing() {
    let dir = graph_dir();
    let e = engine(dir.path(), no_flush(), 32 << 20);
    let tree = e.create_trees(1).unwrap()[0];
    for phase in ["must_grow", "Held::grow"] {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let before = e.accountant().used();
        read_points(&mut tx, tree, 8_000);
        let reads = e.accountant().used() - before;
        assert!(
            reads > 2 * MIN_WORKSPACE,
            "{phase}: the read set holds {reads} B"
        );
        let held = hog(&e);
        let left = e.accountant().cap() - e.accountant().used();
        assert!(left < MIN_WORKSPACE, "{phase}: {left} B left");
        let mut st = state(None);
        let mut cx = Cx {
            tx: &mut tx,
            st: &mut st,
        };
        let u0 = e.accountant().used();
        if phase == "must_grow" {
            let mut ws = Workspace::default();
            ws.must_grow(&mut cx, MIN_MEMORY).unwrap();
            assert_eq!(ws.reserved(), MIN_WORKSPACE);
        } else {
            let mut h = super::Held::default();
            h.grow(&mut cx, MIN_WORKSPACE).unwrap();
        }
        // 128 KiB were granted, so the merges gave memory back.
        assert!(
            e.accountant().used() < u0 + MIN_WORKSPACE,
            "{phase}: the read set gave memory back"
        );
        drop(held);
        // The merged read set holds one interval: nothing more to free.
        let held = hog(&e);
        let mut ws = Workspace::default();
        let err = ws.must_grow(&mut cx, MIN_MEMORY).unwrap_err();
        assert_eq!(err.status(), codes::C51N72, "{phase}: {err}");
        drop((ws, held));
        tx.abort();
    }
}

/// Feeds an operator sorter, a row spool and a spill map through one
/// workspace each until all three have spilled.
struct Three {
    sorter: crate::storage::sort::Sorter,
    spool: RowSpool,
    map: SpillMap,
    ws: [Workspace; 3],
}

impl Three {
    fn new(e: &Engine) -> Three {
        Three {
            sorter: e.op_sorter(),
            spool: RowSpool::new(e.spill_dir(OP_KIND)),
            map: SpillMap::new(e.spill_dir(OP_KIND)),
            ws: Default::default(),
        }
    }

    /// Pushes `n` records into each.
    fn feed(&mut self, cx: &mut Cx<'_>, n: u32) -> Result<(), Error> {
        let [a, b, c] = &mut self.ws;
        for i in 0..n {
            let k = i.wrapping_mul(2_654_435_761).to_be_bytes();
            self.sorter.push_in(&k, &[1; 24], &mut a.budget(cx))?;
            self.spool.push(&[2; 32], &mut b.budget(cx))?;
            self.map.insert(&k, &[3; 16], &mut c.budget(cx))?;
        }
        Ok(())
    }
}

/// rmp #86: after success, error, cancellation (25N14) and abort, the
/// database's `tmp/` holds no file of the primitives used by a statement
/// through its workspaces, and the workspaces' memory is given back. The
/// quota override forces every primitive to spill.
#[test]
fn tmp_is_empty_after_success_error_cancellation_and_abort() {
    let dir = graph_dir();
    let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
    fault.skip_device_sync();
    let e = engine(dir.path(), fault.clone(), 32 << 20);
    let base = e.accountant().used();
    set_quota(&e, Some(0));
    let n = 20_000;
    // Success: everything read back.
    {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let mut st = state(None);
        let mut cx = Cx {
            tx: &mut tx,
            st: &mut st,
        };
        let mut t = Three::new(&e);
        t.feed(&mut cx, n).unwrap();
        assert!(t.sorter.runs() > 1 && t.spool.spilled() && t.map.runs() > 0);
        assert!(!tmp_names(&e).is_empty(), "precondition: files in tmp/");
        let sorter = std::mem::replace(&mut t.sorter, e.op_sorter());
        let mut sorted = sorter.finish_in(&mut t.ws[0].budget(&mut cx)).unwrap();
        let mut count = 0;
        while sorted.next_record().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, n);
        let mut b = t.ws[1].budget(&mut cx);
        let mut rows = 0;
        while t.spool.next(&mut b).unwrap().is_some() {
            rows += 1;
        }
        assert_eq!(rows, n);
        let mut v = Vec::new();
        assert!(
            t.map
                .get(&7u32.wrapping_mul(2_654_435_761).to_be_bytes(), &mut v)
                .unwrap()
        );
        drop((sorted, t));
        tx.commit().unwrap();
        assert!(tmp_names(&e).is_empty(), "files left after success");
        assert_eq!(e.accountant().used(), base);
    }
    // Error: ENOSPC on a spill write fails with storage-full.
    {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let mut st = state(None);
        let mut cx = Cx {
            tx: &mut tx,
            st: &mut st,
        };
        let mut t = Three::new(&e);
        t.feed(&mut cx, 1_000).unwrap();
        fault.fail_nth(
            Kind::WriteAt,
            fault.count(Kind::WriteAt) + 3,
            Fault::NoSpace,
        );
        let err = t.feed(&mut cx, n).unwrap_err();
        assert_eq!(err.status(), codes::C50N00, "{err}");
        assert!(
            err.to_string().to_lowercase().contains("space") || err.to_string().contains("full"),
            "{err}"
        );
        drop(t);
        drop(tx);
        assert!(tmp_names(&e).is_empty(), "files left after an error");
        assert_eq!(e.accountant().used(), base);
    }
    // Cancellation: the status check fails a merge pass with 25N14.
    {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let check: super::Check =
            Arc::new(|_| Err(Error::new(codes::C25N14, "cancelled by the test")));
        let mut st = state(Some(check));
        let mut cx = Cx {
            tx: &mut tx,
            st: &mut st,
        };
        // The map's freeze and the sorter's merge passes tick once per
        // record: the check fails at the 1 024th iteration.
        let mut t = Three::new(&e);
        let err = match t.feed(&mut cx, 60_000) {
            Err(err) => err,
            Ok(()) => {
                let sorter = std::mem::replace(&mut t.sorter, e.op_sorter());
                sorter
                    .finish_in(&mut t.ws[0].budget(&mut cx))
                    .err()
                    .expect("cancelled")
            }
        };
        assert_eq!(err.status(), codes::C25N14, "{err}");
        assert!(!tmp_names(&e).is_empty(), "precondition: files in tmp/");
        drop(t);
        drop(tx);
        assert!(tmp_names(&e).is_empty(), "files left after a cancellation");
        assert_eq!(e.accountant().used(), base);
    }
    // Abort: the transaction is aborted while the primitives hold files;
    // they go with the statement's operators.
    {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let mut st = state(None);
        let t = {
            let mut cx = Cx {
                tx: &mut tx,
                st: &mut st,
            };
            let mut t = Three::new(&e);
            t.feed(&mut cx, n).unwrap();
            t
        };
        assert!(!tmp_names(&e).is_empty());
        let _ = tx.abort_with(crate::storage::error::Error::Aborted);
        drop(t);
        tx.abort();
        assert!(tmp_names(&e).is_empty(), "files left after an abort");
        assert_eq!(e.accountant().used(), base);
    }
}

/// rmp #86: a flipped byte in an operator sorter's run fails the
/// statement's read with an I/O error (GQLSTATUS 50N00) and leaves the
/// database usable: a later statement's transaction writes and commits.
#[test]
fn a_flipped_byte_fails_the_statement_and_the_database_stays_usable() {
    let dir = graph_dir();
    let e = engine(dir.path(), no_flush(), 32 << 20);
    set_quota(&e, Some(0));
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut st = state(None);
    let mut cx = Cx {
        tx: &mut tx,
        st: &mut st,
    };
    let mut ws = Workspace::default();
    let mut sorter = e.op_sorter();
    for i in 0..20_000u32 {
        let k = i.wrapping_mul(2_654_435_761).to_be_bytes();
        sorter
            .push_in(&k, &[1; 8], &mut ws.budget(&mut cx))
            .unwrap();
    }
    let mut sorted = sorter.finish_in(&mut ws.budget(&mut cx)).unwrap();
    let paths = sorted.file_paths();
    assert!(!paths.is_empty());
    // A byte of each run's last block: past what the merge has read.
    for p in &paths {
        let f = FsStorage.open(p).unwrap();
        let at = f.len().unwrap() - 10;
        let mut b = [0u8];
        f.read_at(&mut b, at).unwrap();
        f.write_at(&[b[0] ^ 1], at).unwrap();
    }
    let err = loop {
        match sorted.next_record() {
            Ok(Some(_)) => {}
            Ok(None) => panic!("the damaged run was read without an error"),
            Err(x) => break Error::from(x),
        }
    };
    assert_eq!(err.status(), codes::C50N00, "{err}");
    drop((sorted, ws));
    drop(tx);
    assert!(tmp_names(&e).is_empty());
    e.check().expect("the database is usable");
    let mut tx: Transaction = e.begin(Isolation::Snapshot).unwrap();
    let g = crate::query::exec::tests::support::rows_in(
        &mut tx,
        "INSERT (:Usable {x: 1})",
        &crate::query::exec::Params::new(),
    );
    assert!(g.is_ok(), "{g:?}");
    tx.commit().expect("a commit after the damaged spill file");
}

/// The budget of a workspace calls the statement's status check, which
/// counts iterations as a loop of the statement does.
#[test]
fn a_workspace_budget_ticks_the_statement() {
    let dir = graph_dir();
    let e = engine(dir.path(), no_flush(), 32 << 20);
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut st = state(None);
    let mut cx = Cx {
        tx: &mut tx,
        st: &mut st,
    };
    let mut ws = Workspace::default();
    let mut b = ws.budget(&mut cx);
    for _ in 0..10 {
        b.tick().unwrap();
    }
    assert_eq!(cx.st.iterations, 10);
}
