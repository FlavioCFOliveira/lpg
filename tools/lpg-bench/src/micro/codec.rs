//! Value encoding, MVCC visibility, spilling structures, the external
//! sort and the metrics sink path (rmp #122). `sort.external` and
//! `bulk.build` port the sort and the build phases of lpg's laboratory
//! workload `src/lab/bulk.rs` (task #17); `obs.counter` ports
//! `src/lab/obs.rs`; both were removed by rmp #122.
//!
//! | Benchmark | Operation | Result check |
//! |---|---|---|
//! | `value.encode` | encode one node record (3 labels, `props` properties of mixed types) | bytes written equal the bytes of the checked encodings |
//! | `value.decode` | decode one record | properties decoded equal those encoded |
//! | `value.key` | order-preserving key encoding of one property value | bytes written equal the checked encodings |
//! | | with `kind:`, `props` properties of one kind (rmp #599): `int256`, `decimal`, `float128`, `float256` | as above; and the keys in the order of the numbers |
//! | `mvcc.visible` | snapshot read of a key with `versions` versions, at the snapshot of version `at` (1 is the oldest: the chain is walked) | every read returns version `at`'s value |
//! | `spill.spool` | push one `record`-byte row into a `RowSpool` under a `limit`-byte budget, then read it back in order | every row read back equals the row pushed |
//! | `spill.map` | insert one key into a `SpillMap` under a `limit`-byte budget | every key reads back its value |
//! | `sort.external` | push one 29-byte adjacency key into the external sort (budget `memory_mib`), then merge and read it back | records read back = batch, in key order |
//! | `bulk.build` | bulk-build a tree from `batch` sorted keys (the sort runs untimed before); one record per key | the tree holds `batch` entries |
//! | `obs.counter` | one `counter` call on lpg's recording sink through `&dyn MetricsSink` | the counter equals the calls |

use std::hint::black_box;
use std::sync::Arc;

use lpg::bench::engine::{Engine, Put, Tree};
use lpg::bench::obs::Recording;
use lpg::bench::sort::Sorted;
use lpg::bench::spill::{Limit, Map, Spool};
use lpg::bench::tuning::Tuning;
use lpg::bench::value::{Decoded, decode_record, encode_key, encode_record};
use lpg::obs::MetricsSink;
use lpg::obs::names::transactions::COMMITTED;
use lpg::{Decimal, Value};
use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::{Bench, Cx, Done, OrFail, Params, adj_key, expect_eq, fresh_dir, wrong};
use crate::feeds::synthetic::Sampler;
use crate::task::TaskError;

/// Records of the codec cycle.
const RECORDS: usize = 1_024;

/// The kinds of property value: the mix of the types that the first
/// release had, or one kind.
const VALUES: [&str; 5] = ["mixed", "int256", "decimal", "float128", "float256"];

/// A value of kind `of` that INT64 and FLOAT64 do not hold; of two numbers,
/// the one of the greater `n` is greater.
fn wide(of: &str, n: u64) -> Option<Value> {
    // Odd, so that no shorter significand holds it.
    let odd = |bits: u32| ((1u128 << bits) + 2 * u128::from(n) + 1).to_string();
    match of {
        "int256" => Value::integer(&format!("7{n:020}{}", "3".repeat(50))),
        "decimal" => Decimal::new((1i128 << 110) + i128::from(n), 4).map(Value::from),
        "float128" => Value::float128(&odd(110)),
        "float256" => Value::float256(&odd(125)),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Encode,
    Decode,
    Key,
    Visible,
    Spool,
    Map,
    Sort,
    Bulk,
    Counter,
}

pub(super) fn make(name: &str, p: &mut Params) -> Option<Result<Box<dyn Bench>, String>> {
    let kind = match name {
        "value.encode" => Kind::Encode,
        "value.decode" => Kind::Decode,
        "value.key" => Kind::Key,
        "mvcc.visible" => Kind::Visible,
        "spill.spool" => Kind::Spool,
        "spill.map" => Kind::Map,
        "sort.external" => Kind::Sort,
        "bulk.build" => Kind::Bulk,
        "obs.counter" => Kind::Counter,
        _ => return None,
    };
    Some(CodecBench::new(kind, p).map(|b| Box::new(b) as Box<dyn Bench>))
}

struct CodecBench {
    kind: Kind,
    /// The kind of the properties: one of [`VALUES`].
    of: &'static str,
    /// The rank of each value of [`Self::values`] among them, of a number
    /// of [`wide`].
    ranks: Vec<u64>,
    props: usize,
    keys: u64,
    versions: u64,
    at_version: u64,
    record: usize,
    limit: u64,
    memory: u64,
    cap: u64,
    records: Vec<Decoded>,
    encoded: Vec<Vec<u8>>,
    lens: Vec<u64>,
    counts: Vec<u64>,
    values: Vec<Value>,
    at: usize,
    out: Vec<u8>,
    engine: Option<Engine>,
    tree: Option<Tree>,
    spool: Option<Spool>,
    map: Option<Map>,
    budget: Limit,
    perm: Vec<u64>,
    sorted: Option<Sorted>,
    tree_built: Option<Tree>,
    recording: Option<(Recording, Arc<dyn MetricsSink>)>,
    counter0: u64,
    n: u64,
}

impl CodecBench {
    fn new(kind: Kind, p: &mut Params) -> Result<CodecBench, String> {
        let mut b = CodecBench {
            kind,
            of: "mixed",
            ranks: Vec::new(),
            props: 8,
            keys: 10_000,
            versions: 8,
            at_version: 1,
            record: 100,
            limit: 1 << 20,
            memory: 64 << 20,
            cap: 1 << 30,
            records: Vec::new(),
            encoded: Vec::new(),
            lens: Vec::new(),
            counts: Vec::new(),
            values: Vec::new(),
            at: 0,
            out: Vec::new(),
            engine: None,
            tree: None,
            spool: None,
            map: None,
            budget: Limit::new(0),
            perm: Vec::new(),
            sorted: None,
            tree_built: None,
            recording: None,
            counter0: 0,
            n: 0,
        };
        match kind {
            Kind::Encode | Kind::Decode | Kind::Key => {
                b.props = p.get("props", 8usize)?;
                b.of = p.choice("kind", &VALUES, "mixed")?;
            }
            Kind::Visible => {
                b.keys = p.get("keys", 10_000u64)?;
                b.versions = p.get("versions", 8u64)?;
                b.at_version = p.get("at", 1u64)?;
                if b.at_version == 0 || b.at_version > b.versions {
                    return Err("needs at in 1..=versions".to_owned());
                }
            }
            Kind::Spool => {
                b.record = p.get("record", 100usize)?;
                b.limit = p.get("limit", 1u64 << 20)?;
            }
            Kind::Map => b.limit = p.get("limit", 1u64 << 20)?,
            Kind::Sort | Kind::Bulk => {
                b.memory = p.get("memory_mib", 64u64)? << 20;
                b.cap = p.get("cap_mib", 1024u64)? << 20;
            }
            Kind::Counter => {}
        }
        if b.props == 0 || b.keys == 0 || b.record < 8 {
            return Err("needs props >= 1, keys >= 1 and record >= 8".to_owned());
        }
        Ok(b)
    }

    /// The property value of kind `k` from `rng`: integers, floats,
    /// booleans, short and long strings, integer lists.
    fn value(rng: &mut ChaCha8Rng, k: usize) -> Value {
        match k % 6 {
            0 => Value::Int(rng.random_range(-1_000_000..1_000_000)),
            1 => Value::Float(rng.random::<f64>() * 1e6),
            2 => Value::Bool(rng.random_bool(0.5)),
            3 => Value::string(&format!("name-{}", rng.random_range(0..100_000u32))),
            4 => Value::string(&"x".repeat(rng.random_range(20..200usize))),
            _ => Value::List(
                (0..rng.random_range(1..10))
                    .map(|_| Value::Int(rng.random_range(0..1000)))
                    .collect(),
            ),
        }
    }

    /// The records of the cycle, labels and keys sorted as the encoding
    /// stores them.
    fn make_records(&mut self) -> Result<(), TaskError> {
        let mut rng = ChaCha8Rng::seed_from_u64(21);
        let of = self.of;
        let ranks = &mut self.ranks;
        self.records = (0..RECORDS)
            .map(|_| {
                let mut labels = vec![
                    rng.random_range(1..50u64),
                    rng.random_range(50..100u64),
                    rng.random_range(100..150u64),
                ];
                labels.sort_unstable();
                let props = (0..self.props)
                    .map(|k| {
                        let v = if of == "mixed" {
                            Self::value(&mut rng, k)
                        } else {
                            let n = rng.random();
                            ranks.push(n);
                            wide(of, n).ok_or_else(|| wrong(format!("no {of} of {n}")))?
                        };
                        Ok((k as u64 * 3 + 1, v))
                    })
                    .collect::<Result<_, TaskError>>()?;
                Ok((labels, props))
            })
            .collect::<Result<_, TaskError>>()?;
        Ok(())
    }

    /// The keys of the numbers sort as their ranks.
    fn check_order(&self) -> Result<(), TaskError> {
        let mut keys: Vec<(Vec<u8>, u64)> = self
            .values
            .iter()
            .zip(&self.ranks)
            .map(|(v, n)| {
                let mut out = Vec::new();
                encode_key(v, &mut out);
                (out, *n)
            })
            .collect();
        keys.sort();
        expect_eq(
            "keys in the order of their numbers",
            keys.is_sorted_by_key(|k| k.1),
            true,
        )
    }

    fn engine(&self) -> Result<&Engine, TaskError> {
        self.engine
            .as_ref()
            .ok_or_else(|| TaskError::Fatal("not prepared".into()))
    }

    fn next(&mut self, len: usize) -> usize {
        let i = self.at;
        self.at = (self.at + 1) % len.max(1);
        i
    }

    fn cycle_sum(v: &[u64], end: usize, batch: u64) -> u64 {
        let n = v.len();
        let b = usize::try_from(batch).unwrap_or(0);
        let start = (end + n - b % n) % n;
        (0..b).map(|j| v[(start + j) % n]).sum()
    }

    fn value_of(i: u64, v: u64) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&i.to_be_bytes());
        b[8..].copy_from_slice(&v.to_be_bytes());
        b
    }

    fn sort_keys(&self, batch: u64) -> impl Iterator<Item = [u8; 29]> {
        let mut s = Sampler::new((batch / 10).max(2), 0.0, 17);
        (0..batch).map(move |e| {
            let (a, b, ty) = s.edge(4);
            adj_key(a, 0, ty, b, e)
        })
    }

    fn sorter_for(&self, batch: u64) -> Result<lpg::bench::sort::Sorter, TaskError> {
        let mut sorter = self.engine()?.sorter(self.memory).or_fail("sorter")?;
        for k in self.sort_keys(batch) {
            sorter.push(&k, &[]).or_fail("sort push")?;
        }
        Ok(sorter)
    }
}

impl Bench for CodecBench {
    fn publish_metrics(&self) {
        super::publish_engine(self.engine.as_ref());
    }

    /// rmp #269: the records, encodings and values are only read, and
    /// `mvcc.visible` only reads its engine, whose cache holds every page
    /// (256 MiB for at most `keys × versions` small entries); the cursor
    /// is the only state a batch moves, and `prepare` leaves it at 0.
    fn reusable(&self) -> bool {
        matches!(
            self.kind,
            Kind::Encode | Kind::Decode | Kind::Key | Kind::Visible
        )
    }

    fn rewind(&mut self) {
        self.at = 0;
    }

    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError> {
        match self.kind {
            Kind::Encode | Kind::Decode | Kind::Key => {
                self.make_records()?;
                let mut total = 0u64;
                for (labels, props) in &self.records {
                    let mut out = Vec::new();
                    encode_record(labels, props, &mut out).or_fail("encode")?;
                    let (l2, p2) = decode_record(&out)
                        .ok_or_else(|| wrong("a record that does not decode"))?;
                    if &l2 != labels || &p2 != props {
                        return Err(wrong("a record decodes to other labels or properties"));
                    }
                    total += out.len() as u64;
                    self.lens.push(out.len() as u64);
                    self.counts.push(props.len() as u64);
                    self.encoded.push(out);
                }
                if self.kind == Kind::Key {
                    self.values = self
                        .records
                        .iter()
                        .flat_map(|(_, p)| p.iter().map(|(_, v)| v.clone()))
                        .collect();
                    self.lens.clear();
                    let mut prev: Option<(Vec<u8>, &Value)> = None;
                    for v in &self.values {
                        let mut out = Vec::new();
                        encode_key(v, &mut out);
                        // Order preservation for integers, checked pairwise.
                        if let (Some((pk, Value::Int(a))), Value::Int(b)) = (&prev, v)
                            && (a < b) != (pk.as_slice() < out.as_slice())
                            && a != b
                        {
                            return Err(wrong("integer key encodings out of order"));
                        }
                        self.lens.push(out.len() as u64);
                        prev = Some((out, v));
                    }
                    let n: u64 = self.lens.iter().sum();
                    cx.run.log(&format!("micro: {n} key bytes"));
                    if self.of != "mixed" {
                        self.check_order()?;
                        return Ok(format!("{} keys of kind {}", self.values.len(), self.of));
                    }
                    return Ok(format!("{} values; integer order kept", self.values.len()));
                }
                cx.run.log(&format!("micro: {total} record bytes"));
                let of = match self.of {
                    "mixed" => String::new(),
                    of => format!(" of kind {of}"),
                };
                Ok(format!(
                    "{RECORDS} records of {} properties{of} round-trip",
                    self.props
                ))
            }
            Kind::Visible => {
                let dir = fresh_dir(cx.env, "db")?;
                let e = Engine::create(
                    &dir,
                    cx.env.storage.clone(),
                    256 << 20,
                    cx.env.sink.clone(),
                    Tuning::no_trigger(),
                )
                .or_fail("create")?;
                let tree = e.create_tree_unlogged().or_fail("create tree")?;
                for v in 1..=self.versions {
                    for chunk in (0..self.keys).collect::<Vec<_>>().chunks(1_000) {
                        let ks: Vec<[u8; 8]> = chunk.iter().map(|i| i.to_be_bytes()).collect();
                        let vs: Vec<[u8; 16]> =
                            chunk.iter().map(|&i| Self::value_of(i, v)).collect();
                        let puts: Vec<Put<'_>> = ks
                            .iter()
                            .zip(&vs)
                            .map(|(k, val)| Put {
                                tree,
                                key: k,
                                value: Some(val),
                                stamp: v,
                            })
                            .collect();
                        e.apply_unlogged(&puts).or_fail("versioned put")?;
                    }
                }
                let mut out = Vec::new();
                for i in 0..self.keys {
                    for v in 1..=self.versions {
                        if !e
                            .get_visible(tree, &i.to_be_bytes(), v, &mut out)
                            .or_fail("snapshot read")?
                            || out != Self::value_of(i, v)
                        {
                            return Err(wrong(format!(
                                "key {i} at snapshot {v} does not read version {v}"
                            )));
                        }
                    }
                }
                self.engine = Some(e);
                self.tree = Some(tree);
                Ok(format!(
                    "{} keys × {} versions: every snapshot reads its version",
                    self.keys, self.versions
                ))
            }
            Kind::Spool | Kind::Map | Kind::Counter => {
                self.before(cx, 1_000)?;
                let d = self.run(cx, 1_000)?;
                self.after(cx, 1_000, d)?;
                Ok(match self.kind {
                    Kind::Counter => "1000 calls counted".to_owned(),
                    _ => format!("1000 entries read back under a {}-byte budget", self.limit),
                })
            }
            Kind::Sort | Kind::Bulk => {
                let dir = fresh_dir(cx.env, "db")?;
                self.engine = Some(
                    Engine::create(
                        &dir,
                        cx.env.storage.clone(),
                        self.cap,
                        cx.env.sink.clone(),
                        Tuning::default(),
                    )
                    .or_fail("create")?,
                );
                self.before(cx, 10_000)?;
                let d = self.run(cx, 10_000)?;
                self.after(cx, 10_000, d)?;
                Ok(format!(
                    "10000 keys sorted{}",
                    if self.kind == Kind::Bulk {
                        " and bulk-built"
                    } else {
                        ""
                    }
                ))
            }
        }
    }

    fn before(&mut self, cx: &Cx<'_>, batch: u64) -> Result<(), TaskError> {
        match self.kind {
            Kind::Spool => {
                let d = fresh_dir(cx.env, "spill")?;
                self.spool = Some(Spool::new(
                    cx.env.storage.clone(),
                    &d,
                    "spool",
                    cx.env.sink.clone(),
                ));
                self.budget = Limit::new(self.limit);
            }
            Kind::Map => {
                let d = fresh_dir(cx.env, "spill")?;
                self.map = Some(Map::new(
                    cx.env.storage.clone(),
                    &d,
                    "map",
                    cx.env.sink.clone(),
                ));
                self.budget = Limit::new(self.limit);
                self.perm = (0..batch).collect();
                let mut rng = ChaCha8Rng::seed_from_u64(batch);
                for i in (1..self.perm.len()).rev() {
                    self.perm.swap(i, rng.random_range(0..=i));
                }
            }
            Kind::Bulk => {
                let sorter = self.sorter_for(batch)?;
                self.sorted = Some(sorter.finish().or_fail("sort finish")?);
            }
            Kind::Counter => {
                if self.recording.is_none() {
                    let r = Recording::new();
                    let s = r.sink();
                    self.recording = Some((r, s));
                }
                self.counter0 = self
                    .recording
                    .as_ref()
                    .map_or(0, |(r, _)| r.counter(COMMITTED));
            }
            _ => {}
        }
        Ok(())
    }

    fn run(&mut self, _cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        match self.kind {
            Kind::Encode => {
                let mut bytes = 0u64;
                for _ in 0..batch {
                    let i = self.next(self.records.len());
                    let (labels, props) = &self.records[i];
                    self.out.clear();
                    encode_record(black_box(labels), black_box(props), &mut self.out)
                        .or_fail("encode")?;
                    bytes += self.out.len() as u64;
                }
                Ok(Done {
                    ops: batch,
                    result: bytes,
                })
            }
            Kind::Decode => {
                let mut props = 0u64;
                for _ in 0..batch {
                    let i = self.next(self.encoded.len());
                    let r = decode_record(black_box(&self.encoded[i]))
                        .ok_or_else(|| wrong("a record that does not decode"))?;
                    props += r.1.len() as u64;
                    black_box(r);
                }
                Ok(Done {
                    ops: batch,
                    result: props,
                })
            }
            Kind::Key => {
                let mut bytes = 0u64;
                for _ in 0..batch {
                    let i = self.next(self.values.len());
                    self.out.clear();
                    encode_key(black_box(&self.values[i]), &mut self.out);
                    bytes += self.out.len() as u64;
                }
                Ok(Done {
                    ops: batch,
                    result: bytes,
                })
            }
            Kind::Visible => {
                let e = self
                    .engine
                    .as_ref()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                let tree = self
                    .tree
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                let mut ok = 0u64;
                let mut out = Vec::with_capacity(16);
                let keys = self.keys;
                for _ in 0..batch {
                    let i = self.at as u64 % keys;
                    self.at = (self.at + 1) % usize::try_from(keys).unwrap_or(usize::MAX);
                    let hit = e
                        .get_visible(tree, black_box(&i.to_be_bytes()), self.at_version, &mut out)
                        .or_fail("snapshot read")?;
                    ok += u64::from(hit && out[8..] == self.at_version.to_be_bytes());
                }
                Ok(Done {
                    ops: batch,
                    result: ok,
                })
            }
            Kind::Spool => {
                let s = self
                    .spool
                    .as_mut()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                let mut row = vec![0u8; self.record];
                for i in 0..batch {
                    row[..8].copy_from_slice(&i.to_le_bytes());
                    s.push(black_box(&row), &mut self.budget)
                        .or_fail("spool push")?;
                }
                let mut ok = 0u64;
                let mut i = 0u64;
                while let Some(r) = s.next(&mut self.budget).or_fail("spool read")? {
                    ok += u64::from(r.len() == row.len() && r[..8] == i.to_le_bytes());
                    i += 1;
                }
                Ok(Done {
                    ops: batch,
                    result: ok,
                })
            }
            Kind::Map => {
                let m = self
                    .map
                    .as_mut()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                for &k in &self.perm {
                    m.insert(
                        black_box(&k.to_be_bytes()),
                        &Self::value_of(k, k),
                        &mut self.budget,
                    )
                    .or_fail("map insert")?;
                }
                Ok(Done {
                    ops: batch,
                    result: batch,
                })
            }
            Kind::Sort => {
                let sorter = self.sorter_for(batch)?;
                let mut sorted = sorter.finish().or_fail("sort finish")?;
                let (mut n, mut ordered) = (0u64, 0u64);
                let mut prev: Option<Vec<u8>> = None;
                while let Some((k, _)) = sorted.next_record().or_fail("sort read")? {
                    ordered += u64::from(prev.as_deref().is_none_or(|p| p <= k));
                    prev = Some(k.to_vec());
                    n += 1;
                }
                Ok(Done {
                    ops: n,
                    result: ordered,
                })
            }
            Kind::Bulk => {
                let mut sorted = self
                    .sorted
                    .take()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                self.n = sorted.len();
                let tree = self
                    .engine()?
                    .bulk_build(&mut sorted)
                    .or_fail("bulk build")?;
                self.tree_built = Some(tree);
                Ok(Done {
                    ops: self.n,
                    result: self.n,
                })
            }
            Kind::Counter => {
                let (_, sink) = self
                    .recording
                    .as_ref()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                let sink: &dyn MetricsSink = black_box(&**sink);
                for _ in 0..batch {
                    sink.counter(COMMITTED, black_box(1));
                }
                Ok(Done {
                    ops: batch,
                    result: batch,
                })
            }
        }
    }

    fn after(&mut self, _cx: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        match self.kind {
            Kind::Encode | Kind::Key => expect_eq(
                "bytes encoded",
                done.result,
                Self::cycle_sum(&self.lens, self.at, batch),
            ),
            Kind::Decode => expect_eq(
                "properties decoded",
                done.result,
                Self::cycle_sum(&self.counts, self.at, batch),
            ),
            Kind::Visible | Kind::Spool => {
                self.spool = None;
                expect_eq("entries with the expected value", done.result, batch)
            }
            Kind::Map => {
                let m = self
                    .map
                    .as_mut()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                let mut v = Vec::new();
                for k in 0..batch {
                    if !m.get(&k.to_be_bytes(), &mut v).or_fail("map get")?
                        || v != Self::value_of(k, k)
                    {
                        return Err(wrong(format!("key {k} does not read back its value")));
                    }
                }
                self.map = None;
                Ok(())
            }
            Kind::Sort => {
                expect_eq("records read back", done.ops, batch)?;
                expect_eq("records in key order", done.result, batch)
            }
            Kind::Bulk => {
                let tree = self
                    .tree_built
                    .take()
                    .ok_or_else(|| TaskError::Fatal("no tree built".into()))?;
                let r = self.engine()?.check().or_fail("integrity check")?;
                if !r.problems.is_empty() {
                    return Err(wrong(format!("integrity check: {:?}", r.problems)));
                }
                let entries = r
                    .trees
                    .iter()
                    .find(|t| t.id == tree.id())
                    .map(|t| t.entries);
                // Keys repeat when an edge repeats (node, type, neighbour)
                // with the same id, which distinct ids exclude.
                expect_eq("entries of the bulk-built tree", entries, Some(batch))
            }
            Kind::Counter => {
                let now = self
                    .recording
                    .as_ref()
                    .map_or(0, |(r, _)| r.counter(COMMITTED));
                expect_eq("counter calls", now - self.counter0, batch)
            }
        }
    }
}
