# Micro-benchmarks of the WAL, group commit, checkpoints and recovery (TS-30
# Benchmark framework, micro layer; rmp #122). Ports of lpg's laboratory
# workloads src/lab/commit.rs (task #15) and src/lab/recovery.rs (task #16):
# a tree of 100 000 entries with 400-byte values, a pool that holds every
# page, periodic checkpoints off.
#
# Every figure but wal.append and wal.fpi includes sync_data: valid only
# with LPG_BENCH_WORK_DIR on persistent storage (a tmpfs run is marked
# "tmpfs: not representative"). Read in RepSumByName: log.groups,
# log.frames, log.appended_bytes, log.flushes, the histogram
# micro.commit_call (each commit's latency in wal.group_commit) and the
# Storage sync columns.
warmup.sec=0
warm.skip=0

{ "wal.append" Micro(wal.append batch:100000 warmup:5) } : 20
{ "wal.fpi" Micro(wal.fpi batch:20000 warmup:5) } : 20

{ "wal.commit.fpi" Micro(wal.commit fpi:first pages:1 batch:100) } : 20
{ "wal.commit.repeat" Micro(wal.commit fpi:repeat pages:1 batch:100) } : 20
{ "wal.commit.fpi.10" Micro(wal.commit fpi:first pages:10 batch:100) } : 20

{ "wal.group_commit.t1" Micro(wal.group_commit threads:1 pages:1 batch:1000) } : 3
{ "wal.group_commit.t4" Micro(wal.group_commit threads:4 pages:1 batch:1000) } : 3
{ "wal.group_commit.t16" Micro(wal.group_commit threads:16 pages:1 batch:1000) } : 3
{ "wal.group_commit.p10" Micro(wal.group_commit threads:1 pages:10 batch:1000) } : 3
{ "wal.group_commit.p100" Micro(wal.group_commit threads:1 pages:100 batch:1000) } : 3

{ "wal.checkpoint.1024" Micro(wal.checkpoint leaves:1024) } : 3
{ "wal.checkpoint.8192" Micro(wal.checkpoint leaves:8192) } : 3
{ "wal.checkpoint.65536" Micro(wal.checkpoint leaves:65536) } : 3

{ "wal.checkpoint_trigger.t1" Micro(wal.checkpoint_trigger commits:100000 threads:1) } : 1
{ "wal.checkpoint_trigger.t16" Micro(wal.checkpoint_trigger commits:100000 threads:16) } : 1

{ "wal.recovery.16" Micro(wal.recovery mib:16 os:cold) } : 3
{ "wal.recovery.64" Micro(wal.recovery mib:64 os:cold) } : 3
{ "wal.recovery.256" Micro(wal.recovery mib:256 os:cold) } : 3

RepMicro
RepSumByName
