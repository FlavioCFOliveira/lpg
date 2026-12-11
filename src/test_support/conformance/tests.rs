//! The instantiations of the conformance suites (rmp #104 acceptance),
//! and the proof that the storage suite fails a broken test double.

use super::format::format_conformance;
use super::io_errors::{Workload, random_io_errors};
use super::storage::{BEHAVIOURS, BrokenStorage, Defect, storage_conformance};
use crate::ops::bulk::Format;
use crate::storage::fault::FaultStorage;
use crate::storage::{FsStorage, Storage};
use crate::sync::Arc;
use crate::test_support::storage::{
    AssertingStorage, ExtrasStorage, HandleTrackingStorage, VerboseStorage,
};
use crate::test_support::{NoFlush, TestContext, lpg_test};

storage_conformance!(fs_storage, |_: &mut TestContext| -> Arc<dyn Storage> {
    Arc::new(FsStorage)
});
storage_conformance!(no_flush, |_: &mut TestContext| -> Arc<dyn Storage> {
    Arc::new(NoFlush)
});
storage_conformance!(fault_storage, |ctx: &mut TestContext| -> Arc<dyn Storage> {
    Arc::new(FaultStorage::with_rng(
        Box::new(FsStorage),
        ctx.stream("fault"),
    ))
});
storage_conformance!(
    asserting_storage,
    |ctx: &mut TestContext| -> Arc<dyn Storage> {
        Arc::new(AssertingStorage::new(
            Box::new(FsStorage),
            ctx.life.violations.clone(),
        ))
    }
);
storage_conformance!(extras_storage, |_: &mut TestContext| -> Arc<dyn Storage> {
    Arc::new(ExtrasStorage::new(Box::new(FsStorage)))
});
storage_conformance!(
    handle_tracking_storage,
    |ctx: &mut TestContext| -> Arc<dyn Storage> {
        Arc::new(HandleTrackingStorage::new(
            Box::new(FsStorage),
            ctx.life.handles.clone(),
        ))
    }
);
storage_conformance!(verbose_storage, |_: &mut TestContext| -> Arc<dyn Storage> {
    Arc::new(VerboseStorage::new(Box::new(FsStorage)))
});
// The stack the environment draws for the framework's databases: its base
// and wrappers topped by a fault-free `FaultStorage`.
storage_conformance!(
    framework_stack,
    |ctx: &mut TestContext| -> Arc<dyn Storage> { ctx.new_storage() }
);

lpg_test! {
    /// rmp #104 acceptance: a deliberately broken test double fails the
    /// storage suite. For each defect of [`BrokenStorage`], at least one
    /// behaviour of the suite fails on it; the same behaviours pass on
    /// its base, `FsStorage` (`fs_storage` above).
    fn the_storage_suite_fails_a_broken_double(ctx) {
        let mut caught = Vec::new();
        for defect in Defect::ALL {
            let f = move |_: &mut TestContext| -> Arc<dyn Storage> { Arc::new(BrokenStorage(defect)) };
            let failing: Vec<&str> = BEHAVIOURS
                .iter()
                .filter(|(_, b)| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| b(ctx, &f))).is_err()
                })
                .map(|(name, _)| *name)
                .collect();
            assert!(!failing.is_empty(), "no behaviour detects {defect:?}");
            caught.push((defect, failing));
        }
        eprintln!("defects and the behaviours that caught them: {caught:?}");
    }
}

format_conformance!(csv, Format::Csv);
format_conformance!(json_lines, Format::JsonLines);
format_conformance!(graphml, Format::GraphMl);
format_conformance!(dump, Format::Dump);

random_io_errors!(commits_under_random_io_errors, Workload::Commits);
random_io_errors!(checkpoints_under_random_io_errors, Workload::Checkpoint);
random_io_errors!(an_index_build_under_random_io_errors, Workload::IndexBuild);
random_io_errors!(a_backup_under_random_io_errors, Workload::Backup);
random_io_errors!(an_import_under_random_io_errors, Workload::Import);
// A known open defect (rmp #104 FINDING): see `Workload::ImportGraphMl`.
random_io_errors!(group AwaitsFix; a_graphml_import_under_random_io_errors, Workload::ImportGraphMl);
