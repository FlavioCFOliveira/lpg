//! rmp #245 (the `--profile cpu` post-processing streams `perf script`:
//! no `perf.script` file, memory bounded by the distinct functions, the
//! same `folded.txt` and `hotspots.json` as the file-based path) and rmp
//! #260 (`compare` reuses a cached competitor binary while every build
//! input is unchanged, and rebuilds when any one changes).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use lpg_bench::attrib::hot::{self, CpuStream, Window};
use lpg_bench::compare::{self, TreeInput};
use rand::{RngExt as _, SeedableRng as _};

use crate::support::{self, Scratch, bin};

fn win(run: u64, name: &str, start: u64, end: u64) -> Window {
    Window {
        run,
        name: name.to_owned(),
        start,
        end,
    }
}

/// A `perf script` text of random samples: random times (not sorted),
/// stacks of random depth over 12 functions with repeats (recursion), a
/// sample without frames, kernel and unknown frames.
fn random_script(seed: u64, n: usize) -> String {
    let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(seed);
    let mut s = String::new();
    for i in 0..n {
        let t: u64 = r.random_range(0..2_000_000u64);
        s.push_str(&format!(
            "lpg-bench 42/43 {}.{:06}: 250000 cpu-clock:ppp:\n",
            t / 1_000_000,
            t % 1_000_000
        ));
        if i % 97 == 0 {
            s.push('\n');
            continue;
        }
        let depth: usize = r.random_range(1..9);
        for d in 0..depth {
            let f: u32 = r.random_range(0..12);
            if f == 11 {
                s.push_str("\tffffffffb758e83a [unknown] ([unknown])\n");
            } else {
                s.push_str(&format!(
                    "\t    55d0c0{d:04x} lpg::f{f}<u32>+0x1a (/x/lpg-bench)\n"
                ));
            }
        }
        s.push('\n');
    }
    s
}

/// A run that encloses many others does not make every sample visit them
/// (rmp #488: a sequence of 149 s around 732 268 runs, 3.3 million
/// samples). 20 000 samples take well under a second; one visit of each
/// earlier run per sample, 8 * 10^9 in all, takes far more than the limit.
#[test]
fn samples_skip_the_runs_that_ended() {
    let runs = 800_000u64;
    let mut w: Vec<Window> = (0..runs)
        .map(|i| win(i, "Op", 1000 * i, 1000 * i + 999))
        .collect();
    w.push(win(runs, "Seq", 0, 1000 * runs));
    let mut s = CpuStream::new(&w);
    let samples = 20_000u64;
    let t = std::time::Instant::now();
    for i in 0..samples {
        let us = i * (runs / samples);
        s.line(&format!("b 1/2 0.{us:06}: 1 cycles:"));
        s.line("\t    55d0c00010 lpg::f+0x1 (/x/lpg-bench)");
        s.line("");
    }
    let a = s.finish();
    let took = t.elapsed();
    assert_eq!(a.tallies["Seq"].samples, samples);
    assert_eq!(a.tallies["Op"].samples, samples);
    assert!(took.as_secs() < 10, "{took:?}");
}

/// The streamed attribution equals the file-based one
/// ([`hot::parse_perf_script`] then [`hot::attribute_cpu`]) on random
/// scripts and windows: overlapping windows, overlapping runs of one name
/// (counted once per run), samples outside every window, unsorted times.
#[test]
fn streamed_attribution_equals_the_file_based_one() {
    for seed in 0..20u64 {
        let text = random_script(seed, 400);
        let mut r = rand::rngs::ChaCha8Rng::seed_from_u64(1000 + seed);
        let mut w = Vec::new();
        for run in 0..8u64 {
            let start: u64 = r.random_range(0..1_800_000_000u64);
            let len: u64 = r.random_range(1..400_000_000u64);
            let name = ["A", "B", "C"][r.random_range(0..3usize)];
            w.push(win(run, name, start, start + len));
        }
        // An exact boundary: a window that ends where a sample is.
        w.push(win(9, "Edge", 0, 1_000_000_000));
        let samples = hot::parse_perf_script(&text);
        let mut sorted = w.clone();
        sorted.sort_by_key(|x| x.start);
        let expected = hot::attribute_cpu(&samples, &sorted);
        let mut stream = CpuStream::new(&w);
        for line in text.split_inclusive('\n') {
            stream.line(line);
        }
        let got = stream.finish();
        assert_eq!(got.samples, samples.samples.len() as u64, "seed {seed}");
        assert_eq!(got.tallies, expected, "seed {seed}");
    }
}

/// The streamed attribution holds the distinct names and the tallies, not
/// the samples: 30 000 samples of 30 frames (about 70 MB of script) with a
/// heap peak under 1 MiB, every sample counted.
#[test]
fn streamed_attribution_memory_is_bounded_by_the_functions() {
    let (samples, depth) = (30_000u64, 30usize);
    let t0 = 1_000_000_000_000u64;
    let w = vec![win(1, "Walk", t0, t0 + samples * 1_000_000)];
    let mut bytes = 0u64;
    let window = mod_alloc::Profiler::start();
    let mut stream = CpuStream::new(&w);
    let mut line = String::with_capacity(256);
    for i in 0..samples {
        let t = t0 + i * 1_000_000;
        line.clear();
        line.push_str(&format!(
            "lpg-bench 4242/4243 {}.{:09}: 250000 cpu-clock:ppp:\n",
            t / 1_000_000_000,
            t % 1_000_000_000
        ));
        bytes += line.len() as u64;
        stream.line(&line);
        for d in 0..depth {
            line.clear();
            line.push_str(&format!(
                "\t    55d0c0{d:04x} lpg::algo::paths::frame_{d}<u32>::{{closure#0}}+0x1a (/dev/shm/lpg-target/lab/lpg-bench)\n"
            ));
            bytes += line.len() as u64;
            stream.line(&line);
        }
        stream.line("\n");
    }
    let a = stream.finish();
    let peak = window.stop().peak_bytes;
    assert_eq!(a.samples, samples);
    assert_eq!(a.tallies["Walk"].samples, samples);
    assert_eq!(
        a.tallies["Walk"].self_counts["lpg::algo::paths::frame_0<u32>::{closure#0}"],
        samples
    );
    assert!(bytes > 60_000_000, "{bytes} B of script");
    assert!(peak < 1 << 20, "heap peak {peak} B for {bytes} B of script");
}

fn files_named(dir: &Path, name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().is_some_and(|n| n == name) {
                out.push(p);
            }
        }
    }
    out
}

/// `--profile cpu` writes `folded.txt`, `flamegraph.svg` and
/// `hotspots.json` and no `perf.script`; `folded.txt` and `hotspots.json`
/// are byte-identical to those of the file-based path on the same
/// `perf.data`: `perf script` (the same command) into a file, then
/// `inferno-collapse-perf` of the file, then the hot spots of the file.
#[test]
fn profile_cpu_streams_and_matches_the_file_path() {
    let work = Scratch::ram("c1-cpu");
    let alg = support::synthetic(10_000, 30_000)
        + "CreateDatabase\nBulkImport\n{ \"WCC\" Algorithm(083) } : 2\nCloseDatabase\n";
    let r = bin("c1cpu", &alg, work.path(), &["--profile", "cpu"], &[]);
    assert!(r.ok, "{}", r.all());
    let data = files_named(r.results.path(), "perf.data");
    assert_eq!(data.len(), 1, "{}", r.all());
    let dir = data[0].parent().unwrap();
    for f in ["folded.txt", "flamegraph.svg", "hotspots.json"] {
        assert!(dir.join(f).is_file(), "no {f}\n{}", r.all());
    }
    assert!(
        files_named(r.results.path(), "perf.script").is_empty(),
        "a perf.script file was written\n{}",
        r.all()
    );
    let hot_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("hotspots.json")).unwrap()).unwrap();
    assert_eq!(hot_json["inline_frames"], lpg_bench::profile::INLINE_NOTE);
    assert!(hot_json["samples"].as_u64().unwrap() > 0, "{hot_json}");

    // The file-based path on the same recording.
    let old = Scratch::results("c1-cpu-file-path");
    let script = old.path().join("perf.script");
    let st = lpg_bench::profile::perf_script_command(&data[0])
        .stdout(std::fs::File::create(&script).unwrap())
        .status()
        .unwrap();
    assert!(st.success());
    let folded = Command::new("inferno-collapse-perf")
        .arg(&script)
        .output()
        .unwrap();
    assert!(folded.status.success());
    assert!(
        folded.stdout == std::fs::read(dir.join("folded.txt")).unwrap(),
        "folded.txt differs from the file-based path"
    );
    std::fs::copy(dir.join("results.jsonl"), old.path().join("results.jsonl")).unwrap();
    hot::post_process(old.path(), false).unwrap();
    assert!(
        std::fs::read(old.path().join("hotspots.json")).unwrap()
            == std::fs::read(dir.join("hotspots.json")).unwrap(),
        "hotspots.json differs from the file-based path"
    );
}

// ---------------------------------------------------------------- #260

fn git(dir: &Path, args: &[&str]) {
    let st = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        st.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&st.stderr)
    );
}

/// A git repository shaped as an lpg tree: `Cargo.toml`, `src/lib.rs`,
/// a `.gitignore` that ignores `src/gen/`, one commit.
fn tree(scratch: &Scratch) -> PathBuf {
    let t = scratch.path().join("lpg");
    std::fs::create_dir_all(t.join("src/gen")).unwrap();
    std::fs::write(t.join("Cargo.toml"), "[package]\nname = \"lpg\"\n").unwrap();
    std::fs::write(t.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
    std::fs::write(t.join(".gitignore"), "src/gen/\n").unwrap();
    std::fs::write(t.join("src/gen/table.rs"), "1\n").unwrap();
    git(&t, &["init", "-q"]);
    git(&t, &["add", "-A"]);
    git(&t, &["commit", "-q", "-m", "one"]);
    std::fs::canonicalize(t).unwrap()
}

fn env() -> Vec<(OsString, OsString)> {
    std::env::vars_os().collect()
}

fn key(harness: &Path, t: &TreeInput, cwd: &Path, env: &[(OsString, OsString)]) -> String {
    let text = compare::build_inputs(harness, t, cwd, env).unwrap();
    compare::hash_text(&text).unwrap()
}

/// The build key is stable for unchanged inputs and changes with each
/// input kind: an lpg source file (tracked, untracked, ignored under
/// `src/`), the lpg commit, a harness file, `RUSTFLAGS`, another `CARGO*`
/// variable, a cargo configuration file of the build's directory, and
/// the revision against the path. A changed key misses the cache, so the
/// competitor is rebuilt.
#[test]
fn build_key_changes_with_every_input_kind() {
    let s = Scratch::results("c1-key");
    let t = tree(&s);
    let harness_src = Path::new(env!("CARGO_MANIFEST_DIR"));
    let harness = s.path().join("harness");
    compare::copy_harness(harness_src, &harness, &t).unwrap();
    let cwd = s.path().join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let e = env();
    let p = TreeInput::Path(t.clone());
    let k0 = key(&harness, &p, &cwd, &e);
    assert_eq!(k0, key(&harness, &p, &cwd, &e), "the key is not stable");
    let mut seen = vec![k0.clone()];
    let mut differs = |what: &str, k: String| {
        assert!(!seen.contains(&k), "{what}: the key did not change");
        seen.push(k);
    };

    // lpg sources.
    std::fs::write(t.join("src/lib.rs"), "pub fn f() { let _ = 1; }\n").unwrap();
    differs("tracked lpg file", key(&harness, &p, &cwd, &e));
    std::fs::write(t.join("src/new.rs"), "\n").unwrap();
    differs("untracked lpg file", key(&harness, &p, &cwd, &e));
    std::fs::write(t.join("src/gen/table.rs"), "2\n").unwrap();
    differs("ignored lpg file under src", key(&harness, &p, &cwd, &e));
    git(&t, &["add", "-A"]);
    git(&t, &["commit", "-q", "-m", "two"]);
    differs("lpg commit", key(&harness, &p, &cwd, &e));
    std::fs::write(t.join("README.md"), "x\n").unwrap();
    differs(
        "untracked lpg file outside src",
        key(&harness, &p, &cwd, &e),
    );

    // Harness sources.
    let f = harness.join("src/compare.rs");
    let mut text = std::fs::read_to_string(&f).unwrap();
    text.push_str("\n// changed\n");
    std::fs::write(&f, text).unwrap();
    differs("harness file", key(&harness, &p, &cwd, &e));
    let mut lock = std::fs::read_to_string(harness.join("Cargo.lock")).unwrap();
    lock.push('\n');
    std::fs::write(harness.join("Cargo.lock"), lock).unwrap();
    differs("Cargo.lock", key(&harness, &p, &cwd, &e));

    // Environment.
    let mut e2 = e.clone();
    e2.retain(|(k, _)| k != "RUSTFLAGS");
    e2.push(("RUSTFLAGS".into(), "-C target-cpu=native".into()));
    differs("RUSTFLAGS", key(&harness, &p, &cwd, &e2));
    let mut e3 = e.clone();
    e3.push(("CARGO_PROFILE_LAB_DEBUG".into(), "false".into()));
    differs("CARGO_PROFILE_LAB_DEBUG", key(&harness, &p, &cwd, &e3));

    // Cargo configuration read from the build's directory.
    std::fs::create_dir_all(cwd.join(".cargo")).unwrap();
    std::fs::write(
        cwd.join(".cargo/config.toml"),
        "[build]\nrustflags = [\"-C\", \"force-frame-pointers=yes\"]\n",
    )
    .unwrap();
    differs("cargo config", key(&harness, &p, &cwd, &e));

    // A revision is keyed by its commit, not by a path.
    differs(
        "revision",
        key(&harness, &TreeInput::Revision("0".repeat(40)), &cwd, &e),
    );
}

/// An input that cannot be hashed makes the key fail, so the competitor is
/// built: a tree that is not the top of a git repository.
#[test]
fn an_unhashable_tree_has_no_key() {
    let s = Scratch::results("c1-nokey");
    let t = s.path().join("plain");
    std::fs::create_dir_all(t.join("src")).unwrap();
    std::fs::write(t.join("Cargo.toml"), "").unwrap();
    std::fs::write(t.join("src/lib.rs"), "").unwrap();
    let t = std::fs::canonicalize(t).unwrap();
    let r = compare::build_inputs(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        &TreeInput::Path(t),
        s.path(),
        &env(),
    );
    assert!(r.is_err(), "{r:?}");
}

/// The cache returns a stored binary while its SHA-256 matches, misses
/// once the file changes, and keeps at most `CACHE_KEEP` entries, never
/// evicting the ones the comparison uses.
#[test]
fn cache_reuses_verifies_and_evicts() {
    let s = Scratch::results("c1-cache");
    let root = s.path();
    let store = |k: &str, body: &str, keep: &[String]| {
        let b = root.join(format!("built-{k}"));
        std::fs::write(&b, body).unwrap();
        let sum = compare::hash_text(body).unwrap();
        compare::cache_store(root, k, "inputs\n", &b, &sum, k, keep).unwrap()
    };
    let (path, _) = store("k0", "binary zero", &[]);
    assert!(!root.join("built-k0").exists(), "the binary was not moved");
    let (hit, sum) = compare::cache_lookup(root, "k0").expect("a hit");
    assert_eq!(hit, path);
    assert_eq!(sum, compare::hash_text("binary zero").unwrap());
    assert!(compare::cache_lookup(root, "k1").is_none());
    std::fs::write(&path, "tampered").unwrap();
    assert!(
        compare::cache_lookup(root, "k0").is_none(),
        "a changed binary was reused"
    );

    let keep = vec!["k1".to_owned()];
    store("k1", "one", &[]);
    for i in 2..8 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        store(&format!("k{i}"), &format!("b{i}"), &keep);
    }
    let mut left: Vec<String> = std::fs::read_dir(root.join(compare::CACHE_DIR))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left.len(), compare::CACHE_KEEP, "{left:?}");
    assert!(
        left.contains(&"k1".to_owned()),
        "a used entry was evicted: {left:?}"
    );
    assert!(left.contains(&"k7".to_owned()), "{left:?}");
}

// ---------------------------------------------------------------- #278

/// An odd iteration count is rounded up to even, and over an even count
/// the rotation runs each competitor first in exactly half the
/// iterations; the order line says whether a report is balanced.
#[test]
fn compare_order_is_balanced() {
    assert_eq!(compare::balanced_iterations(1), 2);
    assert_eq!(compare::balanced_iterations(3), 4);
    assert_eq!(compare::balanced_iterations(6), 6);
    assert_eq!(compare::balanced_iterations(20), 20);
    for n in [2usize, 4, 6, 20] {
        let first_b = (0..n).filter(|i| compare::rotation(*i, 2)[0] == 0).count();
        assert_eq!(first_b * 2, n, "n {n}");
        assert!(
            compare::order_line(n).contains("balanced, so"),
            "{}",
            compare::order_line(n)
        );
    }
    let odd = compare::order_line(3);
    assert!(
        odd.contains("baseline ran first in 2 and candidate in 1 of 3"),
        "{odd}"
    );
    assert!(odd.contains("not balanced"), "{odd}");
}

/// The competitors' work directory names have equal lengths, so that the
/// paths lpg allocates and stores do not differ in size between them.
#[test]
fn work_directory_names_have_equal_lengths() {
    let [a, b] = compare::WORK_NAMES;
    assert_ne!(a, b);
    assert_eq!(a.len(), b.len());
}
