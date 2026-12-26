# Micro-benchmarks of the Bolt wire layer (TS-22; TS-30 Benchmark
# framework, micro layer; rmp #518): one value of each kind encoded and
# decoded, chunks, the handshake, a whole connection, and one request with
# its answer. The expected bytes are those of the PackStream and Bolt
# structure specifications (src/micro/bolt.rs).
#
# bolt.connect and bolt.exchange run a client on the task's thread and a
# server beside it on the same runtime, over a pipe in memory: their time
# holds both sides.
#
# Not calibrated: no A/A comparison between processes. The cv of 20 runs in one
# process is in docs/evidence/bolt-endpoints/tables.md (rmp #518).
warmup.sec=0
warm.skip=0

{ "bolt.encode.null" Micro(bolt.encode kind:null batch:100000 warmup:5) } : 20
{ "bolt.encode.bool" Micro(bolt.encode kind:bool batch:100000 warmup:5) } : 20
{ "bolt.encode.int" Micro(bolt.encode kind:int batch:100000 warmup:5) } : 20
{ "bolt.encode.float" Micro(bolt.encode kind:float batch:100000 warmup:5) } : 20
{ "bolt.encode.string" Micro(bolt.encode kind:string batch:100000 warmup:5) } : 20
{ "bolt.encode.bytes" Micro(bolt.encode kind:bytes batch:100000 warmup:5) } : 20
{ "bolt.encode.list" Micro(bolt.encode kind:list batch:20000 warmup:5) } : 20
{ "bolt.encode.map" Micro(bolt.encode kind:map batch:20000 warmup:5) } : 20
{ "bolt.encode.date" Micro(bolt.encode kind:date batch:100000 warmup:5) } : 20
{ "bolt.encode.local_time" Micro(bolt.encode kind:local_time batch:100000 warmup:5) } : 20
{ "bolt.encode.zoned_time" Micro(bolt.encode kind:zoned_time batch:100000 warmup:5) } : 20
{ "bolt.encode.local_datetime" Micro(bolt.encode kind:local_datetime batch:100000 warmup:5) } : 20
{ "bolt.encode.zoned_datetime" Micro(bolt.encode kind:zoned_datetime batch:100000 warmup:5) } : 20
{ "bolt.encode.duration" Micro(bolt.encode kind:duration batch:100000 warmup:5) } : 20
{ "bolt.encode.point" Micro(bolt.encode kind:point batch:100000 warmup:5) } : 20
{ "bolt.encode.node" Micro(bolt.encode kind:node batch:20000 warmup:5) } : 20
{ "bolt.encode.edge" Micro(bolt.encode kind:edge batch:20000 warmup:5) } : 20
{ "bolt.encode.path" Micro(bolt.encode kind:path batch:20000 warmup:5) } : 20
{ "bolt.encode.graph" Micro(bolt.encode kind:graph batch:100000 warmup:5) } : 20
{ "bolt.encode.int256" Micro(bolt.encode kind:int256 batch:100000 warmup:5) } : 20

{ "bolt.decode.null" Micro(bolt.decode kind:null batch:100000 warmup:5) } : 20
{ "bolt.decode.bool" Micro(bolt.decode kind:bool batch:100000 warmup:5) } : 20
{ "bolt.decode.int" Micro(bolt.decode kind:int batch:100000 warmup:5) } : 20
{ "bolt.decode.float" Micro(bolt.decode kind:float batch:100000 warmup:5) } : 20
{ "bolt.decode.string" Micro(bolt.decode kind:string batch:100000 warmup:5) } : 20
{ "bolt.decode.bytes" Micro(bolt.decode kind:bytes batch:100000 warmup:5) } : 20
{ "bolt.decode.list" Micro(bolt.decode kind:list batch:20000 warmup:5) } : 20
{ "bolt.decode.map" Micro(bolt.decode kind:map batch:20000 warmup:5) } : 20
{ "bolt.decode.date" Micro(bolt.decode kind:date batch:100000 warmup:5) } : 20
{ "bolt.decode.local_time" Micro(bolt.decode kind:local_time batch:100000 warmup:5) } : 20
{ "bolt.decode.zoned_time" Micro(bolt.decode kind:zoned_time batch:100000 warmup:5) } : 20
{ "bolt.decode.local_datetime" Micro(bolt.decode kind:local_datetime batch:100000 warmup:5) } : 20
{ "bolt.decode.zoned_datetime" Micro(bolt.decode kind:zoned_datetime batch:100000 warmup:5) } : 20
{ "bolt.decode.duration" Micro(bolt.decode kind:duration batch:100000 warmup:5) } : 20
{ "bolt.decode.point" Micro(bolt.decode kind:point batch:100000 warmup:5) } : 20
{ "bolt.decode.node" Micro(bolt.decode kind:node batch:20000 warmup:5) } : 20
{ "bolt.decode.edge" Micro(bolt.decode kind:edge batch:20000 warmup:5) } : 20
{ "bolt.decode.path" Micro(bolt.decode kind:path batch:20000 warmup:5) } : 20
{ "bolt.decode.graph" Micro(bolt.decode kind:graph batch:100000 warmup:5) } : 20
{ "bolt.decode.int256" Micro(bolt.decode kind:int256 batch:100000 warmup:5) } : 20

{ "bolt.frame.100" Micro(bolt.frame bytes:100 batch:100000 warmup:5) } : 20
{ "bolt.dechunk.100" Micro(bolt.dechunk bytes:100 batch:100000 warmup:5) } : 20
{ "bolt.frame.8192" Micro(bolt.frame bytes:8192 batch:20000 warmup:5) } : 20
{ "bolt.dechunk.8192" Micro(bolt.dechunk bytes:8192 batch:20000 warmup:5) } : 20
{ "bolt.frame.1048576" Micro(bolt.frame bytes:1048576 batch:200 warmup:5) } : 20
{ "bolt.dechunk.1048576" Micro(bolt.dechunk bytes:1048576 batch:200 warmup:5) } : 20

{ "bolt.handshake" Micro(bolt.handshake batch:20000 warmup:5) } : 20
{ "bolt.connect" Micro(bolt.connect batch:200 warmup:5) } : 20
{ "bolt.exchange.reset" Micro(bolt.exchange request:reset batch:1000 warmup:5) } : 20
{ "bolt.exchange.run" Micro(bolt.exchange request:run batch:1000 warmup:5) } : 20

RepMicro
RepSumByName
