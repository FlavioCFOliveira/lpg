//! Metrics (TS-24, FR-OBS-001).
//!
//! Each database handle reports its metrics to one [`MetricsSink`] that the
//! application supplies. Metric names are `&'static str` constants grouped by
//! the FR-OBS-001 categories in [`names`]. They reuse the Neo4j metric names
//! (Neo4j Operations Manual, "Metrics reference") without Neo4j's
//! `<prefix>.database.<db>.` part, because the sink belongs to one database.
//! The kind and unit of each metric are this crate's and are stated on its
//! constant.

#[cfg(any(test, feature = "bench"))]
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "the bench feature uses its counter path only")
)]
pub(crate) mod recording;

/// Receives the metrics of one database. Calls may come from any thread.
///
/// Values are integers; each name's unit is stated on its constant.
///
/// A call must not panic: a panic in one of the database's background
/// threads makes the database unusable until it is reopened (TS-02).
///
/// A call must not block, and should return within microseconds: hand slow
/// work to a thread of the application. The database calls the sink as it
/// works, on whichever thread does the work, so a call that blocks holds up
/// that thread; it may be the thread that drops a stream or a session. A
/// change of a gauge that comes while another thread sets that gauge may be
/// left out, but the gauge's last value is always sent.
pub trait MetricsSink: Send + Sync {
    /// Adds `delta` to the counter `name`.
    fn counter(&self, name: &'static str, delta: u64);

    /// Sets the gauge `name` to `value`.
    fn gauge(&self, name: &'static str, value: u64);

    /// Records one sample `value` in the histogram `name`.
    fn histogram(&self, name: &'static str, value: u64);
}

/// Metric names, one module per FR-OBS-001 category.
pub mod names {
    /// Transactions.
    pub mod transactions {
        /// Counter: transactions started.
        pub const STARTED: &str = "transaction.started";
        /// Counter: user transactions committed, read-only ones included.
        /// Internal commits (tokens, index builds, bulk installs) are not
        /// counted.
        pub const COMMITTED: &str = "transaction.committed";
        /// Counter: transactions rolled back. A commit whose outcome is unknown
        /// (GQLSTATUS 08007) counts neither here nor in `transaction.committed`.
        pub const ROLLBACKS: &str = "transaction.rollbacks";
        /// Counter: storage commits that returned an error, internal ones
        /// included (TS-16). Most were undone; one whose outcome is unknown
        /// (GQLSTATUS 08007) may be stored. lpg name.
        pub const FAILED_COMMITS: &str = "transaction.failed_commits";
        /// Counter: garbage-collection passes of the background thread that
        /// failed (TS-14); each also emits a `tracing` event of target
        /// `lpg::background`. lpg name.
        pub const GC_FAILURES: &str = "transaction.gc_failures";
        /// Histogram: latency of one committed user transaction's storage
        /// commit, from its call to its return, in nanoseconds; one sample
        /// per `transaction.committed`, read-only transactions included.
        /// Internal commits (tokens, index builds, bulk installs) are not
        /// recorded. lpg name.
        pub const COMMIT_LATENCY: &str = "transaction.commit_latency";
        /// Gauge: the age of the oldest snapshot a transaction holds, in
        /// commits: how many commits were made since it was taken; 0 when
        /// no open transaction is behind. While it grows, every version
        /// those commits replaced stays in the data file: find the
        /// transaction with
        /// [`Session::list_transactions`](crate::api::Session::list_transactions),
        /// the one with the longest elapsed time, and end it with
        /// [`Session::terminate_transaction`](crate::api::Session::terminate_transaction),
        /// or set a time limit
        /// ([`Limits::time`](crate::api::Limits::time)). Set after commits
        /// and at least every 30 seconds.
        ///
        /// lpg name: Neo4j has no such metric. PostgreSQL shows the same
        /// value as `age(backend_xmin)` of `pg_stat_activity`, the number
        /// of transactions since the oldest one a session's snapshot must
        /// see.
        pub const OLDEST_SNAPSHOT_AGE: &str = "transaction.oldest_snapshot_age";
        /// Gauge: the old versions and dropped trees that garbage
        /// collection keeps for the oldest snapshot; 0 when no open
        /// transaction is behind. Counted at most every 30 seconds. lpg
        /// name; PostgreSQL's `n_dead_tup` of `pg_stat_all_tables` counts
        /// the dead rows not yet removed.
        pub const VERSIONS_KEPT: &str = "transaction.versions_kept";
    }

    /// Transaction log (WAL).
    pub mod transaction_log {
        /// Counter: bytes appended to the log.
        pub const APPENDED_BYTES: &str = "log.appended_bytes";
        /// Counter: log flushes (`sync_data` calls on the log).
        pub const FLUSHES: &str = "log.flushes";
        /// Counter: groups written (TS-09). lpg name.
        pub const GROUPS: &str = "log.groups";
        /// Counter: frames written. lpg name.
        pub const FRAMES: &str = "log.frames";
        /// Histogram: commits per group written.
        pub const APPEND_BATCH_SIZE: &str = "log.append_batch_size";
        /// Counter: segments created. lpg name.
        pub const SEGMENTS_CREATED: &str = "log.segments_created";
        /// Gauge: bytes of all WAL segments. lpg name.
        pub const SIZE: &str = "log.size";
    }

    /// Checkpointing.
    pub mod checkpointing {
        /// Counter: checkpoints completed.
        pub const EVENTS: &str = "check_point.events";
        /// Counter: checkpoints of the background thread that failed; each
        /// also emits a `tracing` event of target `lpg::background`. lpg
        /// name.
        pub const FAILURES: &str = "check_point.failures";
        /// Histogram: duration of one checkpoint, in nanoseconds.
        pub const DURATION: &str = "check_point.duration";
        /// Counter: bytes written by checkpoints.
        pub const FLUSHED_BYTES: &str = "check_point.flushed_bytes";
        /// Counter: pages written by checkpoints. lpg name.
        pub const PAGES_WRITTEN: &str = "check_point.pages_written";
        /// Counter: WAL segments renamed for reuse by checkpoints. lpg name.
        pub const SEGMENTS_RECYCLED: &str = "check_point.segments_recycled";
        /// Counter: WAL segments removed by checkpoints. lpg name.
        pub const SEGMENTS_REMOVED: &str = "check_point.segments_removed";
        /// Counter: opens that found one invalid `CONTROL` slot and used the
        /// other (TS-05; FR-REC-003 exception). The next `CONTROL` write
        /// repairs the slot.
        pub const CONTROL_SLOT_INVALID: &str = "check_point.control_slot_invalid";
    }

    /// Cache (buffer pool).
    pub mod cache {
        /// Counter: page requests served from the pool.
        pub const HITS: &str = "page_cache.hits";
        /// Counter: page requests that read the page from storage.
        pub const PAGE_FAULTS: &str = "page_cache.page_faults";
        /// Counter: frames evicted, a bulk read's reuse of its own ring
        /// frames left out ([`RING_REUSES`]).
        pub const EVICTIONS: &str = "page_cache.evictions";
        /// Counter: frames of a bulk read's ring reused for its next page
        /// (TS-08 Ring), counted apart from [`EVICTIONS`] as PostgreSQL's
        /// `pg_stat_io` counts `reuses` apart from `evictions` (rmp #229).
        /// lpg name.
        pub const RING_REUSES: &str = "page_cache.ring_reuses";
        /// Counter: frames evicted whose page served no hit (no request
        /// counted in [`HITS`]) of a statement other than the one that
        /// loaded it: pages read by one statement only, such as by a scan
        /// larger than the pool (TS-08 Reuse accounting). Each eviction
        /// counts in exactly one of this and [`EVICTED_REUSED`]. lpg name.
        pub const EVICTED_UNUSED: &str = "page_cache.evicted_unused";
        /// Counter: frames evicted whose page served a hit of a statement
        /// other than the one that loaded it, or a hit outside any
        /// statement. lpg name.
        pub const EVICTED_REUSED: &str = "page_cache.evicted_reused";
        /// Counter: hits served by a page to the statement that loaded it,
        /// before any other statement's hit (TS-08 Reuse accounting).
        /// Published with [`HITS`]. lpg name.
        pub const REREADS_SAME_STATEMENT: &str = "page_cache.rereads_same_statement";
        /// Counter: dirty pages written to storage.
        pub const FLUSHES: &str = "page_cache.flushes";
        /// Gauge: bytes reserved from the database's memory accountant, by
        /// the pool and every other user (TS-08).
        pub const ACCOUNTED_BYTES: &str = "page_cache.accounted_bytes";
    }

    /// The plan cache (TS-20 Plan cache; rmp #220). lpg names.
    pub mod plan_cache {
        /// Counter: statements whose compiled plan was reused (TS-20 Plan
        /// cache).
        pub const HITS: &str = "query.plan_cache.hits";
        /// Counter: statements compiled because the plan cache held no
        /// usable plan for them.
        pub const MISSES: &str = "query.plan_cache.misses";
    }

    /// Graph algorithms (TS-24 Metrics, TS-25 Phases; rmp #196). One
    /// sample of each per algorithm run that completes the phase, in a
    /// `CALL` or through the bench API. lpg names.
    pub mod algorithms {
        /// Histogram: duration of a run's projection phase (configuration
        /// and projection build), in nanoseconds.
        pub const PROJECTION_DURATION: &str = "algorithm.projection.duration";
        /// Histogram: the most bytes the transaction held during a run's
        /// projection phase above what it held when the phase started, in
        /// bytes.
        pub const PROJECTION_PEAK_BYTES: &str = "algorithm.projection.peak_bytes";
        /// Histogram: duration of a run's compute phase (the entry's
        /// computation on the built projection), in nanoseconds.
        pub const COMPUTE_DURATION: &str = "algorithm.compute.duration";
        /// Histogram: the most bytes the transaction held during a run's
        /// compute phase above what it held when the phase started, in
        /// bytes.
        pub const COMPUTE_PEAK_BYTES: &str = "algorithm.compute.peak_bytes";
    }

    /// Query execution (TS-24 Metrics; rmp #51). Emitted by the API when a
    /// statement ends.
    pub mod query_execution {
        /// Counter: statements that succeeded.
        pub const SUCCESS: &str = "db.query.execution.success";
        /// Counter: statements that failed.
        pub const FAILURE: &str = "db.query.execution.failure";
        /// Histogram: latency of one successful statement, from the request
        /// to its last row, in milliseconds.
        pub const LATENCY_MILLIS: &str = "db.query.execution.latency.millis";
    }

    /// The Bolt server endpoint (TS-22; rmp #512). Emitted to the sink of
    /// the endpoint's database, only with the Cargo feature `bolt`.
    pub mod bolt {
        /// Counter: connections given to the endpoint.
        pub const CONNECTIONS_OPENED: &str = "bolt.connections_opened";
        /// Counter: connections that ended, for any reason.
        pub const CONNECTIONS_CLOSED: &str = "bolt.connections_closed";
        /// Gauge: connections with a request at work.
        pub const CONNECTIONS_RUNNING: &str = "bolt.connections_running";
        /// Gauge: connections without a request at work, those before
        /// authentication included.
        pub const CONNECTIONS_IDLE: &str = "bolt.connections_idle";
        /// Counter: messages received.
        pub const MESSAGES_RECEIVED: &str = "bolt.messages_received";
        /// Counter: messages whose processing began.
        pub const MESSAGES_STARTED: &str = "bolt.messages_started";
        /// Counter: messages answered with `SUCCESS` or `IGNORED`.
        pub const MESSAGES_DONE: &str = "bolt.messages_done";
        /// Counter: messages answered with `FAILURE`.
        pub const MESSAGES_FAILED: &str = "bolt.messages_failed";
        /// Counter: milliseconds that messages waited for the ones before
        /// them.
        pub const ACCUMULATED_QUEUE_TIME: &str = "bolt.accumulated_queue_time";
        /// Counter: milliseconds spent on messages.
        pub const ACCUMULATED_PROCESSING_TIME: &str = "bolt.accumulated_processing_time";
    }

    /// Data counts (TS-24 Metrics; rmp #51). Gauges set by
    /// `Database::check_integrity`, which counts every element: the
    /// statistics hold no total count (TS-17).
    pub mod data_counts {
        /// Gauge: nodes in every graph of the database.
        pub const NODE: &str = "neo4j.count.node";
        /// Gauge: edges in every graph of the database.
        pub const RELATIONSHIP: &str = "neo4j.count.relationship";
        /// Gauge: edge-type tokens.
        pub const RELATIONSHIP_TYPES: &str = "neo4j.count.relationship_types";
    }

    /// Indexes (TS-24 Metrics; rmp #51): `index.<kind>.queried` when a
    /// statement's operator reads an index, `index.<kind>.populated` when
    /// an index becomes ONLINE. `<kind>` is Neo4j's `lookup`, `range` or
    /// `point`, or lpg's `single_property` or `composite`.
    pub mod indexes {
        /// Counter: label lookup index reads.
        pub const LOOKUP_QUERIED: &str = "index.lookup.queried";
        /// Counter: range scans of a single-property range index.
        pub const RANGE_QUERIED: &str = "index.range.queried";
        /// Counter: point index reads.
        pub const POINT_QUERIED: &str = "index.point.queried";
        /// Counter: equality seeks of a single-property range index.
        pub const SINGLE_PROPERTY_QUERIED: &str = "index.single_property.queried";
        /// Counter: equality seeks of a composite range index.
        pub const COMPOSITE_QUERIED: &str = "index.composite.queried";
        /// Counter: label lookup indexes populated.
        pub const LOOKUP_POPULATED: &str = "index.lookup.populated";
        /// Counter: single-property range indexes populated.
        pub const RANGE_POPULATED: &str = "index.range.populated";
        /// Counter: point indexes populated.
        pub const POINT_POPULATED: &str = "index.point.populated";
        /// Counter: composite range indexes populated.
        pub const COMPOSITE_POPULATED: &str = "index.composite.populated";
    }

    /// Store size.
    pub mod store_size {
        /// Gauge: bytes of all files of the database.
        pub const FULL: &str = "store.size.full";
        /// Gauge: bytes of the data file.
        pub const DATABASE: &str = "store.size.database";
        /// Gauge: bytes of the data file reserved with `reserve` and not yet
        /// in use (TS-05).
        pub const RESERVED_UNUSED: &str = "store.size.reserved_unused";
        /// Counter: bytes of the spill files in `tmp/` (TS-05 Spill files),
        /// each file's length added when it is removed, as PostgreSQL adds
        /// a temporary file's size to `temp_bytes` when it deletes the file
        /// (R-PG `src/backend/storage/file/fd.c:1515-1521`,
        /// `src/backend/utils/activity/pgstat_database.c:229`). lpg name.
        pub const SPILL_BYTES: &str = "store.spill_bytes";
    }
}

#[cfg(test)]
mod framework_tests;

#[cfg(test)]
mod tests {
    use super::names::*;
    use super::recording::RecordingSink;
    use super::*;

    fn drive(sink: &dyn MetricsSink) {
        sink.counter(transactions::COMMITTED, 2);
        sink.counter(transactions::COMMITTED, 3);
        sink.gauge(store_size::DATABASE, 8192);
        sink.gauge(store_size::DATABASE, 16384);
        sink.histogram(checkpointing::DURATION, 10);
        sink.histogram(checkpointing::DURATION, 30);
    }

    #[test]
    fn every_call_kind_through_dyn_sink() {
        let sink = RecordingSink::default();
        let before = sink.snapshot();
        drive(&sink);
        let diff = sink.snapshot().since(&before);
        assert_eq!(diff.counter(transactions::COMMITTED), 5);
        assert_eq!(diff.gauge(store_size::DATABASE), Some(16384));
        assert_eq!(diff.samples(checkpointing::DURATION), [10, 30]);
        assert_eq!(diff.counter(transactions::ROLLBACKS), 0);
    }

    #[test]
    fn names_are_unique() {
        let all = [
            transactions::STARTED,
            transactions::COMMITTED,
            transactions::ROLLBACKS,
            transactions::FAILED_COMMITS,
            transactions::GC_FAILURES,
            transactions::COMMIT_LATENCY,
            transaction_log::APPENDED_BYTES,
            transaction_log::FLUSHES,
            transaction_log::GROUPS,
            transaction_log::FRAMES,
            transaction_log::APPEND_BATCH_SIZE,
            transaction_log::SEGMENTS_CREATED,
            transaction_log::SIZE,
            checkpointing::EVENTS,
            checkpointing::FAILURES,
            checkpointing::DURATION,
            checkpointing::FLUSHED_BYTES,
            checkpointing::PAGES_WRITTEN,
            checkpointing::SEGMENTS_RECYCLED,
            checkpointing::SEGMENTS_REMOVED,
            checkpointing::CONTROL_SLOT_INVALID,
            cache::HITS,
            cache::PAGE_FAULTS,
            cache::EVICTIONS,
            cache::EVICTED_UNUSED,
            cache::EVICTED_REUSED,
            cache::RING_REUSES,
            cache::REREADS_SAME_STATEMENT,
            cache::FLUSHES,
            cache::ACCOUNTED_BYTES,
            store_size::FULL,
            store_size::DATABASE,
            store_size::RESERVED_UNUSED,
            store_size::SPILL_BYTES,
            query_execution::SUCCESS,
            query_execution::FAILURE,
            query_execution::LATENCY_MILLIS,
            bolt::CONNECTIONS_OPENED,
            bolt::CONNECTIONS_CLOSED,
            bolt::CONNECTIONS_RUNNING,
            bolt::CONNECTIONS_IDLE,
            bolt::MESSAGES_RECEIVED,
            bolt::MESSAGES_STARTED,
            bolt::MESSAGES_DONE,
            bolt::MESSAGES_FAILED,
            bolt::ACCUMULATED_QUEUE_TIME,
            bolt::ACCUMULATED_PROCESSING_TIME,
            data_counts::NODE,
            data_counts::RELATIONSHIP,
            data_counts::RELATIONSHIP_TYPES,
            indexes::LOOKUP_QUERIED,
            indexes::RANGE_QUERIED,
            indexes::POINT_QUERIED,
            indexes::SINGLE_PROPERTY_QUERIED,
            indexes::COMPOSITE_QUERIED,
            indexes::LOOKUP_POPULATED,
            indexes::RANGE_POPULATED,
            indexes::POINT_POPULATED,
            indexes::COMPOSITE_POPULATED,
            algorithms::PROJECTION_DURATION,
            algorithms::PROJECTION_PEAK_BYTES,
            algorithms::COMPUTE_DURATION,
            algorithms::COMPUTE_PEAK_BYTES,
        ];
        let set: std::collections::BTreeSet<_> = all.iter().collect();
        assert_eq!(set.len(), all.len());
    }
}
