//! Tests of the workload driver and the check on close (rmp #105), and of
//! the concurrent harness (rmp #106).

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use super::concurrent::{ConcurrentWorkload, ElleBatch};
use super::env::Suppress;
use super::lifecycle::payload_text;
use super::random::Config;
use super::runner::{Outcome, run_with};
use super::workload::{Plant, RandomGraphWorkload, Report, StepClass};
use super::{TestContext, lpg_test};
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::storage::fault::Crash;
use crate::tx::Isolation;
use crate::types::Value;

/// The libtest path of a test of this module.
fn path(name: &str) -> String {
    format!("test_support::workload_tests::{name}")
}

/// Runs `body` on `n` seeds, or `LPG_TEST_ITERS` if more, each seed an
/// iteration with the end-of-test checks after it.
fn seeds(name: &str, n: u32, mut body: impl FnMut(&mut TestContext)) {
    let mut config = Config::from_env().unwrap();
    config.iters = config.iters.max(n);
    let out = run_with(&Rc::new(config), &path(name), &[], None, |ctx| body(ctx));
    assert_eq!(out, Outcome::Ran);
}

/// Steps of a workload run (rmp #105 acceptance).
const STEPS: usize = 200;

/// Seeds of each of the five workload tests, times `LPG_TEST_MULTIPLIER`:
/// 50 seeds per run of the suite, about 0.6 s each. The rmp #105
/// acceptance of 500 seeds is a run with `LPG_TEST_ITERS=100`; each run
/// of the suite draws new seeds (TS-30 Seed chain).
const WORKLOAD_SEEDS: u32 = 10;

fn add(total: &mut Report, r: &Report) {
    for (c, n) in &r.classes {
        *total.classes.entry(*c).or_default() += n;
    }
    total.committed += r.committed;
    total.rolled_back += r.rolled_back;
    total.aborted += r.aborted;
    total.errors += r.errors;
    total.created += r.created;
    total.dropped += r.dropped;
    total.migrations += r.migrations;
    total.switched += r.switched;
}

/// [`WORKLOAD_SEEDS`] seeds of a [`STEPS`]-step workload pass with random
/// environments and storage stacks, and every step class and outcome
/// occurs over them.
fn workload_seeds(name: &str) {
    let total = RefCell::new(Report::default());
    let stacks = RefCell::new(std::collections::BTreeSet::new());
    let n = WORKLOAD_SEEDS * Config::from_env().unwrap().multiplier;
    seeds(name, n, |ctx| {
        let r = RandomGraphWorkload {
            steps: STEPS,
            plant: None,
            bolt_values: false,
        }
        .run(ctx);
        stacks.borrow_mut().insert(ctx.env().stack());
        add(&mut total.borrow_mut(), &r);
    });
    let total = total.into_inner();
    eprintln!("WORKLOAD {name}: {total:?}; stacks {:?}", stacks.borrow());
    for c in [
        StepClass::Statement,
        StepClass::Transaction,
        StepClass::Schema,
        StepClass::Import,
        StepClass::Checkpoint,
        StepClass::Reopen,
        StepClass::Backup,
    ] {
        assert!(
            total.classes.get(&c).copied().unwrap_or(0) > 0,
            "no {c:?} step: {total:?}"
        );
    }
    for (what, n) in [
        ("committed transaction", total.committed),
        ("rolled-back transaction", total.rolled_back),
        ("transaction aborted by its failed statement", total.aborted),
        ("intended error", total.errors),
        ("created index or constraint", total.created),
        ("dropped index or constraint", total.dropped),
        ("migration", total.migrations),
        ("run going on with a restored backup", total.switched),
    ] {
        assert!(n > 0, "no {what}: {total:?}");
    }
}

#[test]
fn the_workload_passes_its_seeds_of_200_steps_part_1() {
    workload_seeds("the_workload_passes_its_seeds_of_200_steps_part_1");
}

#[test]
fn the_workload_passes_its_seeds_of_200_steps_part_2() {
    workload_seeds("the_workload_passes_its_seeds_of_200_steps_part_2");
}

#[test]
fn the_workload_passes_its_seeds_of_200_steps_part_3() {
    workload_seeds("the_workload_passes_its_seeds_of_200_steps_part_3");
}

#[test]
fn the_workload_passes_its_seeds_of_200_steps_part_4() {
    workload_seeds("the_workload_passes_its_seeds_of_200_steps_part_4");
}

#[test]
fn the_workload_passes_its_seeds_of_200_steps_part_5() {
    workload_seeds("the_workload_passes_its_seeds_of_200_steps_part_5");
}

/// Two runs on one seed write the same step log and draw the same digest.
#[test]
fn the_same_seed_gives_the_same_step_log_and_draw_digest() {
    let name = "the_same_seed_gives_the_same_step_log_and_draw_digest";
    let mut config = Config::from_env().unwrap();
    config.iters = 1;
    let config = Rc::new(config);
    let seen = RefCell::new(Vec::new());
    for _ in 0..2 {
        let out = run_with(&config, &path(name), &[], None, |ctx| {
            RandomGraphWorkload {
                steps: STEPS,
                plant: None,
                bolt_values: false,
            }
            .run(ctx);
            seen.borrow_mut()
                .push((ctx.life.step_log.clone(), ctx.digest(), ctx.seed_text()));
        });
        assert_eq!(out, Outcome::Ran);
    }
    let seen = seen.into_inner();
    assert_eq!(seen[0].0.len(), STEPS);
    assert_eq!(seen[0].2, seen[1].2);
    assert_eq!(seen[0].1, seen[1].1, "draw digests of seed {}", seen[0].2);
    for (i, (a, b)) in seen[0].0.iter().zip(&seen[1].0).enumerate() {
        assert_eq!(a, b, "step {i} of seed {}", seen[0].2);
    }
}

/// The planted defect that drops one property write of a commit
/// ([`Plant::DropPropertyWrite`]) is caught by the model oracle on every
/// one of 20 seeds. A dropped write in a transaction that rolls back is
/// invisible, so the workload plants it again; 1 000 steps make a run
/// without a committed dropped write practically impossible.
#[test]
fn a_dropped_property_write_is_caught_by_the_model_oracle() {
    let caught = Cell::new(0u32);
    seeds(
        "a_dropped_property_write_is_caught_by_the_model_oracle",
        20,
        |ctx| {
            let r = catch_unwind(AssertUnwindSafe(|| {
                RandomGraphWorkload {
                    steps: 1000,
                    plant: Some(Plant::DropPropertyWrite),
                    bolt_values: false,
                }
                .run(ctx)
            }));
            let Err(payload) = r else {
                panic!(
                    "seed {}: the dropped property write was not caught",
                    ctx.seed_text()
                );
            };
            let m = payload_text(&*payload);
            assert!(
                m.contains("differs from the model") || m.contains("the model says"),
                "seed {}: not a model-oracle failure: {m}",
                ctx.seed_text()
            );
            caught.set(caught.get() + 1);
        },
    );
    assert!(caught.get() >= 20);
}

/// Commits nodes with a 256 KiB property until acknowledged commits are
/// in a new WAL segment, with the planted defect that skips the WAL's `sync_dir`
/// ([`crate::storage::wal::TestPoints::skip_sync_dir`]), and drops the
/// engine (a crash of the process, FR-DB-009): the commits of the new
/// segment are acknowledged, and only its name is not durable. The
/// automatic checkpoints are kept away so the commits stay in the WAL.
fn skipped_sync_dir(ctx: &mut TestContext) {
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    let t = ctx.env().tuning;
    ctx.env().tuning = super::env::EnvTuning {
        checkpoint_commits: u64::MAX,
        checkpoint_wal_bytes: u64::MAX,
        checkpoint_interval: std::time::Duration::from_secs(3600),
        ..t
    };
    ctx.life.close_crash = Some(Crash::DropAll);
    let e = ctx.new_engine();
    e.core()
        .wal
        .points
        .skip_sync_dir
        .store(true, crate::sync::atomic::Ordering::SeqCst);
    let before = e.core().wal.segment_lsns().len();
    let (label, k) = (
        e.token(TokenKind::Label, "S").unwrap(),
        e.token(TokenKind::PropertyKey, "p").unwrap(),
    );
    let big = Value::String("x".repeat(256 << 10).into());
    let mut commits = 0;
    // Until a new segment exists and acknowledged commits are in it (a
    // segment may be created ahead of the WAL's end).
    let in_new_segment = |e: &crate::storage::engine::Engine| {
        let segs = e.core().wal.segment_lsns();
        segs.len() > before
            && segs
                .iter()
                .max()
                .is_some_and(|&start| e.core().wal.durable_lsn() > start)
    };
    while !in_new_segment(&e) {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        tx.create_node(&g, &[label], &[(k, big.clone())]).unwrap();
        tx.commit().unwrap();
        commits += 1;
        assert!(commits < 200, "no new WAL segment after {commits} commits");
    }
    // A few commits land in the new segment.
    for _ in 0..4 {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        tx.create_node(&g, &[label], &[(k, Value::Int(1))]).unwrap();
        tx.commit().unwrap();
    }
    drop(e);
}

/// rmp #105: the planted defect that skips the WAL's `sync_dir` is caught
/// by the check on close, on every one of 5 seeds.
#[test]
fn a_skipped_sync_dir_is_caught_by_the_check_on_close() {
    seeds(
        "a_skipped_sync_dir_is_caught_by_the_check_on_close",
        5,
        |ctx| {
            skipped_sync_dir(ctx);
            let failures = ctx.check_on_close();
            eprintln!("CHECK ON CLOSE seed {}: {failures:?}", ctx.seed_text());
            assert!(
                failures
                    .iter()
                    .any(|f| f.contains("after the crash DropAll")),
                "seed {}: the check on close missed the skipped sync_dir: {failures:?}",
                ctx.seed_text()
            );
        },
    );
}

/// rmp #105: the check on close runs at the end of every test that opened
/// a framework database, without the test asking for it: the same planted
/// defect, without a call of `check_on_close`, fails the test with the
/// check's message.
#[test]
fn the_check_on_close_runs_for_every_framework_database_without_being_asked() {
    let name = "the_check_on_close_runs_for_every_framework_database_without_being_asked";
    let config = Rc::new(Config::from_env().unwrap());
    let r = catch_unwind(AssertUnwindSafe(|| {
        run_with(&config, &path(name), &[], None, skipped_sync_dir)
    }));
    let Err(payload) = r else {
        panic!("the test passed: the check on close did not run");
    };
    let m = payload_text(&*payload);
    assert!(m.contains("the check on close failed"), "{m}");
}

/// The concurrent workload of the environment for the tests below.
fn concurrent_of(ctx: &mut TestContext) -> ConcurrentWorkload {
    // Only the injected defects may fail a commit: no refused
    // reservation, and no cap below what the import's graph needs.
    ctx.env()
        .suppress(Suppress::Cranky)
        .suppress(Suppress::ExtremeCap);
    let txs = ctx.at_least(8);
    ConcurrentWorkload::of_env(ctx.env(), txs, 4)
}

/// Seeds of the default-build harness test (rmp #106 acceptance).
const CONCURRENT_SEEDS: u32 = 100;

/// rmp #106: 100 seeds of the concurrent harness pass, with the Elle
/// check of their list-append and rw-register histories, one `elle-cli`
/// run per model and isolation for all seeds.
#[test]
fn the_concurrent_harness_passes_100_seeds() {
    let batch = RefCell::new(ElleBatch::default());
    let isolations = RefCell::new(std::collections::BTreeSet::new());
    seeds(
        "the_concurrent_harness_passes_100_seeds",
        CONCURRENT_SEEDS,
        |ctx| {
            let w = concurrent_of(ctx);
            let r = w.run(ctx);
            isolations.borrow_mut().insert(format!("{:?}", w.isolation));
            batch
                .borrow_mut()
                .add(&r, w.keys, w.writers + w.readers, &ctx.seed_text());
        },
    );
    eprintln!("CONCURRENT isolations {:?}", isolations.borrow());
    batch.into_inner().check("concurrent-harness");
}

lpg_test! {
    /// One run of the concurrent harness with its Elle check: the test of
    /// the stress profile, which runs it as 16 copies, each with its own
    /// `LPG_TEST_SEED` (`.config/stress-copies.sh`).
    fn the_concurrent_harness_passes_one_run_with_its_elle_check(ctx) {
        let w = concurrent_of(ctx);
        let r = w.run(ctx);
        let mut batch = ElleBatch::default();
        batch.add(&r, w.keys, w.writers + w.readers, &ctx.seed_text());
        batch.check("concurrent-harness-one");
    }
}

/// rmp #396: the histories Elle has no verdict on are left out of a batch,
/// and those with a dependency, or with a value of an aborted transaction,
/// are not. Elle was asked about each of these but the last two.
#[test]
fn only_a_history_without_dependencies_is_left_out_of_an_elle_batch() {
    use crate::test_support::history::{Event, History, Op};
    let append = |key, value| Op::Append { key, value };
    let read = |key, seen: &[i64]| Op::ReadList {
        key,
        result: Some(seen.to_vec()),
    };
    let get = |key, seen| Op::Read {
        key,
        result: Some(seen),
    };
    let set = |key, value| Op::Write { key, value };
    let (ok, fail) = (Event::Ok, Event::Fail);
    for (txs, tells) in [
        // Only writers that rolled back; a write that no one reads.
        (
            vec![(fail, vec![append(0, 1)]), (ok, vec![read(0, &[])])],
            false,
        ),
        (
            vec![(ok, vec![append(0, 1)]), (ok, vec![read(1, &[])])],
            false,
        ),
        (
            vec![(fail, vec![set(0, 1)]), (ok, vec![get(0, None)])],
            false,
        ),
        (vec![(ok, vec![set(0, 1)]), (ok, vec![get(1, None)])], false),
        // A dependency.
        (
            vec![(ok, vec![read(0, &[])]), (ok, vec![append(0, 1)])],
            true,
        ),
        (
            vec![(ok, vec![append(0, 1)]), (ok, vec![read(0, &[1])])],
            true,
        ),
        (vec![(ok, vec![get(0, None)]), (ok, vec![set(0, 1)])], true),
        // A value of an aborted transaction (G1a).
        (
            vec![(fail, vec![append(0, 1)]), (ok, vec![read(0, &[1])])],
            true,
        ),
        (
            vec![(fail, vec![set(0, 1)]), (ok, vec![get(0, Some(1))])],
            true,
        ),
        // A transaction that sees its own write only.
        (vec![(ok, vec![append(0, 1), read(0, &[1])])], false),
        (vec![(ok, vec![set(0, 1), get(0, Some(1))])], false),
    ] {
        let h = History::default();
        for (process, (end, ops)) in txs.iter().enumerate() {
            h.record(Event::Invoke, process, ops.clone());
            h.record(*end, process, ops.clone());
        }
        assert_eq!(super::concurrent::tells(&h), tells, "{txs:?}");
    }
}

/// rmp #106: with the planted lost-update defect (the write-write rule
/// off) under snapshot isolation, four writers appending to one list
/// lose updates: on each of 5 seeds Elle finds the list-append history
/// invalid, and the model replayed in commit order catches it too.
#[test]
fn a_planted_lost_update_is_caught_by_the_elle_check() {
    seeds(
        "a_planted_lost_update_is_caught_by_the_elle_check",
        5,
        |ctx| {
            ctx.env()
                .suppress(Suppress::Cranky)
                .suppress(Suppress::ExtremeCap);
            let w = ConcurrentWorkload {
                writers: 4,
                readers: 1,
                txs: 25,
                keys: 2,
                isolation: Isolation::Snapshot,
                lost_update: true,
            };
            let (r, checked) = w.run_checked(ctx);
            let err = checked.expect_err("the replay in commit order missed the lost updates");
            assert!(err.contains("replayed in commit order"), "{err}");
            let mut batch = ElleBatch::default();
            batch.add(&r, w.keys, w.writers + w.readers, &ctx.seed_text());
            let verdicts = batch.anomalies("lost-update");
            let list = verdicts
                .iter()
                .find(|v| v.0.starts_with("list-append"))
                .expect("a list-append history");
            assert!(
                !list.1,
                "seed {}: Elle found the history valid: {verdicts:?}",
                ctx.seed_text()
            );
            assert!(
                list.2.iter().any(|a| a == "lost-update"),
                "seed {}: Elle did not name the lost update: {:?}",
                ctx.seed_text(),
                list.2
            );
            eprintln!(
                "LOST UPDATE seed {}: Elle {} valid={} anomalies={:?}\n{}",
                ctx.seed_text(),
                list.0,
                list.1,
                list.2,
                list.3.chars().take(600).collect::<String>()
            );
        },
    );
}

/// rmp #106: under `--cfg shuttle` the harness passes 1 000 random
/// schedules seeded from the context.
#[cfg(all(shuttle, not(loom)))]
#[test]
fn shuttle_the_concurrent_harness_passes_1000_schedules() {
    let config = Rc::new(Config::from_env().unwrap());
    let name = "shuttle_the_concurrent_harness_passes_1000_schedules";
    let out = run_with(&config, &path(name), &[], None, |ctx| {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        let env = ctx.env().clone();
        let w = ConcurrentWorkload {
            writers: env.writers.min(3),
            readers: env.readers.min(2),
            txs: 2,
            keys: 3,
            isolation: env.isolation,
            lost_update: false,
        };
        match super::concurrent::run_shuttle(ctx, w, 1000) {
            super::concurrent::ShuttleOutcome::Passed => {}
            super::concurrent::ShuttleOutcome::Failed {
                message,
                schedule,
                replayed,
            } => panic!("{message}\nschedule: {schedule}\nreplay: {replayed}"),
        }
    });
    assert_eq!(out, Outcome::Ran);
}

/// rmp #106: under `--cfg shuttle` the planted lost-update defect fails a
/// schedule, and the replay of that schedule fails with the same message.
#[cfg(all(shuttle, not(loom)))]
#[test]
fn shuttle_a_planted_lost_update_fails_and_its_schedule_replays_to_the_same_failure() {
    let config = Rc::new(Config::from_env().unwrap());
    let name = "shuttle_a_planted_lost_update_fails_and_its_schedule_replays_to_the_same_failure";
    let out = run_with(&config, &path(name), &[], None, |ctx| {
        ctx.env()
            .suppress(Suppress::Cranky)
            .suppress(Suppress::ExtremeCap);
        let w = ConcurrentWorkload {
            writers: 2,
            readers: 0,
            txs: 2,
            keys: 1,
            isolation: Isolation::Snapshot,
            lost_update: true,
        };
        match super::concurrent::run_shuttle(ctx, w, 1000) {
            super::concurrent::ShuttleOutcome::Passed => {
                panic!("no schedule of 1 000 lost an update")
            }
            super::concurrent::ShuttleOutcome::Failed {
                message,
                schedule,
                replayed,
            } => {
                eprintln!("SHUTTLE failing schedule {schedule}");
                assert!(message.contains("replayed in commit order"), "{message}");
                assert_eq!(message, replayed, "the replay of {schedule}");
                ctx.life.schedule = None;
            }
        }
    });
    assert_eq!(out, Outcome::Ran);
}
