# Micro-benchmarks of the GQL front end (TS-30 Benchmark framework, micro
# layer; rmp #122): parse, bind and plan as separate steps, on the LDBC SNB
# short reads of queries.alg. gql.bind and gql.plan run inside one
# CALL micro.gql(batch) statement per run; gql.call measures that statement
# alone, to subtract.
warmup.sec=0
warm.skip=0

{ "gql.parse.IS1" Micro(gql.parse query:IS1 batch:20000 warmup:5) } : 20
{ "gql.parse.IS7" Micro(gql.parse query:IS7 batch:20000 warmup:5) } : 20
{ "gql.bind.IS7" Micro(gql.bind query:IS7 batch:10000 warmup:5) } : 20
{ "gql.plan.IS7" Micro(gql.plan query:IS7 batch:10000 warmup:5) } : 20
{ "gql.call" Micro(gql.call query:IS7 warmup:20) } : 100

RepMicro
RepSumByName
