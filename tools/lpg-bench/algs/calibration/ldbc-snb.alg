# calibration/ldbc-snb.alg - A/A precision and sensitivity of the LDBC SNB
# suite (rmp #129; TS-30 Benchmark framework, Calibration).
#
# Purpose: the representative subset of algs/ldbc-snb/ that the calibration
# compares with itself over 20 process iterations and with a planted cost.
# The SNB files take 1 to 6 minutes per process each on SF0.1, so the suite
# cannot run 20 iterations within the calibration's 8-hour budget; this file
# keeps the load (load.alg), the index builds (index.alg), the seven short
# reads (short.alg) and four complex reads of short duration, IC2, IC8, IC11
# and IC13 (complex.alg), warm. SnbValidate is left out: it checks the
# translations against the validation file (60 s per process) and measures
# nothing the comparison needs; each operation still records its result
# checksum, which must agree across all processes.
#
# Input: SF0.1, the smallest official scale (graph.scale=dev). A smaller
# sample would break the official parameters of the operations, so no
# smaller input is calibrated.
# Repetitions: tasks.per.category 4 operations per type, each repeated
# task.repeat.count 13 times (warm.skip 3 + 10).
#
# Run: LPG_BENCH_WORK_DIR=<persistent dir> lpg-bench compare --baseline . algs/calibration/ldbc-snb.alg

graph.source=snb
batch.size=1000
memory.cap=256M
snb.tasks.file=../ldbc-snb/snb.tasks
tasks.per.category=4
task.repeat.count=13
log.step=0
task.max.depth.log=1

ResetSystemErase
CreateDatabase
BulkImport
{ "Indexes"
    CreateIndex(range, node, Comment, id)
    CreateIndex(range, node, Forum, id)
    CreateIndex(range, node, Message, id)
    CreateIndex(range, node, Person, id)
    CreateIndex(range, node, Post, id)
    CreateIndex(range, node, Tag, name)
    CreateIndex(range, node, Country, name)
}
Warm
{ "Short"
    { SnbOp(IS1) } : 52
    { SnbOp(IS2) } : 52
    { SnbOp(IS3) } : 52
    { SnbOp(IS4) } : 52
    { SnbOp(IS5) } : 52
    { SnbOp(IS6) } : 52
    { SnbOp(IS7) } : 52
}
{ "Complex"
    { SnbOp(IC2) } : 52
    { SnbOp(IC8) } : 52
    { SnbOp(IC11) } : 52
    { SnbOp(IC13) } : 52
}
CloseDatabase

RepSumByName
