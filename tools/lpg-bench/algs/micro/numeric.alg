# Numeric micro-benchmarks (TS-30 Benchmark framework, micro layer; rmp #599):
# arithmetic, comparison, CAST from and to STRING, and IS TYPED, of INT256,
# DECIMAL, FLOAT128 and FLOAT256, with INT64 and FLOAT64 beside them. Operands
# and results: src/micro/numeric.rs.
#
# Read in RepMicro: ns/op with its sd, cv and n, allocs/op and bytes/op, the
# probe cost share. Subtract nothing: the clone of the operand that a cast
# consumes is part of numeric.cast.
#
# Not calibrated: no A/A comparison between processes.
warmup.sec=0
warm.skip=0

{ "numeric.add.int64" Micro(numeric.arith op:add type:int64 batch:200000 warmup:5) } : 20
{ "numeric.add.int256" Micro(numeric.arith op:add type:int256 batch:200000 warmup:5) } : 20
{ "numeric.add.decimal" Micro(numeric.arith op:add type:decimal batch:200000 warmup:5) } : 20
{ "numeric.add.float64" Micro(numeric.arith op:add type:float64 batch:200000 warmup:5) } : 20
{ "numeric.add.float128" Micro(numeric.arith op:add type:float128 batch:200000 warmup:5) } : 20
{ "numeric.add.float256" Micro(numeric.arith op:add type:float256 batch:200000 warmup:5) } : 20

{ "numeric.sub.int64" Micro(numeric.arith op:sub type:int64 batch:200000 warmup:5) } : 20
{ "numeric.sub.int256" Micro(numeric.arith op:sub type:int256 batch:200000 warmup:5) } : 20
{ "numeric.sub.decimal" Micro(numeric.arith op:sub type:decimal batch:200000 warmup:5) } : 20
{ "numeric.sub.float64" Micro(numeric.arith op:sub type:float64 batch:200000 warmup:5) } : 20
{ "numeric.sub.float128" Micro(numeric.arith op:sub type:float128 batch:200000 warmup:5) } : 20
{ "numeric.sub.float256" Micro(numeric.arith op:sub type:float256 batch:200000 warmup:5) } : 20

{ "numeric.mul.int64" Micro(numeric.arith op:mul type:int64 batch:200000 warmup:5) } : 20
{ "numeric.mul.int256" Micro(numeric.arith op:mul type:int256 batch:200000 warmup:5) } : 20
{ "numeric.mul.decimal" Micro(numeric.arith op:mul type:decimal batch:200000 warmup:5) } : 20
{ "numeric.mul.float64" Micro(numeric.arith op:mul type:float64 batch:200000 warmup:5) } : 20
{ "numeric.mul.float128" Micro(numeric.arith op:mul type:float128 batch:200000 warmup:5) } : 20
{ "numeric.mul.float256" Micro(numeric.arith op:mul type:float256 batch:200000 warmup:5) } : 20

{ "numeric.div.int64" Micro(numeric.arith op:div type:int64 batch:200000 warmup:5) } : 20
{ "numeric.div.int256" Micro(numeric.arith op:div type:int256 batch:200000 warmup:5) } : 20
{ "numeric.div.decimal" Micro(numeric.arith op:div type:decimal batch:200000 warmup:5) } : 20
{ "numeric.div.float64" Micro(numeric.arith op:div type:float64 batch:200000 warmup:5) } : 20
{ "numeric.div.float128" Micro(numeric.arith op:div type:float128 batch:200000 warmup:5) } : 20
{ "numeric.div.float256" Micro(numeric.arith op:div type:float256 batch:200000 warmup:5) } : 20

{ "numeric.less.int64" Micro(numeric.less type:int64 batch:200000 warmup:5) } : 20
{ "numeric.less.int256" Micro(numeric.less type:int256 batch:200000 warmup:5) } : 20
{ "numeric.less.decimal" Micro(numeric.less type:decimal batch:200000 warmup:5) } : 20
{ "numeric.less.float64" Micro(numeric.less type:float64 batch:200000 warmup:5) } : 20
{ "numeric.less.float128" Micro(numeric.less type:float128 batch:200000 warmup:5) } : 20
{ "numeric.less.float256" Micro(numeric.less type:float256 batch:200000 warmup:5) } : 20

{ "numeric.cast.string.int64" Micro(numeric.cast to:string type:int64 batch:50000 warmup:5) } : 20
{ "numeric.cast.string.int256" Micro(numeric.cast to:string type:int256 batch:50000 warmup:5) } : 20
{ "numeric.cast.string.decimal" Micro(numeric.cast to:string type:decimal batch:50000 warmup:5) } : 20
{ "numeric.cast.string.float64" Micro(numeric.cast to:string type:float64 batch:50000 warmup:5) } : 20
{ "numeric.cast.string.float128" Micro(numeric.cast to:string type:float128 batch:50000 warmup:5) } : 20
{ "numeric.cast.string.float256" Micro(numeric.cast to:string type:float256 batch:50000 warmup:5) } : 20

{ "numeric.cast.number.int64" Micro(numeric.cast to:number type:int64 batch:50000 warmup:5) } : 20
{ "numeric.cast.number.int256" Micro(numeric.cast to:number type:int256 batch:50000 warmup:5) } : 20
{ "numeric.cast.number.decimal" Micro(numeric.cast to:number type:decimal batch:50000 warmup:5) } : 20
{ "numeric.cast.number.float64" Micro(numeric.cast to:number type:float64 batch:50000 warmup:5) } : 20
{ "numeric.cast.number.float128" Micro(numeric.cast to:number type:float128 batch:50000 warmup:5) } : 20
{ "numeric.cast.number.float256" Micro(numeric.cast to:number type:float256 batch:50000 warmup:5) } : 20

{ "numeric.typed.int64" Micro(numeric.typed type:int64 batch:200000 warmup:5) } : 20
{ "numeric.typed.int256" Micro(numeric.typed type:int256 batch:200000 warmup:5) } : 20
{ "numeric.typed.decimal" Micro(numeric.typed type:decimal batch:200000 warmup:5) } : 20
{ "numeric.typed.float64" Micro(numeric.typed type:float64 batch:200000 warmup:5) } : 20
{ "numeric.typed.float128" Micro(numeric.typed type:float128 batch:200000 warmup:5) } : 20
{ "numeric.typed.float256" Micro(numeric.typed type:float256 batch:200000 warmup:5) } : 20

RepMicro
RepSumByName
