# Micro-benchmarks of file space (TS-30 Benchmark framework, micro layer;
# rmp #22, unverified point 6 of TS-30).
#
# space.estimate: the pages that the TS-05 formula reserves for a commit
# (micro.space_estimate) against the pages the commit took
# (micro.space_taken), for commits of 1 to 10 000 random inserts. The counter
# micro.space_overruns is the commits that took more than estimated: the
# estimate must be an upper bound, so any value but 0 is a finding.
# space.extent: what one extension of the data file costs (fallocate and
# sync_data) by its size, around the 64 MiB of TS-05. files.grow is the same
# extension inside the engine.
#
# Valid only with LPG_BENCH_WORK_DIR on persistent storage; run it once on
# ext4 and once on XFS. space.extent.256 needs 1 GiB of free space.
#
# Read in RepSumByName: the two histograms and the counter; in RepMicro: the
# time per extension with its cv.
#
# Not calibrated: this file has had no A/A run (rmp #22). Read the cv and n of
# every figure before drawing a conclusion from it.
warmup.sec=0
warm.skip=0
report.metrics=micro.space_estimate,micro.space_taken,micro.space_overruns,store.size.reserved_unused

{ "space.estimate.1" Micro(space.estimate entries:1 batch:200) } : 5
{ "space.estimate.10" Micro(space.estimate entries:10 batch:200) } : 5
{ "space.estimate.100" Micro(space.estimate entries:100 batch:100) } : 5
{ "space.estimate.1000" Micro(space.estimate entries:1000 batch:50) } : 5
{ "space.estimate.10000" Micro(space.estimate entries:10000 batch:5) } : 5
{ "space.estimate.small" Micro(space.estimate entries:1000 value:16 batch:50) } : 5
{ "space.estimate.large" Micro(space.estimate entries:100 value:2000 batch:50) } : 5

{ "space.extent.4" Micro(space.extent mib:4 batch:4) } : 30
{ "space.extent.16" Micro(space.extent mib:16 batch:4) } : 30
{ "space.extent.64" Micro(space.extent mib:64 batch:4) } : 30
{ "space.extent.256" Micro(space.extent mib:256 batch:4) } : 30
{ "files.grow" Micro(files.grow batch:4) } : 30

RepMicro
RepSumByName
