# Micro-benchmarks of storage I/O, database files and maintenance (TS-30
# Benchmark framework, micro layer; rmp #122). Ports of lpg's laboratory
# workloads src/lab/storage.rs (task #11), src/lab/files.rs (task #12),
# src/lab/backup.rs (task #18) and src/lab/migrate.rs (task #19).
#
# Every figure here depends on the file system: valid only with
# LPG_BENCH_WORK_DIR on persistent storage. The laboratory ran each on
# ext4 and XFS; run this file once per file system, with LPG_BENCH_WORK_DIR
# on each. Read in RepSumByName: read_bytes, write_bytes, the Storage
# operations and syncs, the space column.
#
# Calibration (rmp #129, 2026-12-19; docs/evidence/bench-calibration/, TS-30
# Calibration): this file was not compared A/A on its own (the calibration's
# 8-hour budget); algs/calibration/micro.alg calibrated its kinds of task.
# Calibrated kinds in this file: none.
# Not calibrated: backup, files.create, files.grow, files.open, migrate,
# restore, storage.read, storage.write_sync.
# Smallest input with a stable A/A cv (at most 5 % over 20 processes): every
# calibrated benchmark is stable at the smaller of its two calibrated
# batches, a quarter of its micro file's batch or less: cv 0.8 to 4.9 %
# (btree.leaf_search at batch 50 000 the highest), and 0.7 to 2.3 % at the
# larger batch. The pool benchmarks ran over 16 384 pages instead of 131 072
# and btree.leaf_search on a graph of 10^4 nodes instead of 10^6.
# Smallest repetition count: 3 measured runs give a cv within 1.1 points of
# the cv from 20 for every calibrated benchmark; the micro files keep 20 (10
# for the slow ones) after their own warmup batches.
warmup.sec=0
warm.skip=0

{ "storage.read.warm" Micro(storage.read os:warm batch:200000 warmup:1) } : 3
{ "storage.read.cold" Micro(storage.read os:cold batch:20000) } : 3
{ "storage.write_sync" Micro(storage.write_sync batch:1000) } : 3

{ "files.create" Micro(files.create) } : 100
{ "files.open" Micro(files.open) } : 100
{ "files.grow" Micro(files.grow batch:16) } : 20

{ "backup.idle" Micro(backup gib:1 load:idle) } : 3
{ "backup.busy" Micro(backup gib:1 load:busy) } : 3
{ "restore" Micro(restore gib:1) } : 3
{ "migrate" Micro(migrate gib:1) } : 3

RepMicro
RepSumByName
