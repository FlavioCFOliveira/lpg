//! Self-tests of the test framework (TS-30 Test framework; rmp #98, #99,
//! #100, #101, #102). Behaviour that ends a test (a failure, a skip, the end-of-test
//! checks) runs in a child process ([`super::child`]); the targets below
//! do nothing unless a child runs them with a role.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::path::Path;
use std::rc::Rc;

use rand::Rng;

use super::child;
use super::env::{
    Base, CAPS, CRANKY_RATE, Flavour, LARGE_CAP, MIN_CAP, RandomEnv, RuntimeChoice, Suppress,
};
use super::lpg_test;
use super::random::{
    Config, TestContext, fmix64, format_seed, iteration_seed, murmur3, parse_seed, stream_seed,
    test_seed,
};
use super::runner::{Group, Outcome, reproduce_line, run_with};
use super::storage::Wrapper;
use crate::Parameters;
use crate::api::TransactionOptions;
use crate::tx::Isolation;
use crate::types::Value;

/// The full path of the test function `name` of this module.
fn path(name: &str) -> String {
    child::test_path(module_path!(), name)
}

/// The child's standard output and error, joined.
fn output(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The value after `key` in `text`, up to the next space or line end.
fn after<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let start = text.find(key)? + key.len();
    text[start..].split([' ', '\n']).next()
}

/// The lines of `text` that start with `prefix`.
fn lines<'a>(text: &'a str, prefix: &str) -> Vec<&'a str> {
    text.lines().filter(|l| l.starts_with(prefix)).collect()
}

// ---------------------------------------------------------------------
// rmp #98: seeds, TestContext, lpg_test!, failure output.
// ---------------------------------------------------------------------

/// MurmurHash3 `x64_128`'s first word equals SMHasher's reference
/// (`MurmurHash3_x64_128`, seed 0, SMHasher @ `07bb4de`, compiled and run
/// on 2026-12-11): the empty input, inputs shorter than a block, one block
/// (16 bytes), a block and a tail byte, and multi-byte UTF-8.
#[test]
fn murmur3_matches_the_smhasher_reference() {
    for (input, want) in [
        ("", 0x0000_0000_0000_0000),
        ("a", 0x8555_5565_F659_7889),
        ("hello", 0xCBD8_A7B3_41BD_9B02),
        ("test_support::random::tests::x", 0xA5E7_0476_5544_3753),
        ("0123456789abcdef", 0x4BE0_6D94_CF4A_D1A7),
        ("0123456789abcdefg", 0x8E32_612D_AA45_F9DE),
        ("env", 0x2FD6_026D_DBBE_A719),
        ("héllo", 0x4E31_7B11_7285_5C8A),
    ] {
        assert_eq!(murmur3(input.as_bytes()), want, "{input:?}");
    }
    assert_eq!(fmix64(0), 0);
    // SMHasher's `fmix64` of 1, from a C build of it (2026-12-11).
    assert_eq!(fmix64(1), 0xB456_BCFC_34C2_CB2C);
}

/// `LPG_TEST_SEED` accepts `ROOT` and `ROOT:TEST` in either case and
/// rejects anything else; seeds print in upper-case hexadecimal without
/// leading zeros and parse back.
#[test]
fn seeds_parse_root_and_root_test_and_reject_invalid_hex() {
    assert_eq!(parse_seed("1a2B"), Ok((0x1A2B, None)));
    assert_eq!(parse_seed("FFFFFFFFFFFFFFFF"), Ok((u64::MAX, None)));
    assert_eq!(parse_seed("deadBEEF:0"), Ok((0xDEAD_BEEF, Some(0))));
    for bad in [
        "",
        "xyz",
        "12g",
        "0x12",
        " 12",
        "12 ",
        "1:",
        ":1",
        "1:2:3",
        "-1",
        "+1",
        "12345678901234567",
        "1:12345678901234567",
    ] {
        let e = parse_seed(bad).unwrap_err();
        assert!(e.contains("LPG_TEST_SEED"), "{bad:?}: {e}");
    }
    assert_eq!(format_seed(0), "0");
    assert_eq!(format_seed(0xAB), "AB");
    assert_eq!(format_seed(u64::MAX), "FFFFFFFFFFFFFFFF");
    for s in [0, 1, 0xF0, 0x0123_4567_89AB_CDEF, u64::MAX] {
        assert_eq!(parse_seed(&format_seed(s)), Ok((s, None)));
    }
    let config = Config::from_vars(|n| (n == "LPG_TEST_SEED").then(|| "zz".to_owned()));
    assert!(config.unwrap_err().contains("LPG_TEST_SEED"));
}

/// Draws a fixed mix of every helper and returns what they gave.
fn draw_all(ctx: &mut TestContext) -> Vec<u64> {
    let mut v = vec![
        ctx.rng().next_u64(),
        ctx.next_in(0..1000u64),
        ctx.at_least(10) as u64,
        u64::from(ctx.rarely()),
        u64::from(ctx.usually()),
        *ctx.pick(&[1u64, 2, 3, 4, 5]),
    ];
    let mut s = [1u64, 2, 3, 4, 5, 6, 7, 8];
    ctx.shuffle(&mut s);
    v.extend(s);
    v.push(ctx.stream("worker").next_u64());
    v
}

/// The same seed gives the same draws and digest; different test paths
/// and iterations get different seeds; iteration 0 runs on the test seed.
#[test]
fn same_seed_draws_alike_and_paths_and_iterations_get_their_own_seeds() {
    let config = Rc::new(Config::fixed(0x5EED));
    let seed = test_seed(config.root, "a::b");
    let mut c1 = TestContext::new(config.clone(), "a::b", seed, None);
    let mut c2 = TestContext::new(config.clone(), "a::b", seed, None);
    let (d1, d2) = (draw_all(&mut c1), draw_all(&mut c2));
    assert_eq!(d1, d2);
    assert_eq!(c1.digest(), c2.digest());
    assert_eq!(c1.draws(), c2.draws());
    assert!(c1.draws() > 0);
    let mut c3 = TestContext::new(config.clone(), "a::b", seed ^ 1, None);
    let d3 = draw_all(&mut c3);
    assert_ne!(d1, d3);
    assert_ne!(c1.digest(), c3.digest());

    assert_eq!(seed, 0x5EED ^ fmix64(murmur3(b"a::b")));
    assert_ne!(
        test_seed(config.root, "a::b"),
        test_seed(config.root, "a::c")
    );
    let iters: BTreeSet<u64> = (0..100).map(|i| iteration_seed(seed, i)).collect();
    assert_eq!(iters.len(), 100);
    assert_eq!(iteration_seed(seed, 0), seed);
    assert_ne!(stream_seed(seed, "x"), stream_seed(seed, "y"));
    assert_eq!(c1.seed_text(), format!("5EED:{}", format_seed(seed)));
}

/// The helpers stay in their documented ranges; `at_least` scales with
/// the multiplier; `rarely` is true about 1 % of the time (5 % nightly).
/// The seeds are fixed, so the frequency checks are exact on every run.
#[test]
fn helpers_draw_in_their_ranges_and_rates() {
    let config = Rc::new(Config::fixed(1));
    let mut ctx = TestContext::new(config, "t", 7, None);
    for _ in 0..1000 {
        let n = ctx.at_least(10);
        assert!((10..=15).contains(&n), "{n}");
        assert!((5..9).contains(&ctx.next_in(5..9)));
    }
    let rare = (0..100_000).filter(|_| ctx.rarely()).count();
    assert!((700..=1300).contains(&rare), "{rare} rare in 100 000");
    let mut s: Vec<u32> = (0..64).collect();
    ctx.shuffle(&mut s);
    assert_ne!(s, (0..64).collect::<Vec<_>>());
    s.sort_unstable();
    assert_eq!(s, (0..64).collect::<Vec<_>>());

    let mut nightly = Config::fixed(1);
    nightly.nightly = true;
    nightly.multiplier = 2;
    let mut ctx = TestContext::new(Rc::new(nightly), "t", 7, None);
    for _ in 0..1000 {
        assert!((20..=30).contains(&ctx.at_least(10)));
    }
    let rare = (0..100_000).filter(|_| ctx.rarely()).count();
    assert!((4500..=5500).contains(&rare), "{rare} rare in 100 000");
}

/// `fixed_seed` pins the run seed and must come before any draw.
#[test]
fn fixed_seed_pins_the_run_seed_before_any_draw() {
    let config = Rc::new(Config::fixed(9));
    let mut a = TestContext::new(config.clone(), "t", 1, None);
    let mut b = TestContext::new(config.clone(), "t", 2, None);
    a.fixed_seed(42);
    b.fixed_seed(42);
    assert_eq!(draw_all(&mut a), draw_all(&mut b));
    assert_eq!(a.seed_text(), "9:2A");
    let mut c = TestContext::new(config, "t", 1, None);
    c.rarely();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.fixed_seed(42)));
    assert!(r.is_err());
}

/// `run_with` runs `iters` iterations on distinct seeds, the first on the
/// test seed; `ROOT:TEST` replaces the test seed; a disabled group skips
/// the body.
#[test]
fn the_runner_runs_iterations_on_their_seeds_and_skips_disabled_groups() {
    let mut config = Config::fixed(3);
    config.iters = 3;
    let config = Rc::new(config);
    let seeds = std::cell::RefCell::new(Vec::new());
    let out = run_with(&config, "x::y", &[], None, |ctx| {
        seeds.borrow_mut().push(ctx.run_seed);
    });
    assert_eq!(out, Outcome::Ran);
    let seeds = seeds.into_inner();
    let t = test_seed(3, "x::y");
    assert_eq!(seeds, vec![t, iteration_seed(t, 1), iteration_seed(t, 2)]);

    let mut pinned = Config::fixed(3);
    pinned.test_override = Some(0xABC);
    let ran = std::cell::Cell::new(0);
    run_with(&Rc::new(pinned), "x::y", &[], None, |ctx| {
        assert_eq!(ctx.run_seed, 0xABC);
        ran.set(ran.get() + 1);
    });
    assert_eq!(ran.get(), 1);

    for g in [
        Group::Nightly,
        Group::Monster,
        Group::AwaitsFix,
        Group::Datasets,
    ] {
        let out = run_with(&config, "x::y", &[g], None, |_| {
            panic!("a skipped body runs")
        });
        assert_eq!(out, Outcome::Skipped(g.name().to_owned()));
    }
    let mut on = Config::fixed(3);
    on.nightly = true;
    let ran = std::cell::Cell::new(false);
    run_with(&Rc::new(on), "x::y", &[Group::Nightly], None, |_| {
        ran.set(true)
    });
    assert!(ran.get());
}

/// The reproduce line names the seed, the shown variables (quoted when
/// needed) and the exact test; `Config` shows the `LPG_TEST_*` variables
/// set to other than their default and never `LPG_TEST_ITERS`.
#[test]
fn the_reproduce_line_shows_the_seed_the_set_variables_and_the_test() {
    let vars: HashMap<&str, &str> = [
        ("LPG_TEST_SEED", "AB:CD"),
        ("LPG_TEST_ITERS", "5"),
        ("LPG_TEST_NIGHTLY", "1"),
        ("LPG_TEST_MONSTER", "0"),
        ("LPG_TEST_MULTIPLIER", "2"),
        ("LPG_TEST_DOUBLECHECK", "1"),
        ("LPG_TEST_LEAVE_TEMP", "1"),
    ]
    .into_iter()
    .collect();
    let config = Config::from_vars(|n| vars.get(n).map(|v| (*v).to_owned())).unwrap();
    assert_eq!((config.root, config.test_override), (0xAB, Some(0xCD)));
    assert_eq!(config.iters, 5);
    assert_eq!(config.multiplier, 2);
    assert!(config.nightly && config.doublecheck && config.leave_temp && !config.monster);
    let names: Vec<&str> = config.shown.iter().map(|(n, _)| n.as_str()).collect();
    // The multiplier is at its nightly default, so it is not shown.
    assert_eq!(
        names,
        [
            "LPG_TEST_NIGHTLY",
            "LPG_TEST_LEAVE_TEMP",
            "LPG_TEST_DOUBLECHECK"
        ]
    );
    let line = reproduce_line(
        "AB:CD",
        &[
            ("LPG_TEST_NIGHTLY".to_owned(), "1".to_owned()),
            ("LPG_TEST_TUNING".to_owned(), "a b".to_owned()),
        ],
        "m::t",
    );
    assert_eq!(
        line,
        "REPRODUCE WITH: LPG_TEST_SEED=AB:CD LPG_TEST_NIGHTLY=1 LPG_TEST_TUNING='a b' \
         cargo nextest run -p lpg -- --exact m::t"
    );
    assert_eq!(
        reproduce_line("1:2", &[], "bolt::tests::t"),
        "REPRODUCE WITH: LPG_TEST_SEED=1:2 \
         cargo nextest run -p lpg --features bolt -- --exact bolt::tests::t"
    );
    for (name, value) in [
        ("LPG_TEST_ITERS", "0"),
        ("LPG_TEST_MULTIPLIER", "x"),
        ("LPG_TEST_DATASETS", "2"),
    ] {
        let e = Config::from_vars(|n| (n == name).then(|| value.to_owned())).unwrap_err();
        assert!(e.contains(name), "{e}");
    }
}

lpg_test! {
    /// The target of the failure and iteration self-tests: it prints its
    /// seed and draws, then fails under the role `fail`.
    fn child_target_draws(ctx) {
        let Some(role) = child::role() else { return };
        let draws = draw_all(ctx);
        eprintln!("RUN {} DRAWS {draws:?} DIGEST {:016X}", ctx.seed_text(), ctx.digest());
        if role == "fail" {
            panic!("fails on purpose after drawing {}", draws[1]);
        }
    }
}

/// A failing test prints the reproduce line, `NOTE: env` and the system
/// line; running the printed seed again reproduces the same draws and the
/// same failure.
#[test]
fn a_failure_prints_a_reproduce_line_whose_seed_reproduces_it() {
    let target = path("child_target_draws");
    let out = child::run(&target, "fail", &[]);
    assert!(!out.status.success());
    let text = output(&out);
    let repro = lines(&text, "REPRODUCE WITH: ");
    assert_eq!(repro.len(), 1, "{text}");
    let seed = after(repro[0], "LPG_TEST_SEED=").expect("a seed");
    assert!(
        repro[0].ends_with(&format!(" cargo nextest run -p lpg -- --exact {target}")),
        "{text}"
    );
    let env = lines(&text, "NOTE: env ");
    assert_eq!(env.len(), 1, "{text}");
    for key in [
        "storage=FaultStorage>",
        "cap=",
        "tuning=commits=",
        "spill_quota=",
        "runtime=",
        "isolation=",
        "concurrency=",
        "asserting_ops=",
        "scan_checks=on",
        "cranky=",
    ] {
        assert!(env[0].contains(key), "{key} missing: {}", env[0]);
    }
    let system = lines(&text, "NOTE: Linux ");
    assert_eq!(system.len(), 1, "{text}");
    for key in [" cpus=", " rustc=", " commit="] {
        assert!(system[0].contains(key), "{key} missing: {}", system[0]);
    }
    let run = lines(&text, "RUN ");
    assert_eq!(run.len(), 1, "{text}");
    assert!(run[0].starts_with(&format!("RUN {seed} ")), "{text}");
    let message = lines(&text, "fails on purpose");

    let again = child::run(&target, "fail", &[("LPG_TEST_SEED", OsStr::new(seed))]);
    assert!(!again.status.success());
    let text2 = output(&again);
    assert_eq!(lines(&text2, "RUN "), run, "{text2}");
    assert_eq!(lines(&text2, "fails on purpose"), message, "{text2}");
    assert_eq!(lines(&text2, "REPRODUCE WITH: "), repro, "{text2}");
}

/// `LPG_TEST_ITERS=3` runs three iterations on three distinct seeds.
#[test]
fn lpg_test_iters_runs_three_iterations_with_distinct_seeds() {
    let out = child::run(
        &path("child_target_draws"),
        "pass",
        &[("LPG_TEST_ITERS", OsStr::new("3"))],
    );
    let text = output(&out);
    assert!(out.status.success(), "{text}");
    let seeds: BTreeSet<&str> = lines(&text, "RUN ")
        .iter()
        .filter_map(|l| after(l, "RUN "))
        .collect();
    assert_eq!(seeds.len(), 3, "{text}");
}

lpg_test! {
    /// The target of the group self-test: never run without its group.
    group Nightly, Monster;
    fn child_target_nightly_monster(ctx) {
        if child::role().is_some() {
            eprintln!("BODY RAN {}", ctx.seed_text());
        }
    }
}

/// A test whose group is disabled prints `SKIPPED <group>` and passes
/// without running its body; with its groups enabled the body runs.
#[test]
fn a_disabled_group_prints_skipped() {
    let target = path("child_target_nightly_monster");
    let off = [
        ("LPG_TEST_NIGHTLY", OsStr::new("0")),
        ("LPG_TEST_MONSTER", OsStr::new("0")),
    ];
    let out = child::run(&target, "group", &off);
    let text = output(&out);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("SKIPPED nightly"), "{text}");
    assert!(!text.contains("BODY RAN"), "{text}");
    let on = [
        ("LPG_TEST_NIGHTLY", OsStr::new("1")),
        ("LPG_TEST_MONSTER", OsStr::new("1")),
    ];
    let text = output(&child::run(&target, "group", &on));
    assert!(text.contains("BODY RAN"), "{text}");
    assert!(!text.contains("SKIPPED"), "{text}");
}

lpg_test! {
    /// The target of the double-check self-test: under the role `hashmap`
    /// its draws follow a `HashMap`'s iteration order, which differs
    /// between two maps; under `seeded` they follow the seed only.
    fn child_target_doublecheck(ctx) {
        let Some(role) = child::role() else { return };
        let map: HashMap<u32, u32> = (1..=64).map(|k| (k, k)).collect();
        let mut keys: Vec<u32> = map.keys().copied().collect();
        if role == "seeded" {
            keys.sort_unstable();
        }
        for k in keys {
            for _ in 0..k {
                ctx.rng().next_u32();
            }
            ctx.rarely();
        }
    }
}

/// `LPG_TEST_DOUBLECHECK=1` fails a test whose draws depend on `HashMap`
/// iteration order and passes one whose draws depend on the seed only.
#[test]
fn doublecheck_fails_hashmap_order_draws_and_passes_seeded_ones() {
    let target = path("child_target_doublecheck");
    let on = [("LPG_TEST_DOUBLECHECK", OsStr::new("1"))];
    let out = child::run(&target, "hashmap", &on);
    let text = output(&out);
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("LPG_TEST_DOUBLECHECK: the draw digests"),
        "{text}"
    );
    assert!(text.contains("REPRODUCE WITH: "), "{text}");
    assert!(
        text.contains("LPG_TEST_DOUBLECHECK=1 cargo nextest"),
        "{text}"
    );
    let out = child::run(&target, "seeded", &on);
    assert!(out.status.success(), "{}", output(&out));
    // Without the double-check the order-dependent test passes; it is
    // turned off explicitly, since the child inherits the parent's
    // environment, which a doublecheck run of the suite sets.
    let off = [("LPG_TEST_DOUBLECHECK", OsStr::new("0"))];
    let out = child::run(&target, "hashmap", &off);
    assert!(out.status.success(), "{}", output(&out));
}

lpg_test! {
    /// The target of the step-log double-check self-test: its draws follow
    /// the seed only, while under the role `hashmap` its step log follows a
    /// `HashMap`'s iteration order, as a result that depends on more than
    /// the seed would; under `seeded` the log is sorted.
    fn child_target_doublecheck_steps(ctx) {
        let Some(role) = child::role() else { return };
        let n = ctx.at_least(64);
        let map: HashMap<usize, usize> = (0..n).map(|k| (k, k * k)).collect();
        let mut steps: Vec<String> = map.iter().map(|(k, v)| format!("{k} -> {v}")).collect();
        if role == "seeded" {
            steps.sort_unstable();
        }
        ctx.life.step_log = steps;
    }
}

/// `LPG_TEST_DOUBLECHECK=1` also compares the step logs of the two runs, as
/// Turso's `--doublecheck` compares the result of every interaction: a test
/// whose draws are equal but whose step log follows `HashMap` order fails,
/// naming the first differing step; a seeded one passes.
#[test]
fn doublecheck_fails_a_step_log_that_depends_on_more_than_the_seed() {
    let target = path("child_target_doublecheck_steps");
    let on = [("LPG_TEST_DOUBLECHECK", OsStr::new("1"))];
    let out = child::run(&target, "hashmap", &on);
    let text = output(&out);
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("LPG_TEST_DOUBLECHECK: the step logs of two runs"),
        "{text}"
    );
    assert!(!text.contains("the draw digests"), "{text}");
    assert!(text.contains("REPRODUCE WITH: "), "{text}");
    let out = child::run(&target, "seeded", &on);
    assert!(out.status.success(), "{}", output(&out));
    // Off explicitly: the child inherits the parent's environment.
    let off = [("LPG_TEST_DOUBLECHECK", OsStr::new("0"))];
    let out = child::run(&target, "hashmap", &off);
    assert!(out.status.success(), "{}", output(&out));
}

lpg_test! {
    /// An async test runs on each flavour, with the environment's runtime
    /// pinned to that flavour.
    async fn async_tests_run_on_both_flavours(ctx) {
        let flavour = tokio::runtime::Handle::current().runtime_flavor();
        let want = match ctx.env().runtime.flavour() {
            Flavour::CurrentThread => tokio::runtime::RuntimeFlavor::CurrentThread,
            Flavour::MultiThread => tokio::runtime::RuntimeFlavor::MultiThread,
        };
        assert_eq!(flavour, want);
        let suffix = if want == tokio::runtime::RuntimeFlavor::CurrentThread {
            "::current_thread"
        } else {
            "::multi_thread"
        };
        assert!(ctx.path.ends_with(suffix), "{}", ctx.path);
        tokio::task::yield_now().await;
    }
}

// ---------------------------------------------------------------------
// rmp #99: lifecycle.
// ---------------------------------------------------------------------

lpg_test! {
    /// The target of the lifecycle self-tests, one scenario per role.
    fn child_target_lifecycle(ctx) {
        let Some(role) = child::role() else { return };
        match role.as_str() {
            "temp-fail" | "temp-pass" | "leave-temp" => {
                let dir = ctx.temp_dir().to_path_buf();
                std::fs::write(dir.join("evidence"), b"x").unwrap();
                eprintln!("TEMP {}", dir.display());
                assert!(role == "temp-pass", "fails on purpose with a temp dir");
            }
            "persistent" => {
                ctx.persistent_dir();
                eprintln!("AFTER persistent_dir");
            }
            "persistent-fail" => {
                let dir = ctx.persistent_dir().to_path_buf();
                std::fs::write(dir.join("evidence"), b"x").unwrap();
                eprintln!("PERSISTENT {} DRAW {}", dir.display(), ctx.next_in(0..1_000_000u32));
                panic!("fails on purpose in a persistent directory");
            }
            "leak-thread" => {
                std::thread::Builder::new()
                    .name("leaked".to_owned())
                    .spawn(|| loop {
                        std::thread::park();
                    })
                    .unwrap();
            }
            "leak-fd" => {
                let f = std::fs::File::open("/proc/self/stat").unwrap();
                std::mem::forget(f);
            }
            "leak-handle" => {
                let rt = ctx.runtime();
                let db = rt.block_on(ctx.new_database());
                std::mem::forget(db);
            }
            "spawn-panic" => {
                ctx.spawn("boom", |_rng| panic!("the boom thread panics"));
            }
            "spill-file" => {
                let e = ctx.new_engine();
                let location = e.core().location.clone();
                e.close().unwrap();
                std::fs::write(location.join(crate::storage::spill::TMP).join("left"), b"x")
                    .unwrap();
            }
            other => panic!("unknown role {other}"),
        }
    }
}

/// Runs the lifecycle target with `role` and `vars`, and returns its
/// success and output.
///
/// The double-check is off in the child unless `vars` sets it: the child
/// inherits the parent's environment, and under `LPG_TEST_DOUBLECHECK=1`
/// the reproduce lines the checks match would carry it too.
fn lifecycle(role: &str, vars: &[(&str, &OsStr)]) -> (bool, String) {
    let mut all = vec![("LPG_TEST_DOUBLECHECK", OsStr::new("0"))];
    all.extend_from_slice(vars);
    let out = child::run(&path("child_target_lifecycle"), role, &all);
    (out.status.success(), output(&out))
}

/// The temporary directory printed by the lifecycle target.
fn temp_of(text: &str) -> &Path {
    Path::new(after(text, "TEMP ").expect("the target prints its directory"))
}

/// A failing and a passing test both remove their directory; with
/// `LPG_TEST_LEAVE_TEMP=1` a failing test keeps it and prints its path.
#[test]
fn the_temp_dir_is_removed_after_failure_and_success_unless_left() {
    let (ok, text) = lifecycle("temp-fail", &[]);
    assert!(!ok, "{text}");
    let dir = temp_of(&text);
    assert!(dir.starts_with(super::GRAPH_DIR), "{text}");
    assert!(!dir.exists(), "{text}");
    assert!(text.contains("REPRODUCE WITH: "), "{text}");

    let (ok, text) = lifecycle("temp-pass", &[]);
    assert!(ok, "{text}");
    assert!(!temp_of(&text).exists(), "{text}");

    let (ok, text) = lifecycle("leave-temp", &[("LPG_TEST_LEAVE_TEMP", OsStr::new("1"))]);
    assert!(!ok, "{text}");
    let dir = temp_of(&text);
    let kept = dir.exists() && dir.join("evidence").exists();
    // Removed here before the checks, so a failing check leaves nothing.
    let _ = std::fs::remove_dir_all(dir);
    assert!(kept, "{text}");
    assert!(
        text.contains(&format!("NOTE: LPG_TEST_LEAVE_TEMP kept {}", dir.display())),
        "{text}"
    );
    assert!(
        text.contains("LPG_TEST_LEAVE_TEMP=1 cargo nextest"),
        "{text}"
    );
}

/// `persistent_dir()` without `LPG_LAB_EXT4` or `LPG_LAB_XFS` prints
/// `SKIPPED persistent-storage` and ends the test, which passes.
#[test]
fn persistent_dir_without_a_lab_variable_skips() {
    let none = [
        ("LPG_LAB_EXT4", OsStr::new("")),
        ("LPG_LAB_XFS", OsStr::new("")),
    ];
    let (ok, text) = lifecycle("persistent", &none);
    assert!(ok, "{text}");
    assert!(text.contains("SKIPPED persistent-storage"), "{text}");
    assert!(!text.contains("AFTER persistent_dir"), "{text}");
}

/// rmp #98 (FINDING 1068): a test that called `persistent_dir()` prints a
/// reproduce command that carries the lab variable it used, with its
/// value; running that command (in an environment without the other lab
/// variable) runs the test on the same directory and reproduces the
/// failure instead of printing `SKIPPED persistent-storage`.
#[test]
fn a_failure_in_persistent_dir_reproduces_with_its_lab_variable() {
    // A stand-in for a persistent lab directory: the test checks the
    // reproduce command only, not durability.
    let lab = super::graph_dir();
    let lab_text = lab.path().to_str().unwrap().to_owned();
    let vars = [
        ("LPG_LAB_EXT4", OsStr::new("")),
        ("LPG_LAB_XFS", OsStr::new(&lab_text)),
    ];
    let (ok, text) = lifecycle("persistent-fail", &vars);
    assert!(!ok, "{text}");
    let repro = lines(&text, "REPRODUCE WITH: ");
    assert_eq!(repro.len(), 1, "{text}");
    assert!(
        repro[0].contains(&format!(
            " LPG_LAB_XFS={lab_text} cargo nextest run -p lpg -- --exact "
        )),
        "{text}"
    );
    assert!(!repro[0].contains("LPG_LAB_EXT4"), "{text}");
    let first = lines(&text, "PERSISTENT ");
    assert_eq!(first.len(), 1, "{text}");
    assert!(
        first[0].starts_with(&format!("PERSISTENT {lab_text}/")),
        "{text}"
    );
    // The dir was removed after the failure.
    let dir = after(first[0], "PERSISTENT ").unwrap();
    assert!(!Path::new(dir).exists(), "{text}");

    // Re-run with exactly the variables of the reproduce command.
    let seed = after(repro[0], "LPG_TEST_SEED=").unwrap();
    let lab_value = after(repro[0], "LPG_LAB_XFS=").unwrap();
    let again = [
        ("LPG_LAB_EXT4", OsStr::new("")),
        ("LPG_LAB_XFS", OsStr::new(lab_value)),
        ("LPG_TEST_SEED", OsStr::new(seed)),
    ];
    let (ok, text2) = lifecycle("persistent-fail", &again);
    assert!(!ok, "{text2}");
    assert!(!text2.contains("SKIPPED"), "{text2}");
    assert_eq!(lines(&text2, "PERSISTENT "), first, "{text2}");
    assert_eq!(lines(&text2, "REPRODUCE WITH: "), repro, "{text2}");
    assert!(
        text2.contains("fails on purpose in a persistent directory"),
        "{text2}"
    );
}

/// A leaked thread, a leaked descriptor, a leaked database handle, a
/// panicking spawned thread and a spill file left in `tmp/` each fail the
/// test with their own message and a reproduce line.
#[test]
fn leaks_and_spawned_panics_fail_with_their_own_messages() {
    for (role, vars, message) in [
        (
            "leak-thread",
            &[][..],
            "threads started by the test are still alive",
        ),
        (
            "leak-fd",
            &[("NEXTEST", OsStr::new("1"))][..],
            "descriptors opened by the test are still open",
        ),
        (
            "leak-handle",
            &[][..],
            "a database opened through the framework is still open",
        ),
        (
            "spawn-panic",
            &[][..],
            "a thread spawned by the test panicked",
        ),
        ("spill-file", &[][..], "holds files at the end of the test"),
    ] {
        let (ok, text) = lifecycle(role, vars);
        assert!(!ok, "{role}: {text}");
        assert!(text.contains(message), "{role}: {text}");
        assert!(text.contains("REPRODUCE WITH: "), "{role}: {text}");
        if role == "spawn-panic" {
            assert!(text.contains("`boom`"), "{text}");
            assert!(text.contains("the boom thread panics"), "{text}");
        }
        if role == "leak-thread" {
            assert!(text.contains("leaked"), "{text}");
        }
    }
}

// ---------------------------------------------------------------------
// rmp #100: environment and factories.
// ---------------------------------------------------------------------

/// The environment of seed `s` with no pin.
fn env_of(s: u64) -> RandomEnv {
    RandomEnv::draw(s, 1, &super::env::Overrides::default(), None)
}

/// Every value an environment's choices take over `seeds`, as text.
fn values(envs: impl Iterator<Item = RandomEnv>) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    for e in envs {
        seen.insert(format!("base={:?}", e.base));
        seen.insert(format!("cap={}", e.cap));
        seen.insert(format!("commits={}", e.tuning.checkpoint_commits));
        seen.insert(format!("wal_bytes={}", e.tuning.checkpoint_wal_bytes));
        seen.insert(format!("interval={:?}", e.tuning.checkpoint_interval));
        seen.insert(format!("gc={:?}", e.tuning.gc_interval));
        seen.insert(format!("spill={:?}", e.spill_quota));
        seen.insert(format!("runtime={}", e.runtime));
        seen.insert(format!("isolation={:?}", e.isolation));
        seen.insert(format!("concurrency={}", e.concurrency));
        for w in Wrapper::ALL {
            seen.insert(format!("{}={}", w.name(), e.wrappers.contains(&w)));
        }
        seen.insert(format!("asserting_ops={}", e.asserting_ops));
        seen.insert(format!("cranky={:?}", e.cranky));
    }
    seen
}

/// The same seed gives the same environment, and over 1 000 seeds every
/// value of every choice occurs. The seeds are fixed (0 to 999), so the
/// rare values' occurrence is checked exactly on every run.
#[test]
fn the_same_seed_gives_the_same_env_and_every_value_occurs_over_1000_seeds() {
    for s in 0..1000 {
        assert_eq!(env_of(s), env_of(s));
    }
    assert_ne!(env_of(1), env_of(2));
    let seen = values((0..1000).map(env_of));
    let mut want = vec![
        "base=Fs".to_owned(),
        "base=NoFlush".to_owned(),
        format!("cap={}", MIN_CAP),
        format!("cap={LARGE_CAP}"),
        "spill=None".to_owned(),
        "spill=Some(0)".to_owned(),
        "runtime=current_thread".to_owned(),
        "isolation=Serializable".to_owned(),
        "isolation=Snapshot".to_owned(),
    ];
    want.extend(CAPS.iter().map(|c| format!("cap={c}")));
    for n in [100_000u64, 1_000, 100, 1] {
        want.push(format!("commits={n}"));
    }
    for n in [
        crate::storage::engine::CHECKPOINT_WAL_BYTES,
        4 << 20,
        1 << 20,
        8192,
    ] {
        want.push(format!("wal_bytes={n}"));
    }
    for ms in [900_000u64, 1000, 10] {
        want.push(format!(
            "interval={:?}",
            std::time::Duration::from_millis(ms)
        ));
    }
    for ms in [30_000u64, 100, 1] {
        want.push(format!("gc={:?}", std::time::Duration::from_millis(ms)));
    }
    for n in [1, 2, 4, 8] {
        want.push(format!("runtime=multi_thread:{n}"));
    }
    for n in [1, 2, 4, 16] {
        want.push(format!("concurrency={n}"));
    }
    for on in [true, false] {
        for w in Wrapper::ALL {
            want.push(format!("{}={on}", w.name()));
        }
        want.push(format!("asserting_ops={on}"));
    }
    want.push("cranky=None".to_owned());
    want.push(format!("cranky={:?}", Some(CRANKY_RATE)));
    for w in &want {
        assert!(seen.contains(w), "{w} never drawn in 1000 seeds: {seen:?}");
    }
    assert_eq!(seen.len(), want.len(), "unexpected values: {seen:?}");
}

/// Each override pins its choice over 1 000 seeds and appears in the
/// reproduce command; an invalid override value fails.
#[test]
fn overrides_pin_their_choice_and_appear_in_the_reproduce_command() {
    let vars: HashMap<&str, &str> = [
        ("LPG_TEST_STORAGE", "NoFlush"),
        ("LPG_TEST_CAP", "12582912"),
        (
            "LPG_TEST_TUNING",
            "commits=7,wal_bytes=65536,interval_ms=250,gc_ms=5",
        ),
        ("LPG_TEST_RUNTIME", "multi_thread:3"),
        ("LPG_TEST_ISOLATION", "Snapshot"),
    ]
    .into_iter()
    .collect();
    let config = Config::from_vars(|n| vars.get(n).map(|v| (*v).to_owned())).unwrap();
    for s in 0..1000 {
        let e = RandomEnv::draw(s, 1, &config.overrides, None);
        assert_eq!(e.base, Base::NoFlush);
        assert_eq!(e.cap, 12_582_912);
        assert_eq!(
            e.tuning.to_string(),
            "commits=7,wal_bytes=65536,interval_ms=250,gc_ms=5"
        );
        assert_eq!(e.runtime, RuntimeChoice::MultiThread(3));
        assert_eq!(e.isolation, Isolation::Snapshot);
    }
    let line = reproduce_line("1:2", &config.shown, "m::t");
    for (name, value) in &vars {
        assert!(
            line.contains(&format!(" {name}={value} ")),
            "{name}: {line}"
        );
    }
    // A whole stack and the cranky rate pin too, in `NOTE: env` syntax.
    let stack = "FaultStorage>AssertingStorage>HandleTrackingStorage>FsStorage";
    let vars: HashMap<&str, &str> = [("LPG_TEST_STORAGE", stack), ("LPG_TEST_CRANKY", "0.05")]
        .into_iter()
        .collect();
    let pinned = Config::from_vars(|n| vars.get(n).map(|v| (*v).to_owned())).unwrap();
    for s in 0..1000 {
        let e = RandomEnv::draw(s, 1, &pinned.overrides, None);
        assert_eq!(e.stack(), stack);
        assert_eq!(e.cranky, Some(0.05));
    }
    let line = reproduce_line("1:2", &pinned.shown, "m::t");
    assert!(
        line.contains(&format!(" LPG_TEST_STORAGE='{stack}' ")),
        "{line}"
    );
    assert!(line.contains(" LPG_TEST_CRANKY=0.05 "), "{line}");
    let off = Config::from_vars(|n| (n == "LPG_TEST_CRANKY").then(|| "0".to_owned())).unwrap();
    assert!((0..1000).all(|s| RandomEnv::draw(s, 1, &off.overrides, None).cranky.is_none()));
    // A bare base pins only the base; the wrappers are still drawn.
    let base = Config::from_vars(|n| (n == "LPG_TEST_STORAGE").then(|| "NoFlush".to_owned()));
    let base = base.unwrap();
    let stacks: BTreeSet<String> = (0..1000)
        .map(|s| RandomEnv::draw(s, 1, &base.overrides, None).stack())
        .collect();
    assert!(
        stacks.len() > 1 && stacks.iter().all(|s| s.ends_with(">NoFlush")),
        "{stacks:?}"
    );
    // An async test's flavour wins over the pinned flavour; the pinned
    // worker count stays.
    let e = RandomEnv::draw(1, 1, &config.overrides, Some(Flavour::CurrentThread));
    assert_eq!(e.runtime, RuntimeChoice::CurrentThread);
    for (name, value) in [
        ("LPG_TEST_STORAGE", "Mem"),
        ("LPG_TEST_CAP", "32M"),
        ("LPG_TEST_TUNING", "commits=1"),
        ("LPG_TEST_RUNTIME", "multi_thread:0"),
        ("LPG_TEST_ISOLATION", "ReadCommitted"),
        (
            "LPG_TEST_STORAGE",
            "FaultStorage>ExtrasStorage>AssertingStorage>NoFlush",
        ),
        ("LPG_TEST_STORAGE", "FaultStorage>Bogus>NoFlush"),
        ("LPG_TEST_STORAGE", "FaultStorage"),
        ("LPG_TEST_CRANKY", "2"),
        ("LPG_TEST_CRANKY", "often"),
    ] {
        let e = Config::from_vars(|n| (n == name).then(|| value.to_owned())).unwrap_err();
        assert!(e.contains(name), "{e}");
    }
}

/// A suppressed value never occurs over 1 000 seeds, and suppressing one
/// choice leaves the others unchanged.
#[test]
fn suppressed_values_never_occur_over_1000_seeds() {
    let all = [
        Suppress::Base(Base::NoFlush),
        Suppress::Flavour(Flavour::MultiThread),
        Suppress::Isolation(Isolation::Snapshot),
        Suppress::SpillQuota,
        Suppress::ExtremeCap,
        Suppress::ExtremeTuning,
        Suppress::Wrapper(Wrapper::Asserting),
        Suppress::Wrapper(Wrapper::Extras),
        Suppress::Wrapper(Wrapper::HandleTracking),
        Suppress::AssertingOperator,
        Suppress::Cranky,
    ];
    let envs: Vec<RandomEnv> = (0..1000)
        .map(|s| {
            let mut e = env_of(s);
            for v in all {
                e.suppress(v);
            }
            e
        })
        .collect();
    for (s, e) in (0..).zip(&envs) {
        assert_eq!(e.base, Base::Fs);
        assert_eq!(e.runtime, RuntimeChoice::CurrentThread);
        assert_eq!(e.isolation, Isolation::Serializable);
        assert_eq!(e.spill_quota, None);
        assert!(CAPS.contains(&e.cap), "{}", e.cap);
        assert!(e.tuning.checkpoint_commits != 1 && e.tuning.checkpoint_wal_bytes != 8192);
        assert!(e.tuning.checkpoint_interval.as_millis() != 10);
        assert!(e.tuning.gc_interval.as_millis() != 1);
        assert!(
            e.wrappers.is_empty() && !e.asserting_ops && e.cranky.is_none(),
            "{e}"
        );
        assert_eq!(e.stack(), "FaultStorage>FsStorage");
        assert_eq!(e.concurrency, env_of(s).concurrency);
    }
    let mut e = env_of(0);
    e.suppress(Suppress::Base(Base::Fs));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        e.suppress(Suppress::Base(Base::NoFlush));
    }));
    assert!(r.is_err(), "suppressing every base fails");
    assert!(env_of(5).to_string().contains("concurrency="));
}

/// rmp #109 DECISION 1262: a cap floor ([`Suppress::CapBelow`]) is never
/// undercut over 1 000 seeds, the extreme caps included (rarely is drawn
/// half the time here); a floor between the usual caps keeps those at or
/// above it, and the draw reaches each; a floor above them all gives the
/// smallest power of two at or above it, or the large cap; a floor of 0
/// changes no cap.
#[test]
fn a_cap_floor_is_never_undercut_over_1000_seeds() {
    let draw = |s: u64, floor: Option<u64>| {
        let mut e = RandomEnv::draw(s, 50, &super::env::Overrides::default(), None);
        if let Some(f) = floor {
            e.suppress(Suppress::CapBelow(f));
        }
        e
    };
    let mut seen = BTreeSet::new();
    for s in 0..1000 {
        let e = draw(s, Some(20 << 20));
        assert!(e.cap >= 20 << 20, "seed {s}: cap {}", e.cap);
        seen.insert(e.cap);
        let high = draw(s, Some(100 << 20));
        assert!(
            high.cap == 128 << 20 || high.cap == LARGE_CAP,
            "seed {s}: cap {}",
            high.cap
        );
        assert_eq!(draw(s, Some(0)).cap, draw(s, None).cap, "seed {s}");
    }
    for c in [32 << 20, 64 << 20, LARGE_CAP] {
        assert!(seen.contains(&c), "cap {c} never drawn: {seen:?}");
    }
}

/// Creates a database through the factories, commits one node under the
/// environment's isolation, closes, reopens, reads it back and closes.
fn commit_close_reopen(ctx: &mut TestContext) {
    // Its statements must succeed: the cranky accountant would refuse
    // some of their reservations.
    ctx.env().suppress(Suppress::Cranky);
    let rt = ctx.runtime();
    rt.block_on(async {
        let v = ctx.next_in(0..1_000_000i64);
        let isolation = ctx.env().isolation;
        let db = ctx.new_database().await;
        let location = db.inner.location.clone();
        let s = db.session(super::OWNER, None, None).await.unwrap();
        let tx = s
            .begin(TransactionOptions {
                isolation,
                ..TransactionOptions::default()
            })
            .await
            .unwrap();
        let mut p = Parameters::new();
        p.insert("v".to_owned(), Value::Int(v));
        tx.execute("INSERT (:T {v: $v})", p).await.unwrap();
        tx.commit().await.unwrap();
        drop(s);
        db.close().await.unwrap();
        let db = ctx.open_database(&location).await;
        let s = db.session(super::OWNER, None, None).await.unwrap();
        let mut st = s
            .execute("MATCH (n:T) RETURN n.v AS v", Parameters::new())
            .await
            .unwrap();
        assert_eq!(st.next().await.unwrap(), Some(vec![Value::Int(v)]));
        assert_eq!(st.next().await.unwrap(), None);
        drop(st);
        drop(s);
        db.close().await.unwrap();
    });
}

/// A test that creates a database, commits, closes and reopens passes
/// under 200 seeds through the factories, with every end-of-test check.
/// Each seed is one iteration, so a failure prints the seed of its own
/// iteration.
#[test]
fn a_database_commits_closes_and_reopens_under_200_seeds() {
    let mut config = Config::from_env().unwrap();
    config.iters = config.iters.max(200);
    let out = run_with(
        &Rc::new(config),
        &path("a_database_commits_closes_and_reopens_under_200_seeds"),
        &[],
        None,
        commit_close_reopen,
    );
    assert_eq!(out, Outcome::Ran);
}

/// [`MIN_CAP`] runs the create, commit, close and reopen, with and
/// without the spill quota override, under the extreme `Tuning`; so does
/// the large cap.
#[test]
fn the_extreme_caps_and_tuning_run_a_database() {
    let base = Config::from_env().unwrap();
    let extreme = super::env::EnvTuning {
        checkpoint_commits: 1,
        checkpoint_wal_bytes: 8192,
        checkpoint_interval: std::time::Duration::from_millis(10),
        gc_interval: std::time::Duration::from_millis(1),
    };
    let test = path("the_extreme_caps_and_tuning_run_a_database");
    for (cap, quota) in [(MIN_CAP, None), (MIN_CAP, Some(0)), (LARGE_CAP, Some(0))] {
        let mut config = base.clone();
        config.overrides.cap = Some(cap);
        config.overrides.tuning = Some(extreme);
        let out = run_with(&Rc::new(config), &test, &[], None, |ctx| {
            ctx.env().spill_quota = quota;
            commit_close_reopen(ctx);
        });
        assert_eq!(out, Outcome::Ran);
    }
}

lpg_test! {
    /// An engine made by the factory reopens through the storage of its
    /// first open, and both opens pass the end-of-test checks.
    fn an_engine_reopens_through_the_factories(ctx) {
        let e = ctx.new_engine();
        let location = e.core().location.clone();
        assert_eq!(e.accountant().cap(), ctx.env().cap);
        e.close().unwrap();
        let e = ctx.open_engine(&location);
        e.close().unwrap();
    }
}

// ---------------------------------------------------------------------
// rmp #101 and #102: storage stacks, crashes, the cranky accountant.
// ---------------------------------------------------------------------

/// Creates a database through the factories, commits one node, stops the
/// storage after its last call and crashes it in a seeded mode, reopens
/// through the same stack, checks the integrity and reads the node back.
fn commit_crash_reopen(ctx: &mut TestContext) {
    ctx.env().suppress(Suppress::Cranky);
    let rt = ctx.runtime();
    rt.block_on(async {
        let v = ctx.next_in(0..1_000_000i64);
        let mode = match ctx.next_in(0..3u8) {
            0 => crate::storage::fault::Crash::DropAll,
            1 => crate::storage::fault::Crash::KeepRandom {
                seed: ctx.next_in(0..u64::MAX),
            },
            _ => crate::storage::fault::Crash::Tear {
                seed: ctx.next_in(0..u64::MAX),
            },
        };
        let db = ctx.new_database().await;
        let location = db.inner.location.clone();
        let s = db.session(super::OWNER, None, None).await.unwrap();
        let mut p = Parameters::new();
        p.insert("v".to_owned(), Value::Int(v));
        drop(s.execute("INSERT (:T {v: $v})", p).await.unwrap());
        drop(s);
        let storage = ctx.life.storages[&location].clone();
        storage.crash_after(0);
        // The close fails: every call of the storage fails from now on.
        assert!(db.close().await.is_err());
        storage.crash(mode).unwrap();
        let db = ctx.open_database(&location).await;
        let report = db.check_integrity().await.unwrap();
        assert!(report.is_ok(), "{mode:?}: {:?}", report.problems);
        let s = db.session(super::OWNER, None, None).await.unwrap();
        let mut st = s
            .execute("MATCH (n:T) RETURN n.v AS v", Parameters::new())
            .await
            .unwrap();
        assert_eq!(
            st.next().await.unwrap(),
            Some(vec![Value::Int(v)]),
            "{mode:?}"
        );
        assert_eq!(st.next().await.unwrap(), None);
        drop(st);
        drop(s);
        db.close().await.unwrap();
    });
}

/// rmp #101: create, commit, crash, reopen and the integrity check pass
/// under 200 seeds with random storage stacks; the committed node
/// survives every crash mode. Both bases occur.
#[test]
fn a_database_commits_crashes_and_reopens_under_200_seeds_with_random_stacks() {
    let mut config = Config::from_env().unwrap();
    config.iters = config.iters.max(200);
    let stacks = std::cell::RefCell::new(BTreeSet::new());
    let out = run_with(
        &Rc::new(config),
        &path("a_database_commits_crashes_and_reopens_under_200_seeds_with_random_stacks"),
        &[],
        None,
        |ctx| {
            stacks.borrow_mut().insert(ctx.env().stack());
            commit_crash_reopen(ctx);
        },
    );
    assert_eq!(out, Outcome::Ran);
    let stacks = stacks.into_inner();
    assert!(
        stacks.iter().any(|s| s.ends_with(">FsStorage")),
        "{stacks:?}"
    );
    assert!(stacks.iter().any(|s| s.ends_with(">NoFlush")), "{stacks:?}");
}

/// Runs `text` with `params` as a statement of its own in `s` and reads
/// all its rows.
async fn statement(
    s: &crate::api::Session,
    text: &str,
    params: Parameters,
) -> Result<u64, crate::Error> {
    let mut st = s.execute(text, params).await?;
    let mut n = 0;
    while st.next().await?.is_some() {
        n += 1;
    }
    Ok(n)
}

/// The mixed workload of the cranky self-test: inserts, sorts,
/// aggregations, distinct, an `OPTIONAL MATCH`, a match-insert, a `SET`
/// and an explicit transaction. Every statement either succeeds or fails
/// with 51N72. Returns how many statements failed.
async fn cranky_workload(s: &crate::api::Session, ctx: &mut TestContext) -> usize {
    let allowed = |what: &str, r: Result<(), crate::Error>| match r {
        Ok(()) => 0,
        Err(e) if e.code() == "51N72" => 1,
        Err(e) => panic!("{what}: neither success nor 51N72: {} {e}", e.code()),
    };
    let mut failed = 0;
    for i in 0..ctx.at_least(10) {
        let mut p = Parameters::new();
        p.insert("k".to_owned(), Value::Int(i as i64));
        let r = statement(s, "INSERT (:P {k: $k, s: 'x'})", p)
            .await
            .map(drop);
        failed += allowed("insert", r);
    }
    for text in [
        "MATCH (n:P) RETURN n.k AS k ORDER BY k DESC",
        "MATCH (n:P) RETURN n.s AS s, count(*) AS c",
        "MATCH (n:P) RETURN DISTINCT n.s AS s",
        "MATCH (a:P), (b:P) WHERE a.k < b.k AND b.k < 3 INSERT (a)-[:R]->(b)",
        "MATCH (a:P) OPTIONAL MATCH (a)-[:R]->(b:P) RETURN a.k AS a, b.k AS b",
        "MATCH (n:P) WHERE n.k < 5 SET n.s = 'y'",
        "MATCH (n:P) RETURN n.s AS s, sum(n.k) AS t ORDER BY s",
    ] {
        failed += allowed(text, statement(s, text, Parameters::new()).await.map(drop));
    }
    let explicit = async {
        let tx = s.begin(TransactionOptions::default()).await?;
        match tx.execute("INSERT (:P {k: -1})", Parameters::new()).await {
            Ok(st) => drop(st),
            Err(e) => {
                // Dropping the handle would leave the failed transaction
                // active in the session (`api::Transaction`).
                tx.rollback().await?;
                return Err(e);
            }
        }
        tx.commit().await
    };
    failed += allowed("explicit transaction", explicit.await);
    failed
}

/// rmp #102: with the cranky accountant at rate 0.05, over 100 seeds,
/// every statement of a mixed workload either succeeds or fails with
/// 51N72; afterwards (the accountant no longer cranky) the database
/// accepts new transactions and passes the integrity check, and the
/// end-of-test checks find its accountant at zero after the close.
#[test]
fn the_cranky_accountant_fails_statements_only_with_51n72_under_100_seeds() {
    let mut config = Config::from_env().unwrap();
    config.iters = config.iters.max(100);
    config.overrides.cranky = Some(0.05);
    let failures = std::cell::Cell::new(0usize);
    let out = run_with(
        &Rc::new(config),
        &path("the_cranky_accountant_fails_statements_only_with_51n72_under_100_seeds"),
        &[],
        None,
        |ctx| {
            assert_eq!(ctx.env().cranky, Some(0.05));
            assert!(
                ctx.env().to_string().contains(" cranky=0.05"),
                "{}",
                ctx.env()
            );
            let rt = ctx.runtime();
            rt.block_on(async {
                let db = ctx.new_database().await;
                let s = db.session(super::OWNER, None, None).await.unwrap();
                failures.set(failures.get() + cranky_workload(&s, ctx).await);
                db.engine_handle().core().accountant.set_cranky(None);
                let n = statement(&s, "INSERT (:Q {v: 1})", Parameters::new()).await;
                assert_eq!(n.unwrap(), 0);
                let n = statement(&s, "MATCH (q:Q) RETURN q.v AS v", Parameters::new()).await;
                assert_eq!(n.unwrap(), 1);
                let report = db.check_integrity().await.unwrap();
                assert!(report.is_ok(), "{:?}", report.problems);
                drop(s);
                db.close().await.unwrap();
            });
        },
    );
    assert_eq!(out, Outcome::Ran);
    // The refusals did happen: a run where none failed tests nothing.
    eprintln!("CRANKY {} statements failed with 51N72", failures.get());
    assert!(failures.get() > 0, "no statement failed with 51N72");
}
