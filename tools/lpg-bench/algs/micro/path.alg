# The path matcher (TS-30 Benchmark framework, micro layer; rmp #599): a
# quantified edge pattern from one node, in each path mode, on a chain of
# 1 000 nodes and on a complete directed graph of 8 nodes to depth 5
# (src/micro/path.rs).
#
# An operation is a step of the matcher, an edge appended to a path of the
# result: 1e9 / (ns/op) is the steps per second. The edges that a mode refuses
# are part of the time and are not counted, so ns/op of two modes on the dense
# graph differ by the steps they refuse too. The statement's front end and its
# start are part of a batch: one of each per statement, over the steps of one
# statement (RepMicro prints the operations of a run).
#
# Not calibrated: no A/A comparison between processes.
warmup.sec=0
warm.skip=0

{ "path.chain.walk" Micro(path.match shape:chain mode:walk batch:20 warmup:3) } : 20
{ "path.chain.trail" Micro(path.match shape:chain mode:trail batch:20 warmup:3) } : 20
{ "path.chain.simple" Micro(path.match shape:chain mode:simple batch:20 warmup:3) } : 20
{ "path.chain.acyclic" Micro(path.match shape:chain mode:acyclic batch:20 warmup:3) } : 20
{ "path.dense.walk" Micro(path.match shape:dense mode:walk batch:5 warmup:3) } : 20
{ "path.dense.trail" Micro(path.match shape:dense mode:trail batch:5 warmup:3) } : 20
{ "path.dense.simple" Micro(path.match shape:dense mode:simple batch:5 warmup:3) } : 20
{ "path.dense.acyclic" Micro(path.match shape:dense mode:acyclic batch:5 warmup:3) } : 20

RepMicro
RepSumByName
