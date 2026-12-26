//! The framework tests of `lpg-bench` (TS-30 Benchmark framework; rmp
//! #114 to #123, #192, #193, #207): they check the framework's mechanics
//! (counts, formulas, rules, files), never lpg's speed. No benchmark
//! figure is a pass or fail condition here.
//!
//! One test binary (one link) holds every module. nextest runs each test
//! in its own process, so the process-wide probes (the counting
//! allocator, `getrusage`, `/proc/self/io`) see one test only.

mod support;

mod b114_logic;
mod b114_parse;
mod b115_probes;
mod b116_reports;
mod b117_env;
mod b118_feeds;
mod b119_db;
mod b120_read;
mod b121_compare;
mod b122_micro;
mod b123_history;
mod b192_cache;
mod b193_attrib;
mod b207_gaps;
mod b217_digest;
mod b246_framework;
mod b259_fidelity;
mod b347_edges;
#[cfg(feature = "bolt")]
mod b518_bolt;
mod b524_runners;
mod b595_coverage;
mod b598_gql;
mod c1_pipeline;
mod c2_results;
mod c3_probes;
mod c4_reports;
mod c5_history;
mod d1_cycle2;
mod e1_cycle3;
mod f1_cycle4;
mod g1_cycle5;
mod h1_cycle6;
mod k1_cycle7;
mod l1_cycle8;
mod m1_cycle9;
mod n1_cycle10;
mod o1_cycle11;
mod p1_cycle12;
mod q1_cycle13;
