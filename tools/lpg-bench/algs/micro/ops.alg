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
