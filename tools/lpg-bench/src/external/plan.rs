//! The workloads of the comparison and their plan: every operation, its
//! parameters and its order, made once from the dataset files and a seed.
//! Every database runs the same plan; its digest is in each results file,
//! and a report compares only runs with equal digests.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use lpg::Value;
use rand::RngExt as _;
use rand::seq::SliceRandom as _;
use serde_json::{Map, Value as J, json};

use crate::feeds::graph_source::{GraphSource, Table, TableKind};
use crate::micro::queries as layout;
use crate::seeds;
use crate::workloads::snb::{self, Gql, OpType, UpdatePlan};

/// What a run measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Workload {
    /// LDBC SNB Interactive v1: IS1 to IS7, IC1 to IC14, IU1 to IU8.
    Interactive,
    /// LDBC SNB Business Intelligence: BI1 to BI20, without BI15.
    Bi,
    /// BI15 alone, on Neo4j: neither lpg nor Memgraph supports it ([`BI15`]).
    Bi15,
    /// The layout micro-workloads L1 to L5.
    Micro,
    /// The driver against a server that does no work.
    Driver,
}

impl Workload {
    /// Parses a name of the command line.
    ///
    /// # Errors
    ///
    /// Another name.
    pub fn parse(s: &str) -> Result<Workload, String> {
        match s {
            "interactive" => Ok(Workload::Interactive),
            "bi" => Ok(Workload::Bi),
            "bi15" => Ok(Workload::Bi15),
            "micro" => Ok(Workload::Micro),
            "driver" => Ok(Workload::Driver),
            _ => Err(format!(
                "unknown workload {s:?}: interactive, bi, bi15, micro or driver"
            )),
        }
    }

    /// Its name.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Workload::Interactive => "interactive",
            Workload::Bi => "bi",
            Workload::Bi15 => "bi15",
            Workload::Micro => "micro",
            Workload::Driver => "driver",
        }
    }

    /// The `graph.source` loaded by default; `None` for a generated graph.
    #[must_use]
    pub fn source(self) -> Option<&'static str> {
        match self {
            Workload::Interactive => Some("snb:quick"),
            Workload::Bi | Workload::Bi15 => Some("snb-bi:monster"),
            Workload::Micro | Workload::Driver => None,
        }
    }

    /// The indexes that every database gets: `(label, property)`. For the
    /// SNB workloads, those of LDBC's reference implementation (`indices.cypher`
    /// of both repositories), as `algs/bolt/reads.alg`.
    #[must_use]
    pub fn indexes(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Workload::Interactive => &SNB_INDEXES,
            Workload::Bi | Workload::Bi15 => &BI_INDEXES,
            Workload::Micro => &[("N", "id")],
            Workload::Driver => &[],
        }
    }
}

const SNB_INDEXES: [(&str, &str); 15] = [
    ("City", "id"),
    ("Comment", "id"),
    ("Country", "id"),
    ("Forum", "id"),
    ("Message", "id"),
    ("Organisation", "id"),
    ("Person", "id"),
    ("Post", "id"),
    ("Tag", "id"),
    ("Country", "name"),
    ("Tag", "name"),
    ("TagClass", "name"),
    ("Message", "creationDate"),
    ("Post", "creationDate"),
    ("Person", "firstName"),
];

/// Of `snb-bi`'s `indices.cypher`, all but the one on `KNOWS.creationDate`:
/// no database gets an index of edges.
const BI_INDEXES: [(&str, &str); 16] = {
    let mut all = [("Forum", "creationDate"); 16];
    let mut i = 0;
    while i < SNB_INDEXES.len() {
        all[i] = SNB_INDEXES[i];
        i += 1;
    }
    all
};

/// The query language of a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// lpg.
    Gql,
    /// Neo4j's Cypher 5.
    Cypher,
    /// Memgraph's Cypher.
    Memgraph,
}

/// The text of a query for one dialect, or why there is none.
pub type Text = Result<String, String>;

/// One query of a workload.
#[derive(Debug, Clone)]
pub struct Query {
    /// `IS1`, `BI20`, `L3 hub`, ….
    pub name: String,
    gql: Text,
    cypher: Text,
    memgraph: Text,
    /// Whether the rows have an order that the query defines.
    pub ordered: bool,
    /// How many of the first columns are compared; 0 for all. The others are
    /// sort keys that only lpg returns.
    pub first: usize,
    /// The columns compared, by name; empty for all, by position.
    pub columns: &'static [&'static str],
    /// Columns whose lists have no defined order.
    pub sets: &'static [&'static str],
}

impl Query {
    fn same(name: impl Into<String>, text: impl Into<String>) -> Query {
        let text: Text = Ok(text.into());
        Query {
            name: name.into(),
            gql: text.clone(),
            cypher: text.clone(),
            memgraph: text,
            ordered: true,
            first: 0,
            columns: &[],
            sets: &[],
        }
    }

    /// Its text in `d`.
    ///
    /// # Errors
    ///
    /// Why `d` has none.
    pub fn text(&self, d: Dialect) -> Result<&str, &str> {
        match d {
            Dialect::Gql => &self.gql,
            Dialect::Cypher => &self.cypher,
            Dialect::Memgraph => &self.memgraph,
        }
        .as_deref()
        .map_err(String::as_str)
    }
}

/// A read operation: one autocommit statement.
#[derive(Debug, Clone)]
pub struct Read {
    /// Its index in [`Plan::queries`].
    pub query: usize,
    /// Its parameters, tagged as `compare3/driver/main.go` reads them.
    pub params: Map<String, J>,
    /// The canonical text of the right result, when it is known without a
    /// database.
    pub expect: Option<String>,
}

/// A statement and its parameters.
pub type Step = (String, Map<String, J>);

/// The statements of a write in one dialect and what they create.
#[derive(Debug, Clone)]
pub struct Steps {
    /// In order.
    pub statements: Vec<Step>,
    /// Nodes and edges created; not used for a batch, whose effect is not
    /// known before it ran.
    pub creates: (u64, u64),
}

/// The phases that maintain what BI19 and BI20 precompute: `build` once
/// after the load, `project` at every start of a server that keeps it in
/// memory only, `clean` before the writes and `rebuild` after them.
pub const STAGES: [&str; 4] = ["build", "project", "clean", "rebuild"];

/// The statements of each of [`STAGES`]; each commits alone.
pub type Stages = [Vec<Step>; 4];

/// A write operation: one explicit transaction, or a batch, whose statements
/// commit one by one.
#[derive(Debug, Clone)]
pub struct Write {
    /// Whether it is a batch.
    pub batch: bool,
    /// Its index in [`Plan::queries`].
    pub query: usize,
    /// For lpg.
    pub gql: Steps,
    /// For Neo4j and Memgraph.
    pub cypher: Steps,
}

/// What a run does, the same for every database.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The workload.
    pub workload: Workload,
    /// Its queries.
    pub queries: Vec<Query>,
    /// Its reads, each once.
    pub reads: Vec<Read>,
    /// Its writes, for all iterations, in order.
    pub writes: Vec<Write>,
    /// Its precomputation, by [`Dialect`] in order of declaration.
    pub stages: [Stages; 3],
    /// What the plan leaves out, for the results file.
    pub notes: Vec<String>,
}

/// The sizes of a plan.
#[derive(Debug, Clone, Copy)]
pub struct Sizes {
    /// The root seed.
    pub seed: u64,
    /// Parameter sets per read query.
    pub params: usize,
    /// Write operations of the whole run; daily batches for BI.
    pub writes: usize,
}

const COMPARE3: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/compare3/queries");
const ALGS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/algs");

fn read_text(path: &Path) -> Text {
    std::fs::read_to_string(path)
        .map(|t| t.trim_end().to_owned())
        .map_err(|e| format!("no translation: {}: {e}", path.display()))
}

/// `name`'s Cypher and Memgraph texts: Memgraph runs the reference unless
/// `memgraph/<name>.cypher` replaces it.
fn cypher_texts(reference: &Path, variants: &Path, name: &str) -> (Text, Text) {
    let file = format!("{name}.cypher");
    let cypher = read_text(&reference.join(&file));
    let own = variants.join(&file);
    let memgraph = if own.is_file() {
        read_text(&own)
    } else {
        cypher.clone()
    };
    (cypher, memgraph)
}

/// The parameters that `text` names, of `all`: the reference statements name
/// fewer than an update operation has.
fn used(text: &str, all: &Map<String, J>) -> Map<String, J> {
    let names: BTreeSet<&str> = text
        .split('$')
        .skip(1)
        .map(|t| {
            let end = t
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(t.len());
            &t[..end]
        })
        .collect();
    all.iter()
        .filter(|(k, _)| names.contains(k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// An lpg parameter value as the job file holds it.
fn json_of(v: &Value) -> Result<J, String> {
    Ok(match v {
        Value::Null => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Int(i) => J::from(*i),
        Value::Float(f) => json!({ "$float": f }),
        Value::String(s) => J::String(s.to_string()),
        Value::Date(d) => json!({ "$date": d.to_string() }),
        Value::List(l) => J::Array(l.iter().map(json_of).collect::<Result<_, _>>()?),
        other => return Err(format!("the parameter {other:?} has no job form")),
    })
}

fn json_params(p: &lpg::Parameters) -> Result<Map<String, J>, String> {
    p.iter()
        .map(|(k, v)| Ok((k.clone(), json_of(v)?)))
        .collect()
}

/// `n` distinct values of `from`, in a random order that depends only on the
/// seed, the label and the values.
fn sample(from: &BTreeSet<i64>, n: usize, seed: u64, label: &str) -> Vec<i64> {
    let all: Vec<i64> = from.iter().copied().collect();
    let mut rng = seeds::stream(seed, label);
    let mut taken = BTreeSet::new();
    let mut out = Vec::new();
    while out.len() < n.min(all.len()) {
        let i = rng.random_range(0..all.len());
        if taken.insert(i) {
            out.push(all[i]);
        }
    }
    out
}

/// The integers in the first column of `t` whose header starts with
/// `column`.
fn ids(g: &GraphSource, t: &Table, column: &str) -> Result<Vec<i64>, String> {
    let at = t
        .header
        .iter()
        .position(|h| h.contains(column))
        .ok_or_else(|| format!("{}: no {column} column in {:?}", t.file, t.header))?;
    let path = g.dir.join(&t.file);
    let mut r = csv::Reader::from_path(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    for row in r.records() {
        let row = row.map_err(|e| format!("{}: {e}", path.display()))?;
        let id = row.get(at).unwrap_or_default();
        out.push(
            id.parse()
                .map_err(|e| format!("{}: {id:?}: {e}", path.display()))?,
        );
    }
    Ok(out)
}

fn labelled<'a>(g: &'a GraphSource, label: &'a str) -> impl Iterator<Item = &'a Table> {
    g.tables.iter().filter(move |t| {
        t.rows > 0 && matches!(&t.kind, TableKind::Nodes(l) if l.iter().any(|l| l == label))
    })
}

fn typed<'a>(g: &'a GraphSource, ty: &'a str) -> impl Iterator<Item = &'a Table> {
    g.tables
        .iter()
        .filter(move |t| t.rows > 0 && matches!(&t.kind, TableKind::Edges(e) if e == ty))
}

/// The seven short reads take their identifiers from the loaded files: the
/// official ones mostly name messages that a later update inserts.
fn interactive(g: &GraphSource, datasets: &Path, sizes: Sizes) -> Result<Plan, String> {
    let gql = Gql::read(&Path::new(ALGS).join("ldbc-snb/snb.tasks"))?;
    let sets = Path::new(COMPARE3).join("interactive");
    let (reference, variants) = (sets.join("cypher"), sets.join("memgraph"));
    let names = (1..=7)
        .map(|n| format!("IS{n}"))
        .chain((1..=14).map(|n| format!("IC{n}")))
        .chain((1..=8).map(|n| format!("IU{n}")));
    let queries: Vec<Query> = names
        .map(|name| {
            let (cypher, memgraph) = cypher_texts(&reference, &variants, &name);
            let mut q = Query {
                gql: gql
                    .get(&name)
                    .map(str::to_owned)
                    .map_err(|e| format!("no translation: {e}")),
                cypher,
                memgraph,
                ordered: true,
                first: 0,
                columns: &[],
                sets: &[],
                name,
            };
            match q.name.as_str() {
                // Lists collected in no defined order.
                "IC1" => {
                    q.sets = &[
                        "friendEmails",
                        "friendLanguages",
                        "friendUniversities",
                        "friendCompanies",
                    ];
                }
                "IC12" => q.sets = &["tagNames"],
                // lpg returns its sort keys as further columns.
                "IC4" => q.columns = &["tagName", "postCount"],
                "IC5" => q.columns = &["forumName", "postCount"],
                // Paths of equal weight have no defined order.
                "IC14" => q.ordered = false,
                _ => {}
            }
            q
        })
        .collect();
    let at = |name: &str| -> Result<usize, String> {
        queries
            .iter()
            .position(|q| q.name == name)
            .ok_or_else(|| format!("no query {name}"))
    };

    let mut persons = BTreeSet::new();
    for t in labelled(g, "Person") {
        persons.extend(ids(g, t, ":ID")?);
    }
    let mut messages = BTreeSet::new();
    for t in labelled(g, "Message") {
        messages.extend(ids(g, t, ":ID")?);
    }
    let mut answered = BTreeSet::new();
    for t in typed(g, "REPLY_OF") {
        answered.extend(ids(g, t, ":END_ID")?);
    }
    let mut reads = Vec::new();
    for n in 1..=7u8 {
        let name = format!("IS{n}");
        let (param, from) = match n {
            1..=3 => ("personId", &persons),
            4..=6 => ("messageId", &messages),
            _ => ("messageId", &answered),
        };
        for id in sample(from, sizes.params, sizes.seed, &format!("compare3/{name}")) {
            reads.push(Read {
                query: at(&name)?,
                params: Map::from_iter([(param.to_owned(), J::from(id))]),
                expect: None,
            });
        }
    }

    // The complex reads take the official parameters, in file order, of the
    // persons that the graph has before any update.
    let file = g
        .params
        .clone()
        .ok_or_else(|| format!("{} names no validation file", g.name))?;
    let text = std::fs::File::open(&file).map_err(|e| format!("open {}: {e}", file.display()))?;
    let mut complex: BTreeMap<u8, Vec<Map<String, J>>> = BTreeMap::new();
    for (i, line) in std::io::BufRead::lines(std::io::BufReader::new(text)).enumerate() {
        let line = line.map_err(|e| format!("{}: {e}", file.display()))?;
        if line.trim().is_empty() {
            continue;
        }
        let op = snb::parse_line(&line, i as u64 + 1, false)?;
        let OpType::Complex(n) = op.ty else { continue };
        let of = complex.entry(n).or_default();
        if of.len() == sizes.params {
            continue;
        }
        let p = json_params(&snb::params_of(op.ty, &op.op)?)?;
        let known = ["personId", "person1Id", "person2Id"].iter().all(|k| {
            p.get(*k)
                .is_none_or(|v| v.as_i64().is_some_and(|id| persons.contains(&id)))
        });
        if known && !of.contains(&p) {
            of.push(p);
        }
    }
    let mut notes = Vec::new();
    for n in 1..=14u8 {
        let found = complex.remove(&n).unwrap_or_default();
        if found.len() < sizes.params {
            notes.push(format!(
                "IC{n}: {} parameter sets of the validation file name persons of the loaded \
                 graph, {} asked",
                found.len(),
                sizes.params
            ));
        }
        for params in found {
            reads.push(Read {
                query: at(&format!("IC{n}"))?,
                params,
                expect: None,
            });
        }
    }

    let writes = if sizes.writes == 0 {
        Vec::new()
    } else {
        let stream = snb::read_stream(&stream_dir(g, datasets)?)?;
        if stream.events.len() < sizes.writes {
            return Err(format!(
                "the update streams have {} operations, {} asked",
                stream.events.len(),
                sizes.writes
            ));
        }
        stream
            .events
            .iter()
            .take(sizes.writes)
            .enumerate()
            .map(|(i, (ty, op))| {
                let query = at(&ty.code())?;
                let what = format!("update {i}");
                let plan = UpdatePlan::new(&gql, *ty, op, &what).map_err(|e| e.to_string())?;
                let (steps, creates) = plan.steps();
                let statements = steps
                    .into_iter()
                    .map(|(t, p)| Ok((t.to_owned(), json_params(p)?)))
                    .collect::<Result<_, String>>()?;
                let text = queries[query].cypher.clone()?;
                let mut all = op.clone();
                // The driver's key, and the reference implementation's.
                if let Some(ip) = all.get("locationIp").cloned() {
                    all.insert("locationIP".to_owned(), ip);
                }
                // lpg stores a friendship in both directions (IU8).
                let cypher = if *ty == OpType::Update(8) {
                    (creates.0, 1)
                } else {
                    creates
                };
                Ok(Write {
                    batch: false,
                    query,
                    gql: Steps {
                        statements,
                        creates,
                    },
                    cypher: Steps {
                        statements: vec![(text.clone(), used(&text, &all))],
                        creates: cypher,
                    },
                })
            })
            .collect::<Result<_, String>>()?
    };
    notes.push(
        "every read query runs equally often; this is not LDBC's official operation mix".to_owned(),
    );
    Ok(Plan {
        workload: Workload::Interactive,
        queries,
        reads,
        writes,
        stages: Default::default(),
        notes,
    })
}

/// The directory of the update streams of the SNB source `g`.
fn stream_dir(g: &GraphSource, datasets: &Path) -> Result<PathBuf, String> {
    let part = g.name.split_once(':').map_or("", |(_, p)| p);
    let sf = snb::scale(part).map_err(|e| e.to_string())?;
    let leaf = format!("social_network-sf{sf}-CsvComposite-LongDateFormatter");
    let extract = datasets.join("prepared/extract");
    let mut found: Vec<PathBuf> = std::fs::read_dir(&extract)
        .map_err(|e| format!("list {}: {e}", extract.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path().join(&leaf))
        .filter(|d| d.join("updateStream_0_0_person.csv").is_file())
        .collect();
    found.sort();
    match found.as_slice() {
        [one] => Ok(one.clone()),
        _ => Err(format!(
            "{} directories {leaf} with update streams under {}, 1 expected",
            found.len(),
            extract.display()
        )),
    }
}

/// Why BI15 is in no comparison (user decision of 2026-12-25). It projects a
/// graph of one fixed name, so that two connections cannot run it at once.
const BI15: &str = "BI15: not supported by lpg: it needs a cheapest path over weights that the \
     query computes, and lpg refuses the record constructor (feature GV45) of an equivalent CALL; \
     nor by Memgraph without its MAGE library; the workload bi15 measures it on Neo4j alone";

/// BI1 to BI20 with the parameters of LDBC's files: `bi-<n>.csv`, or
/// `bi-<n>a.csv` and `bi-<n>b.csv` for the queries with two variants, each
/// with the header `name:TYPE|…`. A write is a daily batch of LDBC's
/// inserts and deletes.
/// `workload` is `bi`, or `bi15` for BI15 alone.
fn bi(workload: Workload, g: &GraphSource, datasets: &Path, sizes: Sizes) -> Result<Plan, String> {
    let alone = workload == Workload::Bi15;
    let algs = Path::new(ALGS).join("ldbc-bi");
    let gql = Gql::read(&algs.join("bi.tasks"))?;
    let reference = algs.join("cypher");
    let variants = Path::new(COMPARE3).join("bi/memgraph");
    let dir = g
        .params
        .clone()
        .ok_or_else(|| format!("{} names no parameter directory", g.name))?;
    let mut queries = Vec::new();
    let mut reads = Vec::new();
    let mut notes = vec![
        BI15.to_owned(),
        "the reference's index on KNOWS.creationDate is left out for every database".to_owned(),
    ];
    for n in (1..=20).filter(|n| (*n == 15) == alone) {
        let name = format!("BI{n}");
        let (cypher, mut memgraph) = cypher_texts(&reference, &variants, &name);
        if alone {
            memgraph = Err(BI15.to_owned());
        }
        let mut found = false;
        for variant in ["", "a", "b"] {
            let file = dir.join(format!("bi-{n}{variant}.csv"));
            if !file.is_file() {
                continue;
            }
            found = true;
            for params in bi_parameters(&file, sizes.params)? {
                reads.push(Read {
                    query: queries.len(),
                    params,
                    expect: None,
                });
            }
            queries.push(Query {
                name: format!("{name}{variant}"),
                gql: gql
                    .get(&name)
                    .map(str::to_owned)
                    .map_err(|e| format!("no translation: {e}")),
                cypher: cypher.clone(),
                memgraph: memgraph.clone(),
                ordered: true,
                // `bi.tasks`: "Compare the first 3 columns of BI8 and of
                // BI16."
                first: if matches!(n, 8 | 16) { 3 } else { 0 },
                columns: &[],
                sets: &[],
            });
        }
        if !found {
            notes.push(format!(
                "{name}: not run: no parameter file in {}",
                dir.display()
            ));
        }
    }
    if alone {
        return Ok(Plan {
            workload,
            queries,
            reads,
            writes: Vec::new(),
            stages: Default::default(),
            notes,
        });
    }
    let mut persons = BTreeSet::new();
    for t in labelled(g, "Person") {
        persons.extend(ids(g, t, ":ID")?);
    }
    let mut writes = Vec::new();
    if sizes.writes > 0 {
        let root = batch_root(datasets)?;
        for date in batch_dates(&root, sizes.writes)? {
            let (steps, inserted) = batch(&algs, &root, &date)?;
            persons.extend(inserted);
            let [gql, cypher] = steps.map(|statements| Steps {
                statements,
                creates: (0, 0),
            });
            writes.push(Write {
                batch: true,
                query: queries.len(),
                gql,
                cypher,
            });
        }
    }
    queries.push(Query::same(
        "batch",
        "the statements of algs/ldbc-bi/updates.tasks or cypher/updates/",
    ));
    let persons: Vec<i64> = persons.into_iter().collect();
    let stages = bi_stages(&algs, &variants, &persons)?;
    queries.push(Query::same(
        PRECOMPUTE,
        "the statements that BI19 and BI20 need: algs/ldbc-bi/precompute.tasks, \
         algs/ldbc-bi/cypher/precompute/ or compare3/queries/bi/memgraph/precompute/",
    ));
    Ok(Plan {
        workload,
        queries,
        reads,
        writes,
        stages,
        notes,
    })
}

/// The name of the query that stands for the statements of [`STAGES`].
pub const PRECOMPUTE: &str = "precompute";

/// The persons of one precomputation statement of lpg, as the task
/// `BiPrecompute` has it.
const PERSONS: usize = 64;

/// The precomputation of BI19 and BI20. lpg and Memgraph store it; Neo4j's
/// Graph Data Science library, which the reference uses, projects it into
/// memory. `persons` may name some that a batch has deleted or has not yet
/// inserted: the statements look each one up.
fn bi_stages(algs: &Path, variants: &Path, persons: &[i64]) -> Result<[Stages; 3], String> {
    let tasks = tasks(&algs.join("precompute.tasks"))?;
    let for_persons = |drop: bool| -> Vec<Step> {
        tasks
            .iter()
            // The others return the persons and the largest weight.
            .filter(|(c, _)| !matches!(c.as_str(), "PRE_PERSONS" | "PRE20_MAX"))
            .filter(|(c, _)| c.contains("_DROP_") == drop)
            .flat_map(|(_, text)| {
                persons.chunks(PERSONS).map(move |ids| {
                    let p = Map::from_iter([("personIds".to_owned(), J::from(ids))]);
                    (text.clone(), p)
                })
            })
            .collect()
    };
    let files = |dir: &Path, names: &[&str]| -> Result<Vec<Step>, String> {
        names
            .iter()
            .map(|n| Ok((read_text(&dir.join(format!("{n}.cypher")))?, Map::new())))
            .collect()
    };
    let project = files(
        &algs.join("cypher/precompute"),
        &["BI19-drop", "BI19-create", "BI20-drop", "BI20-create"],
    )?;
    let memgraph = variants.join("precompute");
    let store = files(&memgraph, &["BI19-create", "BI20-create"])?;
    let build = for_persons(false);
    Ok([
        [build.clone(), Vec::new(), for_persons(true), build],
        [Vec::new(), project.clone(), Vec::new(), project],
        [
            store.clone(),
            Vec::new(),
            files(&memgraph, &["BI19-drop", "BI20-drop"])?,
            store,
        ],
    ])
}

/// The categories and statements of a task file, in its order.
fn tasks(path: &Path) -> Result<Vec<(String, String)>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(crate::feeds::query_maker::parse_tasks(&text)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .into_iter()
        .map(|e| (e.category, e.gql))
        .collect())
}

/// The directory of the BI data set that holds the daily batches.
fn batch_root(datasets: &Path) -> Result<PathBuf, String> {
    let extract = datasets.join("prepared/extract");
    let mut found = Vec::new();
    let mut level = vec![extract.clone()];
    // The archive has its data at most five levels below its own directory,
    // which is one below `extract`.
    for _ in 0..7 {
        let mut next = Vec::new();
        for d in level {
            if d.join("inserts/dynamic").is_dir() && d.join("deletes/dynamic").is_dir() {
                found.push(d);
            } else {
                next.extend(children(&d)?.into_iter().filter(|p| p.is_dir()));
            }
        }
        level = next;
    }
    match found.as_slice() {
        [one] => Ok(one.clone()),
        _ => Err(format!(
            "{} directories with inserts/dynamic and deletes/dynamic under {}, 1 expected",
            found.len(),
            extract.display()
        )),
    }
}

/// The entries of a directory, sorted.
fn children(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let at = |e: std::io::Error| format!("list {}: {e}", dir.display());
    let mut out = std::fs::read_dir(dir)
        .map_err(at)?
        .map(|e| e.map(|e| e.path()).map_err(at))
        .collect::<Result<Vec<_>, _>>()?;
    out.sort();
    Ok(out)
}

/// The first `n` days that have a batch: the names `batch_id=<date>`.
fn batch_dates(root: &Path, n: usize) -> Result<Vec<String>, String> {
    let mut dates = BTreeSet::new();
    for kind in ["inserts/dynamic", "deletes/dynamic"] {
        for entity in children(&root.join(kind))? {
            dates.extend(children(&entity)?.iter().filter_map(|d| {
                let name = d.file_name()?.to_str()?;
                name.starts_with("batch_id=").then(|| name.to_owned())
            }));
        }
    }
    if dates.len() < n {
        return Err(format!(
            "{} has {} daily batches, {n} asked",
            root.display(),
            dates.len()
        ));
    }
    Ok(dates.into_iter().take(n).collect())
}

/// The rows of one statement of a batch, as the task `BiBatch` has it. A
/// file of more rows is several statements, for every database.
const BATCH_ROWS: usize = 1000;

/// The columns of the files of `category` as lpg's statements name them,
/// `-` for one they do not read.
fn batch_columns(category: &str) -> &'static str {
    match category {
        "INS_Comment" => {
            "creationDate:DATETIME id:ID locationIP:STRING browserUsed:STRING content:STRING \
             length:INT"
        }
        "INS_Forum" => "creationDate:DATETIME id:ID title:STRING",
        "INS_Person" => {
            "creationDate:DATETIME id:ID firstName:STRING lastName:STRING gender:STRING \
             birthday:DAY locationIP:STRING browserUsed:STRING speaks:STRING[] email:STRING[]"
        }
        "INS_Post" => {
            "creationDate:DATETIME id:ID imageFile:STRING locationIP:STRING browserUsed:STRING \
             language:STRING content:STRING length:INT"
        }
        "INS_Person_studyAt_University" => {
            "creationDate:DATETIME startId:ID endId:ID classYear:INT"
        }
        "INS_Person_workAt_Company" => "creationDate:DATETIME startId:ID endId:ID workFrom:INT",
        "DEL_Forum_hasMember_Person"
        | "DEL_Person_knows_Person"
        | "DEL_Person_likes_Comment"
        | "DEL_Person_likes_Post" => "- startId:ID endId:ID",
        c if c.starts_with("DEL_") => "- id:ID",
        _ => "creationDate:DATETIME startId:ID endId:ID",
    }
}

/// A row of a batch file as the record that lpg's statement reads.
fn batch_record(columns: &str, row: &[String]) -> Result<J, String> {
    let mut out = Map::new();
    let mut fields = row.iter();
    for column in columns.split(' ') {
        let v = fields
            .next()
            .ok_or_else(|| format!("{row:?} has fewer columns than {columns:?}"))?;
        let Some((name, ty)) = column.split_once(':') else {
            continue;
        };
        let v = match (v.as_str(), ty) {
            // As in the initial load of every database.
            ("", _) => J::Null,
            (v, "DAY") => json!({ "$date": v }),
            (v, ty) => bi_value(ty, v)?,
        };
        out.insert(name.to_owned(), v);
    }
    Ok(J::Object(out))
}

/// The reference's statement with the rows as a parameter: every database
/// gets the rows from the client, so that none reads a file of its own.
fn unwound(text: &str) -> Result<String, String> {
    let mut found = 0;
    let lines: Vec<&str> = text
        .lines()
        .map(|l| {
            if l.starts_with("LOAD CSV ") {
                found += 1;
                "UNWIND $rows AS row"
            } else {
                l
            }
        })
        .collect();
    if found == 1 {
        Ok(lines.join("\n"))
    } else {
        Err(format!("{found} lines LOAD CSV, 1 expected, in {text}"))
    }
}

/// The rows of a file of a batch, which is delimited by `|` and has no
/// header.
fn batch_rows(path: &Path) -> Result<Vec<Vec<String>>, String> {
    let at = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let bytes = if path.extension().is_some_and(|e| e == "gz") {
        let out = std::process::Command::new("gzip")
            .arg("-dc")
            .arg(path)
            .output()
            .map_err(|e| at(&e))?;
        if !out.status.success() {
            return Err(at(&format!("gzip: {}", out.status)));
        }
        out.stdout
    } else {
        std::fs::read(path).map_err(|e| at(&e))?
    };
    csv::ReaderBuilder::new()
        .delimiter(b'|')
        .has_headers(false)
        .from_reader(bytes.as_slice())
        .records()
        .map(|r| {
            r.map(|r| r.iter().map(str::to_owned).collect())
                .map_err(|e| at(&e))
        })
        .collect()
}

/// The statements of the batch `date` in GQL and in Cypher, in the order of
/// the reference, which is the order of `updates.tasks`; and the persons it
/// inserts.
fn batch(algs: &Path, root: &Path, date: &str) -> Result<([Vec<Step>; 2], Vec<i64>), String> {
    let (mut gql, mut cypher, mut persons) = (Vec::new(), Vec::new(), Vec::new());
    for (category, text) in tasks(&algs.join("updates.tasks"))? {
        let (kind, prefix, entity) = match category.split_once('_') {
            Some(("INS", e)) => ("inserts", "ins", e),
            // lpg deletes a person with three statements, the reference
            // with one.
            Some(("DEL", "Person_messages" | "Person_forums")) => ("deletes", "", "Person"),
            Some(("DEL", e)) => ("deletes", "del", e),
            _ => return Err(format!("updates.tasks: unknown category {category}")),
        };
        let dir = root.join(kind).join("dynamic").join(entity).join(date);
        // Not every entity changes every day.
        if !dir.is_dir() {
            continue;
        }
        let reference = if prefix.is_empty() {
            None
        } else {
            let file = format!("cypher/updates/{prefix}-{entity}.cypher");
            Some(unwound(&read_text(&algs.join(file))?)?)
        };
        for file in children(&dir)? {
            let name = file.to_string_lossy();
            if !(name.ends_with(".csv") || name.ends_with(".csv.gz")) {
                continue;
            }
            for rows in batch_rows(&file)?.chunks(BATCH_ROWS) {
                let records: Vec<J> = rows
                    .iter()
                    .map(|r| batch_record(batch_columns(&category), r))
                    .collect::<Result<_, _>>()
                    .map_err(|e| format!("{}: {e}", file.display()))?;
                if category == "INS_Person" {
                    persons.extend(records.iter().filter_map(|r| r["id"].as_i64()));
                }
                let step = |text: &str, rows: J| {
                    (text.to_owned(), Map::from_iter([("rows".to_owned(), rows)]))
                };
                gql.push(step(&text, J::Array(records)));
                if let Some(text) = &reference {
                    let texts = rows
                        .iter()
                        .map(|r| {
                            r.iter()
                                .map(|f| match f.as_str() {
                                    "" => J::Null,
                                    f => J::from(f),
                                })
                                .collect::<J>()
                        })
                        .collect();
                    cypher.push(step(text, texts));
                }
            }
        }
    }
    if gql.is_empty() {
        return Err(format!("{date}: no file in {}", root.display()));
    }
    Ok(([gql, cypher], persons))
}

/// The first `n` parameter sets of a BI parameter file, typed as LDBC's
/// `queries.py` types them (`cast_parameter_to_driver_input`).
fn bi_parameters(file: &Path, n: usize) -> Result<Vec<Map<String, J>>, String> {
    let at = |e: String| format!("{}: {e}", file.display());
    let mut r = csv::ReaderBuilder::new()
        .delimiter(b'|')
        .from_path(file)
        .map_err(|e| at(e.to_string()))?;
    let header: Vec<(String, String)> = r
        .headers()
        .map_err(|e| at(e.to_string()))?
        .iter()
        .map(|h| {
            h.split_once(':')
                .map(|(k, t)| (k.to_owned(), t.to_owned()))
                .ok_or_else(|| at(format!("the column {h:?} is not name:TYPE")))
        })
        .collect::<Result<_, _>>()?;
    r.records()
        .take(n)
        .map(|row| {
            let row = row.map_err(|e| at(e.to_string()))?;
            header
                .iter()
                .zip(row.iter())
                .map(|((k, ty), v)| Ok((k.clone(), bi_value(ty, v).map_err(at)?)))
                .collect()
        })
        .collect()
}

fn bi_value(ty: &str, v: &str) -> Result<J, String> {
    let int = |s: &str| {
        s.parse::<i64>()
            .map(J::from)
            .map_err(|e| format!("{s:?}: {e}"))
    };
    match ty {
        "ID" | "INT" | "INT32" | "INT64" | "LONG" => int(v),
        "ID[]" | "INT[]" | "INT32[]" | "INT64[]" => v
            .split(';')
            .map(int)
            .collect::<Result<_, _>>()
            .map(J::Array),
        "STRING" => Ok(J::from(v)),
        "STRING[]" => Ok(v.split(';').map(J::from).collect()),
        "FLOAT" | "FLOAT32" | "FLOAT64" => v
            .parse::<f64>()
            .map(|f| json!({ "$float": f }))
            .map_err(|e| format!("{v:?}: {e}")),
        "BOOLEAN" => v
            .parse::<bool>()
            .map(J::from)
            .map_err(|e| format!("{v:?}: {e}")),
        // LDBC's `queries.py` sends a date as its midnight in UTC, because the
        // queries compare it with date-times.
        "DATE" => Ok(json!({ "$datetime": format!("{v}T00:00:00.000+00:00") })),
        "DATETIME" => Ok(json!({ "$datetime": v })),
        _ => Err(format!("unknown parameter type {ty:?}")),
    }
}

/// L1 to L5 on the generated layout graph, with results counted from its
/// edges.
fn micro(sizes: Sizes) -> Result<Plan, String> {
    let edges = layout::layout_edges();
    let (_, hub, low) = layout::layout_starts(&edges).ok_or("no node of out-degree 1")?;
    let dir = Path::new(COMPARE3).join("micro/cypher");
    let mut queries = Vec::new();
    let mut reads = Vec::new();
    for (name, gql) in [
        ("L1", layout::L1),
        ("L2", layout::L2),
        ("L3", layout::L3),
        ("L4", layout::L4),
    ] {
        let cypher = read_text(&dir.join(format!("{name}.cypher")))?;
        for (kind, start) in [("hub", hub), ("low", low)] {
            let count = match name {
                "L1" => edges.iter().filter(|e| e.0 == start).count(),
                "L2" => edges.iter().filter(|e| e.0 == start && e.2 == 2).count(),
                "L3" => layout::trail_ends(&edges, start, 2).len(),
                _ => layout::trail_ends(&edges, start, 3).len(),
            };
            reads.push(Read {
                query: queries.len(),
                params: Map::from_iter([("s".to_owned(), J::from(start))]),
                expect: Some(format!("i{count}")),
            });
            queries.push(Query {
                gql: Ok(gql.to_owned()),
                ..Query::same(format!("{name} {kind}"), cypher.clone())
            });
        }
    }
    let cypher = read_text(&dir.join("L5.cypher"))?;
    let params = Map::from_iter([
        ("s".to_owned(), J::from(low)),
        ("t".to_owned(), J::from(hub)),
    ]);
    let steps = |text: &str| Steps {
        statements: vec![(text.to_owned(), params.clone())],
        creates: (0, 1),
    };
    let write = Write {
        batch: false,
        query: queries.len(),
        gql: steps(layout::L5),
        cypher: steps(&cypher),
    };
    queries.push(Query {
        gql: Ok(layout::L5.to_owned()),
        ..Query::same("L5", cypher)
    });
    Ok(Plan {
        workload: Workload::Micro,
        queries,
        reads,
        writes: vec![write; sizes.writes],
        stages: Default::default(),
        notes: Vec::new(),
    })
}

/// The driver against the null server: results of one value, of a typical
/// short read, and of more records than one fetch.
fn driver() -> Plan {
    let shapes = [(1, 1), (20, 8), (1000, 4), (5000, 4)];
    Plan {
        workload: Workload::Driver,
        queries: shapes
            .iter()
            .map(|(rows, fields)| {
                Query::same(format!("{rows}x{fields}"), format!("null {rows} {fields}"))
            })
            .collect(),
        reads: (0..shapes.len())
            .map(|query| Read {
                query,
                params: Map::new(),
                expect: None,
            })
            .collect(),
        writes: Vec::new(),
        stages: Default::default(),
        notes: Vec::new(),
    }
}

impl Plan {
    /// Builds the plan of `workload` over `source`.
    ///
    /// # Errors
    ///
    /// A missing or malformed query, dataset or parameter file.
    pub fn build(
        workload: Workload,
        source: Option<&GraphSource>,
        datasets: &Path,
        sizes: Sizes,
    ) -> Result<Plan, String> {
        let plan = match (workload, source) {
            (Workload::Interactive, Some(g)) => interactive(g, datasets, sizes)?,
            (Workload::Bi | Workload::Bi15, Some(g)) => bi(workload, g, datasets, sizes)?,
            (Workload::Micro, _) => micro(sizes)?,
            (Workload::Driver, _) => driver(),
            (w, None) => return Err(format!("the workload {} needs a dataset", w.name())),
        };
        if plan.reads.is_empty() {
            return Err(format!("the plan of {} has no operation", workload.name()));
        }
        Ok(plan)
    }

    /// Leaves out the queries `names`, for every database: totals of a phase
    /// need operations that all of them can run.
    ///
    /// # Errors
    ///
    /// A name that the workload does not have, or no read left.
    pub fn skip(&mut self, names: &[String]) -> Result<(), String> {
        for name in names {
            let Some(at) = self.queries.iter().position(|q| q.name == *name) else {
                return Err(format!(
                    "--skip {name}: the workload {} has no such query",
                    self.workload.name()
                ));
            };
            self.reads.retain(|r| r.query != at);
            self.writes.retain(|w| w.query != at);
            self.notes.push(format!("{name}: left out by --skip"));
        }
        // Without the queries that need it, the precomputation is only cost.
        if !self.reads.iter().any(|r| {
            let name = &self.queries[r.query].name;
            name.starts_with("BI19") || name.starts_with("BI20")
        }) {
            self.stages = Default::default();
        }
        if self.reads.is_empty() {
            return Err("--skip leaves no read".to_owned());
        }
        Ok(())
    }

    /// The order of the reads in a timed phase: each `repeat` times, in an
    /// order that depends on the seed and `label` only.
    #[must_use]
    pub fn order(&self, seed: u64, label: &str, repeat: usize) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.reads.len() * repeat)
            .map(|i| i % self.reads.len())
            .collect();
        order.shuffle(&mut seeds::stream(seed, label));
        order
    }

    /// The whole plan as JSON, for its digest.
    #[must_use]
    pub fn json(&self) -> J {
        let steps = |s: &Steps| json!([s.statements, [s.creates.0, s.creates.1]]);
        json!({
            "workload": self.workload.name(),
            "indexes": self.workload.indexes(),
            "queries": self.queries.iter().map(|q| {
                let t = |t: &Text| t.clone().unwrap_or_else(|_| "none".to_owned());
                json!([q.name, t(&q.gql), t(&q.cypher), t(&q.memgraph), q.ordered, q.first, q.columns, q.sets])
            }).collect::<Vec<_>>(),
            "reads": self.reads.iter()
                .map(|r| json!([r.query, r.params, r.expect])).collect::<Vec<_>>(),
            "writes": self.writes.iter()
                .map(|w| json!([w.query, w.batch, steps(&w.gql), steps(&w.cypher)])).collect::<Vec<_>>(),
            "stages": self.stages,
        })
    }
}

/// Writes the layout graph as CSV files into `dir` and returns its source.
///
/// # Errors
///
/// A file cannot be written.
pub fn layout_source(dir: &Path) -> Result<GraphSource, String> {
    let write = |file: &str, text: String| {
        std::fs::write(dir.join(file), text).map_err(|e| format!("write {file}: {e}"))
    };
    let edges = layout::layout_edges();
    let nodes: String = (0..layout::NODES).map(|n| format!("{n}\n")).collect();
    write("n.csv", format!("id:ID(N)\n{nodes}"))?;
    let mut tables = vec![Table {
        name: "n".to_owned(),
        file: "n.csv".to_owned(),
        kind: TableKind::Nodes(vec!["N".to_owned()]),
        header: vec!["id:ID(N)".to_owned()],
        rows: layout::NODES,
    }];
    for ty in 0..4 {
        let of: Vec<_> = edges.iter().filter(|e| e.2 == ty).collect();
        let rows: String = of.iter().map(|e| format!("{},{}\n", e.0, e.1)).collect();
        let header = vec![":START_ID(N)".to_owned(), ":END_ID(N)".to_owned()];
        let file = format!("t{ty}.csv");
        write(&file, format!("{}\n{rows}", header.join(",")))?;
        tables.push(Table {
            name: format!("t{ty}"),
            file,
            kind: TableKind::Edges(format!("T{ty}")),
            header,
            rows: of.len() as u64,
        });
    }
    Ok(GraphSource {
        name: "layout".to_owned(),
        dir: dir.to_path_buf(),
        integer_ids: true,
        nodes: layout::NODES,
        edges: edges.len() as u64,
        tables,
        params: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZES: Sizes = Sizes {
        seed: 7,
        params: 3,
        writes: 4,
    };

    #[test]
    fn only_named_parameters_are_sent() {
        let all = Map::from_iter([
            ("id".to_owned(), J::from(1)),
            ("ids".to_owned(), J::from(2)),
            ("x".to_owned(), J::from(3)),
        ]);
        let got = used("MATCH (n {id: $id}) RETURN $x+1", &all);
        assert_eq!(J::Object(got), json!({"id": 1, "x": 3}));
    }

    #[test]
    fn samples_are_distinct_and_reproducible() {
        let from: BTreeSet<i64> = (0..50).collect();
        let a = sample(&from, 20, 1, "x");
        assert_eq!(a, sample(&from, 20, 1, "x"));
        assert_ne!(a, sample(&from, 20, 2, "x"));
        assert_eq!(a.iter().collect::<BTreeSet<_>>().len(), 20);
        assert_eq!(sample(&from, 99, 1, "x").len(), 50);
    }

    #[test]
    fn bi_parameter_types() {
        for (ty, v, want) in [
            ("INT", "7", json!(7)),
            ("ID[]", "1;2", json!([1, 2])),
            ("STRING[]", "a;b", json!(["a", "b"])),
            (
                "DATE",
                "2012-01-02",
                json!({"$datetime": "2012-01-02T00:00:00.000+00:00"}),
            ),
        ] {
            assert_eq!(bi_value(ty, v), Ok(want));
        }
        assert!(bi_value("POINT", "").is_err());
    }

    #[test]
    fn rows_of_a_batch() {
        let row = |t: &str| -> Vec<String> { t.split('|').map(str::to_owned).collect() };
        assert_eq!(
            batch_record(
                batch_columns("INS_Forum"),
                &row("2012-11-29T01:02:03.004+00:00|7|")
            ),
            Ok(json!({
                "creationDate": {"$datetime": "2012-11-29T01:02:03.004+00:00"},
                "id": 7, "title": null,
            }))
        );
        let person = row("2012-11-29T00:00:00.000+00:00|1|A|B|male|1990-02-03|ip|x|de;en|a@b");
        let got = batch_record(batch_columns("INS_Person"), &person).unwrap();
        assert_eq!(got["birthday"], json!({"$date": "1990-02-03"}));
        assert_eq!(got["speaks"], json!(["de", "en"]));
        assert_eq!(
            batch_record(batch_columns("DEL_Person_messages"), &row("t|9")),
            Ok(json!({"id": 9}))
        );
        assert_eq!(
            batch_record(batch_columns("DEL_Person_likes_Post"), &row("t|9|8")),
            Ok(json!({"startId": 9, "endId": 8}))
        );
        assert!(batch_record(batch_columns("INS_Post"), &row("t|9")).is_err());
    }

    #[test]
    fn the_rows_of_a_batch_are_a_parameter() {
        let text = "// LOAD CSV reads\nLOAD CSV FROM 'x' + $batch AS row FIELDTERMINATOR '|'\n\
                    WITH row[0] AS a\nRETURN a";
        assert_eq!(
            unwound(text).as_deref(),
            Ok("// LOAD CSV reads\nUNWIND $rows AS row\nWITH row[0] AS a\nRETURN a")
        );
        assert!(unwound("RETURN 1").is_err());
    }

    /// The first days, the files of both kinds, and lpg's three statements
    /// for a deleted person against the reference's one.
    #[test]
    fn a_batch_has_the_order_of_the_reference() {
        let dir = std::env::temp_dir().join(format!("lpg-compare3-batch-{}", std::process::id()));
        let root = dir.join("prepared/extract/a/b");
        let write = |file: &str, text: &str| {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let day = "batch_id=2012-11-29";
        write(
            &format!("inserts/dynamic/Person_knows_Person/{day}/part-0.csv"),
            "2012-11-29T00:00:00.000+00:00|1|2\n",
        );
        write(&format!("deletes/dynamic/Person/{day}/part-0.csv"), "t|3\n");
        write(
            "deletes/dynamic/Person/batch_id=2012-11-30/part-0.csv",
            "t|4\n",
        );
        let algs = dir.join("algs");
        std::fs::create_dir_all(algs.join("cypher/updates")).unwrap();
        std::fs::write(
            algs.join("updates.tasks"),
            "INS_Person_knows_Person: K\nDEL_Person_messages: M\nDEL_Person: P\n",
        )
        .unwrap();
        for f in ["ins-Person_knows_Person", "del-Person"] {
            let text = format!("LOAD CSV x\n{f}");
            std::fs::write(algs.join(format!("cypher/updates/{f}.cypher")), text).unwrap();
        }
        let found = batch_root(&dir);
        let dates = batch_dates(&root, 2);
        let got = batch(&algs, &root, day);
        let too_many = batch_dates(&root, 3);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, Ok(root));
        assert_eq!(dates.unwrap(), [day, "batch_id=2012-11-30"]);
        assert!(too_many.is_err());
        let ([gql, cypher], persons) = got.unwrap();
        let texts = |s: &[Step]| s.iter().map(|s| s.0.clone()).collect::<Vec<_>>();
        assert_eq!(texts(&gql), ["K", "M", "P"]);
        assert_eq!(
            texts(&cypher),
            [
                "UNWIND $rows AS row\nins-Person_knows_Person",
                "UNWIND $rows AS row\ndel-Person"
            ]
        );
        assert_eq!(cypher[1].1["rows"], json!([["t", "3"]]));
        assert_eq!(gql[1].1["rows"], json!([{"id": 3}]));
        assert!(persons.is_empty());
    }

    #[test]
    fn the_micro_plan_knows_its_results() {
        let p = Plan::build(Workload::Micro, None, Path::new(""), SIZES).unwrap();
        assert_eq!((p.queries.len(), p.reads.len(), p.writes.len()), (9, 8, 4));
        // The low start has one edge.
        assert_eq!(p.reads[1].expect.as_deref(), Some("i1"));
        assert!(p.reads.iter().all(|r| r.expect.is_some()));
        let order = p.order(7, "a", 3);
        assert_eq!(order.len(), 24);
        for i in 0..8 {
            assert_eq!(order.iter().filter(|o| **o == i).count(), 3);
        }
        assert_eq!(order, p.order(7, "a", 3));
        assert_ne!(order, p.order(7, "b", 3));
        let mut p = p;
        p.skip(&["L1 hub".to_owned(), "L5".to_owned()]).unwrap();
        assert_eq!((p.reads.len(), p.writes.len()), (7, 0));
        assert!(p.skip(&["L9".to_owned()]).is_err());
    }

    /// Every query of the Interactive workload has a text in each dialect.
    #[test]
    fn the_interactive_query_set_is_complete() {
        let gql = Gql::read(&Path::new(ALGS).join("ldbc-snb/snb.tasks")).unwrap();
        let sets = Path::new(COMPARE3).join("interactive");
        for (prefix, count) in [("IS", 7), ("IC", 14), ("IU", 8)] {
            for n in 1..=count {
                let name = format!("{prefix}{n}");
                let (c, m) = cypher_texts(&sets.join("cypher"), &sets.join("memgraph"), &name);
                assert!(gql.get(&name).is_ok() && c.is_ok() && m.is_ok(), "{name}");
                assert_eq!(
                    c != m,
                    ["IS7", "IC1", "IC7", "IC10", "IC13", "IC14"].contains(&name.as_str()),
                    "{name}: Memgraph runs the reference unless listed"
                );
            }
        }
    }
}
