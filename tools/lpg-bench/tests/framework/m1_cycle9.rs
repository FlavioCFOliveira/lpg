//! Batch M (rmp #328): framework calls made from measured code count as
//! the framework's allocations, the heap attribution reads the storage
//! wrappers' forwarding methods as lpg's calls, and allocations outside
//! Rust's global allocator are totalled apart.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use lpg::storage::{FsStorage, Storage};
use lpg_bench::Benchmark;
use lpg_bench::probes::alloc::{self, AllocDelta};

use crate::support::{self, Log, Scratch, add};

/// One window around `f` in the calling thread's counting mode.
fn window<T>(f: impl FnOnce() -> T) -> (T, AllocDelta) {
    let s = alloc::start();
    let v = f();
    let d = alloc::end(s).expect("counting is on");
    (v, d)
}

/// rmp #328: the framework's code that a task's logic calls (the storage
/// the run creates databases with, the digest sink's wrapper, the run's
/// bookkeeping in `ext`) and that lpg calls from its measured code (the
/// counting wrapper's box of each file it opens or creates) allocates in
/// the framework's counting scope: `fwkAlloc`, not the task's `alloc`.
/// lpg's own allocations below the wrappers stay the task's: a create
/// through the wrappers counts what lpg's `FsStorage` counts alone. Before,
/// `CreateDatabase` counted 63 framework allocations over 12 runs
/// (`CountingStorage::wrap` 48, `RunExt::location` 12, `RunExt::push_cap`
/// 3) and `ResetSystemErase` 11 (`RunExt::location`) as lpg's.
#[test]
fn framework_calls_from_measured_code_count_as_the_framework_s() {
    let work = Scratch::ram("m1-wrappers");
    let dir = work.path().to_path_buf();
    let seen: Arc<Mutex<BTreeMap<&'static str, AllocDelta>>> = Arc::default();
    let log = Arc::new(Log::default());
    let mut reg = support::registry(&log);
    let out = Arc::clone(&seen);
    add(&mut reg, &log, "Wrappers", move |ctx, _| {
        assert!(alloc::measuring(), "the logic runs in the measured mode");
        let run = ctx.run;
        let plain = FsStorage;
        // Warm every path once, so that the windows hold no first-use
        // initialisation.
        for (i, s) in [
            run.storage(),
            lpg_bench::digest::SinkStorage::wrap(run.storage()),
        ]
        .iter()
        .enumerate()
        {
            drop(s.create(&dir.join(format!("w{i}"))).unwrap());
            drop(s.open(&dir.join(format!("w{i}"))).unwrap());
        }
        drop(plain.create(&dir.join("w9")).unwrap());
        drop(plain.open(&dir.join("w9")).unwrap());
        run.ext().set_location(Some(dir.clone()));
        drop(run.ext().location());
        run.ext()
            .count_read("Warm", lpg_bench::ext::ReadCheck::Checked);

        let mut m = out.lock().unwrap();
        let (counting, d) = window(|| run.storage());
        m.insert("storage", d);
        let (sink, d) = window(|| lpg_bench::digest::SinkStorage::wrap(Arc::clone(&counting)));
        m.insert("sink_wrap", d);
        let p = |n: &str| dir.join(n);
        let (f, d) = window(|| plain.create(&p("a1")).unwrap());
        drop(f);
        m.insert("plain_create", d);
        let (f, d) = window(|| counting.create(&p("a2")).unwrap());
        drop(f);
        m.insert("counting_create", d);
        let (f, d) = window(|| sink.create(&p("a3")).unwrap());
        drop(f);
        m.insert("sink_create", d);
        let (f, d) = window(|| plain.open(&p("a1")).unwrap());
        drop(f);
        m.insert("plain_open", d);
        let (f, d) = window(|| counting.open(&p("a2")).unwrap());
        drop(f);
        m.insert("counting_open", d);
        let (l, d) = window(|| run.ext().location());
        assert_eq!(l.as_deref(), Some(dir.as_path()));
        m.insert("location", d);
        let ((), d) = window(|| {
            run.ext()
                .count_read("ReadTask", lpg_bench::ext::ReadCheck::Checked);
        });
        m.insert("count_read", d);
        Ok(1)
    });
    let mut b = Benchmark::from_text(
        "print.props=false\nlog.step=0\nWrappers\n",
        &[],
        &reg,
        support::opts(328),
    )
    .unwrap();
    b.execute().unwrap();
    let m = seen.lock().unwrap();
    let get = |k: &str| *m.get(k).unwrap_or_else(|| panic!("no window {k}: {m:?}"));
    // The run's storage: the counting wrapper and lpg's `FsStorage`, two
    // `Arc`s; the sink's wrapper, one.
    for (k, fw) in [("storage", 2), ("sink_wrap", 1)] {
        let d = get(k);
        assert_eq!((d.count, d.framework_count), (0, fw), "{k}: {d:?}");
    }
    // lpg's create and open count the same through the wrappers; the
    // counting wrapper's box of the file is the framework's.
    let plain = get("plain_create");
    assert!(plain.count >= 1, "{plain:?}");
    for k in ["counting_create", "sink_create"] {
        let d = get(k);
        assert_eq!(d.count, plain.count, "{k}: {d:?} against {plain:?}");
        assert_eq!(d.framework_count, plain.framework_count + 1, "{k}: {d:?}");
    }
    let (po, co) = (get("plain_open"), get("counting_open"));
    assert_eq!(co.count, po.count, "{co:?} against {po:?}");
    assert_eq!(co.framework_count, po.framework_count + 1, "{co:?}");
    // The run's bookkeeping: the location's clone and a read count's key.
    let d = get("location");
    assert_eq!((d.count, d.framework_count), (0, 1), "{d:?}");
    let d = get("count_read");
    assert_eq!(d.count, 0, "{d:?}");
    assert!(d.framework_count >= 1, "{d:?}");
}

/// The text of a heaptrack recording: `strings` from index 1, then `body`.
fn recording(strings: &[&str], body: &str) -> String {
    let mut t = String::from("v 10100 2\n");
    for s in strings {
        t.push_str(&format!("s {:x} {s}\n", s.len()));
    }
    t + body
}

/// rmp #328: the heap attribution of the same calls. A storage wrapper's
/// forwarding method decides nothing, so lpg's `FsStorage` below it is
/// the task's under `do_logic` and on lpg's own threads, where before its
/// frame made it the framework's (`CreateDatabase`: 348 allocations over
/// 12 runs); the wrapper's own box and the run's storage are the
/// framework's, also inlined into a measured frame: an `i` record names
/// the innermost function first (heaptrack `resolveAddress`). An
/// allocation whose stack does not pass through Rust's global allocator
/// (`opendir`'s) is in neither total and in no site, but totalled apart.
#[test]
fn heap_sites_read_the_wrappers_as_lpg_s_calls_and_total_libc_apart() {
    use lpg_bench::attrib::hot::{attribute_heap, framework_stack, global_allocator_frame};
    const LOGIC: &str =
        "<lpg_bench::tasks::db::CreateDatabase as lpg_bench::task::PerfTask>::do_logic";
    const FS_CREATE: &str = "<lpg::storage::fs::FsStorage as lpg::storage::Storage>::create";
    const CS_CREATE: &str =
        "<lpg_bench::probes::storage::CountingStorage as lpg::storage::Storage>::create";
    const WRAP: &str = "<lpg_bench::probes::storage::CountingStorage>::wrap";
    const FS_LIST: &str = "<lpg::storage::fs::FsStorage as lpg::storage::Storage>::list";
    const SINK_LIST: &str = "<lpg_bench::digest::SinkStorage as lpg::storage::Storage>::list";
    const ENGINE: &str = "<lpg::storage::engine::Engine>::create_with";
    const STORAGE: &str = "<lpg_bench::run::PerfRunData>::storage";
    const ALLOC: &str = "__rustc::__rust_alloc";
    for (frames, framework) in [
        (vec![FS_CREATE, CS_CREATE, LOGIC], false),
        (vec![WRAP, CS_CREATE, LOGIC], true),
        (
            vec![FS_LIST, SINK_LIST, ENGINE, "std::thread::spawn"],
            false,
        ),
        (vec![STORAGE, LOGIC], true),
        (
            vec![
                "<lpg_bench::digest::SinkStorage>::wrap",
                "lpg_bench::tasks::db::open_at",
                LOGIC,
            ],
            true,
        ),
        // Without a lpg frame below, a forwarding frame changes nothing.
        (
            vec!["lpg_bench::digest::JsonlDigest::new", SINK_LIST, ENGINE],
            true,
        ),
    ] {
        assert_eq!(framework_stack(frames.clone()), framework, "{frames:?}");
    }
    for (f, want) in [
        (ALLOC, true),
        ("__rust_realloc", true),
        (
            "<mod_alloc::ModAlloc as core::alloc::global::GlobalAlloc>::alloc",
            true,
        ),
        (
            "<std::alloc::System as core::alloc::global::GlobalAlloc>::alloc",
            false,
        ),
        ("__alloc_dir", false),
    ] {
        assert_eq!(global_allocator_frame(f), want, "{f}");
    }
    // Strings 1-12; ips 1-7; run 0's window holds five allocations:
    // 0x10 lpg's create through the wrapper under `do_logic` (the task's),
    // 0x20 the wrapper's box, `wrap` inlined into the forwarding method
    // (the framework's), 0x40 lpg's list through the sink wrapper on
    // lpg's thread (the task's), 0x80 the run's storage inlined into
    // `do_logic` (the framework's), 0x100 `opendir`'s (outside).
    let base = 123_456_789u64;
    let text = recording(
        &[
            "lpg-bench",
            ALLOC,
            FS_CREATE,
            CS_CREATE,
            LOGIC,
            WRAP,
            FS_LIST,
            SINK_LIST,
            ENGINE,
            STORAGE,
            "__alloc_dir",
            "f.rs",
        ],
        &format!(
            "i 1000 1 2\ni 2000 1 3\ni 3000 1 4\ni 4000 1 5\ni 5000 1 6 c 1 4 c 2\n\
             i 6000 1 7\ni 7000 1 8\ni 8000 1 9\ni 9000 1 a c 3 5 c 4\ni a000 1 b\n\
             t 4 0\nt 3 1\nt 2 2\nt 1 3\n\
             t 5 1\nt 1 5\n\
             t 8 0\nt 7 7\nt 6 8\nt 1 9\n\
             t 9 0\nt 1 b\n\
             t 6 1\nt a d\n\
             a {:x} 1\na 10 4\na 20 6\na 40 a\na 80 c\na 100 e\na {:x} 1\n\
             + 0\n+ 1\n+ 2\n+ 3\n+ 4\n+ 5\n+ 6\n",
            base,
            base + 1
        ),
    );
    let names: BTreeMap<u64, String> = [(0, "CreateDatabase".to_owned())].into();
    let out = attribute_heap(&text, &names, base as usize).unwrap();
    let t = &out["CreateDatabase"];
    assert_eq!((t.allocations, t.bytes), (2, 0x50), "{t:?}");
    assert_eq!(t.framework, (2, 0xa0), "{t:?}");
    assert_eq!(t.outside, (1, 0x100), "{t:?}");
    let sites: Vec<&str> = t.sites.keys().map(String::as_str).collect();
    assert_eq!(sites, [FS_CREATE, FS_LIST], "{t:?}");
}
