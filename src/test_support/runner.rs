//! The `lpg_test!` macro and its runner: groups, iterations, the
//! double-check of the draw digest, skips and the failure output (TS-30
//! Test framework; rmp #98).
//!
//! The runner follows randomizedtesting's `RandomizedRunner` (@ `73e83d1`,
//! Apache-2.0): a test runs `LPG_TEST_ITERS` times, iteration *i* on its
//! own seed; a disabled group skips it; a failure prints the command that
//! reproduces it, as Lucene's `RunListenerPrintReproduceInfo` and
//! `TestEnvInfo.getAdditionalFailureInfo` do (Lucene @ `3d903e3`,
//! `TestEnvInfo.java:92-146`). `LPG_TEST_DOUBLECHECK` runs each body twice
//! on one seed and compares the draw digests and the workload step logs, as
//! Turso's simulator runs a plan twice under `--doublecheck` and compares
//! the result of every interaction (Turso @ `1ce6968`,
//! `testing/simulator/runner/doublecheck.rs`, `compare_results`, MIT).

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::rc::Rc;

use super::env::Flavour;
use super::lifecycle::Skip;
use super::random::{Config, Datasets, TestContext, iteration_seed, test_seed};

/// A test group, off by default and switched on by its variable (Lucene
/// `@Nightly`, `@Monster`, `@AwaitsFix`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Group {
    /// `LPG_TEST_NIGHTLY=1`.
    Nightly,
    /// `LPG_TEST_MONSTER=1`: the scale runs.
    Monster,
    /// `LPG_TEST_AWAITSFIX=1`: the tests of known open defects.
    AwaitsFix,
    /// `LPG_TEST_DATASETS=1` or `full`: the dataset suites.
    Datasets,
}

impl Group {
    /// Its name, as `SKIPPED <group>` prints it.
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Group::Nightly => "nightly",
            Group::Monster => "monster",
            Group::AwaitsFix => "awaitsfix",
            Group::Datasets => "datasets",
        }
    }

    fn enabled(self, c: &Config) -> bool {
        match self {
            Group::Nightly => c.nightly,
            Group::Monster => c.monster,
            Group::AwaitsFix => c.awaitsfix,
            Group::Datasets => c.datasets != Datasets::Off,
        }
    }
}

/// How a test ended without failing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Every iteration ran and passed.
    Ran,
    /// It was skipped, for this reason.
    Skipped(String),
}

/// The test path of `full`, a `module_path!()` with the function name:
/// without the crate name.
fn test_path(full: &str) -> String {
    full.split_once("::")
        .map_or_else(String::new, |(_, rest)| rest.to_owned())
}

/// The configuration from the process's variables.
fn config() -> Rc<Config> {
    Rc::new(Config::from_env().unwrap_or_else(|e| panic!("{e}")))
}

/// Runs a synchronous test body: `full` is `module_path!()::name`.
pub(crate) fn run(full: &str, groups: &[Group], body: impl Fn(&mut TestContext)) {
    run_with(&config(), &test_path(full), groups, None, |ctx| body(ctx));
}

/// Runs an async test body on a runtime of flavour `flavour`, with the
/// environment's worker count.
pub(crate) fn run_async(
    full: &str,
    groups: &[Group],
    flavour: Flavour,
    body: impl AsyncFn(&mut TestContext),
) {
    run_with(&config(), &test_path(full), groups, Some(flavour), |ctx| {
        let rt = ctx.runtime();
        rt.block_on(body(ctx));
    });
}

/// Runs `once` on a fresh context for each iteration, twice under
/// `LPG_TEST_DOUBLECHECK`, with the end-of-test checks after each.
///
/// # Panics
///
/// If the body or a check fails, or the draw digests or the step logs of a
/// double-check differ.
pub(crate) fn run_with(
    config: &Rc<Config>,
    path: &str,
    groups: &[Group],
    flavour: Option<Flavour>,
    mut once: impl FnMut(&mut TestContext),
) -> Outcome {
    if let Some(g) = groups.iter().find(|g| !g.enabled(config)) {
        eprintln!("SKIPPED {}", g.name());
        return Outcome::Skipped(g.name().to_owned());
    }
    let test = config
        .test_override
        .unwrap_or_else(|| test_seed(config.root, path));
    let runs = if config.doublecheck { 2 } else { 1 };
    for i in 0..config.iters {
        let seed = iteration_seed(test, u64::from(i));
        let mut first: Option<(u64, Vec<String>)> = None;
        for _ in 0..runs {
            let mut ctx = TestContext::new(config.clone(), path, seed, flavour);
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| once(&mut ctx))) {
                let Some(skip) = payload.downcast_ref::<Skip>() else {
                    // The context is dropped while this unwinds and prints
                    // the failure output.
                    resume_unwind(payload);
                };
                eprintln!("SKIPPED {}", skip.0);
                let reason = skip.0.clone();
                ctx.finish_skipped();
                return Outcome::Skipped(reason);
            }
            let digest = ctx.digest();
            let steps = std::mem::take(&mut ctx.life.step_log);
            ctx.finish();
            if let Some((f, first_steps)) = &first {
                assert!(
                    *f == digest,
                    "LPG_TEST_DOUBLECHECK: the draw digests of two runs on seed {} differ \
                     ({f:016X}, {digest:016X}): the draws depend on more than the seed",
                    ctx.seed_text()
                );
                if let Some(i) = first_difference(first_steps, &steps) {
                    let at =
                        |log: &[String]| log.get(i).map_or("(none)", String::as_str).to_owned();
                    panic!(
                        "LPG_TEST_DOUBLECHECK: the step logs of two runs on seed {} differ at \
                         step {i}: `{}` then `{}`: the results depend on more than the seed",
                        ctx.seed_text(),
                        at(first_steps),
                        at(&steps)
                    );
                }
            }
            first = Some((digest, steps));
        }
    }
    Outcome::Ran
}

/// The index of the first step where `a` and `b` differ, `None` if they
/// are equal.
fn first_difference(a: &[String], b: &[String]) -> Option<usize> {
    (0..a.len().max(b.len())).find(|&i| a.get(i) != b.get(i))
}

/// Quotes `value` for a shell when it holds other than plain characters.
fn quote(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.,:=/+-".contains(&b));
    if plain {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

/// The reproduce line (TS-30 Failure output, item 1). A test in a module
/// `bolt` exists only with that feature, so the line names it.
#[must_use]
pub(crate) fn reproduce_line(seed: &str, shown: &[(String, String)], path: &str) -> String {
    let mut line = format!("REPRODUCE WITH: LPG_TEST_SEED={seed}");
    for (name, value) in shown {
        line.push_str(&format!(" {name}={}", quote(value)));
    }
    let feature = if path.split("::").any(|module| module == "bolt") {
        " --features bolt"
    } else {
        ""
    };
    line.push_str(&format!(
        " cargo nextest run -p lpg{feature} -- --exact {path}"
    ));
    line
}

/// The output of `program args` run in the crate's directory, trimmed, or
/// `unknown`.
fn command_output(program: &str, args: &[&str]) -> String {
    std::process::Command::new(program)
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

/// The system line (TS-30 Failure output, item 3): kernel, processors,
/// compiler and commit.
#[must_use]
pub(crate) fn system_line() -> String {
    let read = |p: &str| {
        std::fs::read_to_string(p)
            .map(|s| s.trim().to_owned())
            .unwrap_or_else(|_| "unknown".to_owned())
    };
    let cpus = std::thread::available_parallelism().map_or(0, std::num::NonZero::get);
    let rustc = command_output("rustc", &["--version"]);
    let rustc = rustc.split_whitespace().nth(1).unwrap_or("unknown");
    format!(
        "NOTE: {} {} cpus={cpus} rustc={rustc} commit={}",
        read("/proc/sys/kernel/ostype"),
        read("/proc/sys/kernel/osrelease"),
        command_output("git", &["rev-parse", "--short", "HEAD"])
    )
}

/// Prints the failure output of `ctx` (TS-30 Failure output): the
/// reproduce line, `NOTE: env`, the system line, and when present the
/// workload step log and the failing `shuttle` schedule. The reproduce
/// line carries the lab variable `persistent_dir` used, if it ran.
pub(crate) fn print_failure(ctx: &mut TestContext) {
    let mut shown = ctx.config.shown.clone();
    if let Some((var, dir)) = &ctx.life.lab {
        shown.push(((*var).to_owned(), dir.display().to_string()));
    }
    eprintln!("{}", reproduce_line(&ctx.seed_text(), &shown, &ctx.path));
    let env = ctx.env().to_string();
    eprintln!("NOTE: env {env}");
    eprintln!("{}", system_line());
    if !ctx.life.step_log.is_empty() {
        eprintln!(
            "NOTE: workload step log ({} steps):",
            ctx.life.step_log.len()
        );
        for line in &ctx.life.step_log {
            eprintln!("NOTE:   {line}");
        }
    }
    if let Some(schedule) = &ctx.life.schedule {
        eprintln!("NOTE: failing shuttle schedule (shuttle::replay): {schedule}");
    }
}

/// Declares a test that receives `&mut TestContext` (TS-30 `lpg_test!`).
///
/// A synchronous body expands to one `#[test]`; an `async fn` body to a
/// module of two tests, `current_thread` and `multi_thread`, one per tokio
/// flavour. An optional `group G1, G2;` line names the groups
/// ([`Group`]) that must be enabled; otherwise the test prints
/// `SKIPPED <group>` and passes.
///
/// ```ignore
/// lpg_test! {
///     /// What the test proves.
///     fn draws_are_seeded(ctx) {
///         let n = ctx.at_least(10);
///         assert!(n >= 10);
///     }
/// }
/// lpg_test! {
///     group Nightly;
///     async fn a_database_reopens(ctx) {
///         let db = ctx.new_database().await;
///         db.close().await.unwrap();
///     }
/// }
/// ```
macro_rules! lpg_test {
    (
        $(#[$meta:meta])*
        $(group $($group:ident),+ ;)?
        fn $name:ident($ctx:ident) $body:block
    ) => {
        $(#[$meta])*
        #[test]
        fn $name() {
            $crate::test_support::runner::run(
                concat!(module_path!(), "::", stringify!($name)),
                &[$($($crate::test_support::runner::Group::$group),+)?],
                |$ctx: &mut $crate::test_support::TestContext| $body,
            );
        }
    };
    (
        $(#[$meta:meta])*
        $(group $($group:ident),+ ;)?
        async fn $name:ident($ctx:ident) $body:block
    ) => {
        $(#[$meta])*
        mod $name {
            #[allow(unused_imports)]
            use super::*;

            #[test]
            fn current_thread() {
                $crate::test_support::runner::run_async(
                    concat!(module_path!(), "::current_thread"),
                    &[$($($crate::test_support::runner::Group::$group),+)?],
                    $crate::test_support::env::Flavour::CurrentThread,
                    async |$ctx: &mut $crate::test_support::TestContext| $body,
                );
            }

            #[test]
            fn multi_thread() {
                $crate::test_support::runner::run_async(
                    concat!(module_path!(), "::multi_thread"),
                    &[$($($crate::test_support::runner::Group::$group),+)?],
                    $crate::test_support::env::Flavour::MultiThread,
                    async |$ctx: &mut $crate::test_support::TestContext| $body,
                );
            }
        }
    };
}
pub(crate) use lpg_test;
