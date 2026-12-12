//! The independent oracle of the Portal BASE suite (rmp #109; TS-30
//! Datasets): a second pass over the raw JSON files with `serde_json`
//! that shares no code with the converter ([`super::portal_base`]). It
//! reads the published files directly (a contracts file through its own
//! `unzip -p`), applies the graph mapping of the rmp #109 DECISION as
//! written there, and computes the figures the suite compares with GQL
//! queries on lpg:
//!
//! - nodes per label and edges per type;
//! - contracts and the exact sum of `precoContratual` per contracting
//!   entity and per awardee;
//! - per CPV division (the first two digits of the code): `HAS_CPV`
//!   edges, distinct contracts, and the sum of the price over the edges;
//! - contracts and the sum of the price per NUTS code;
//! - contracts per procedure type and year;
//! - the degree distribution of the awardees;
//! - the awardee co-award projection (one undirected edge per contract
//!   and unordered pair of its distinct awardees) and, on it, WCC, degree
//!   and PageRank;
//! - data-quality counts for the report.
//!
//! **Exact money.** Each price is read from its JSON number literal
//! (`RawValue`) into an exact decimal ([`Dec`]): an integer of units of
//! 10<sup>-scale</sup>; sums are exact in any order, and compared as
//! decimal text.
//!
//! Each file is read on its own thread (at most one per CPU); the partial
//! figures are merged in file order, and every map is ordered, so the
//! figures do not depend on the schedule.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::de::{Deserializer as _, SeqAccess, Visitor};
use serde_json::Value as Json;
use serde_json::value::RawValue;

/// An exact decimal: `units` × 10<sup>−`scale`</sup>.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Dec {
    pub(crate) units: i128,
    pub(crate) scale: u32,
}

impl Dec {
    /// The decimal of a number literal `-123.45`, `7`, `0.5`.
    ///
    /// # Errors
    ///
    /// For any other text, an exponent included.
    pub(crate) fn parse(text: &str) -> Result<Dec, String> {
        let (neg, body) = match text.strip_prefix('-') {
            Some(b) => (true, b),
            None => (false, text),
        };
        let (int, frac) = body.split_once('.').unwrap_or((body, ""));
        if int.is_empty() || !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
            return Err(format!("not a plain decimal: {text:?}"));
        }
        let digits = format!("{int}{frac}");
        let units: i128 = digits
            .parse()
            .map_err(|e| format!("{text:?} out of range: {e}"))?;
        Ok(Dec {
            units: if neg { -units } else { units },
            scale: u32::try_from(frac.len()).expect("a short literal"),
        })
    }

    fn rescaled(self, scale: u32) -> i128 {
        self.units * 10i128.pow(scale - self.scale)
    }

    /// The exact sum.
    #[must_use]
    pub(crate) fn add(self, other: Dec) -> Dec {
        let scale = self.scale.max(other.scale);
        Dec {
            units: self.rescaled(scale) + other.rescaled(scale),
            scale,
        }
    }

    /// The canonical decimal text: no trailing zero after the point, no
    /// point for an integer, `-` only below zero.
    #[must_use]
    pub(crate) fn text(self) -> String {
        let (mut units, mut scale) = (self.units, self.scale);
        while scale > 0 && units % 10 == 0 {
            units /= 10;
            scale -= 1;
        }
        let digits = units.unsigned_abs().to_string();
        let sign = if units < 0 { "-" } else { "" };
        if scale == 0 {
            return format!("{sign}{digits}");
        }
        let s = scale as usize;
        let padded = format!("{digits:0>width$}", width = s + 1);
        let (i, f) = padded.split_at(padded.len() - s);
        format!("{sign}{i}.{f}")
    }
}

/// Contracts and the exact sum of their prices.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub(crate) contracts: u64,
    pub(crate) sum: Dec,
}

impl Tally {
    fn add(&mut self, price: Option<Dec>) {
        self.contracts += 1;
        if let Some(p) = price {
            self.sum = self.sum.add(p);
        }
    }

    fn merge(&mut self, o: Tally) {
        self.contracts += o.contracts;
        self.sum = self.sum.add(o.sum);
    }
}

/// The figures of one CPV division.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Division {
    /// `HAS_CPV` edges whose code is in the division.
    pub(crate) edges: u64,
    /// Distinct contracts with such an edge.
    pub(crate) contracts: u64,
    /// The sum of the contract price over the edges.
    pub(crate) sum: Dec,
}

/// The awardee co-award projection and its algorithm results.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct CoAward {
    /// The awardees (entities with an `AWARDED_TO` edge), by key, in key
    /// order; a node's index is its position.
    pub(crate) nodes: Vec<String>,
    /// One edge per contract and unordered pair of its awardees, by node
    /// index.
    pub(crate) edges: u64,
    /// The component of each node: the smallest index in it.
    pub(crate) wcc: Vec<usize>,
    /// The undirected degree of each node.
    pub(crate) degree: Vec<u64>,
    /// PageRank of each node (GDS semantics, module documentation of
    /// `algo::pagerank`, `UNDIRECTED`).
    pub(crate) pagerank: Vec<f64>,
}

/// Every figure of the oracle.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Figures {
    /// Every contract and the exact sum of all prices (report and the
    /// `base-mcp` cross-check).
    pub(crate) contracts: Tally,
    pub(crate) labels: BTreeMap<String, u64>,
    pub(crate) types: BTreeMap<String, u64>,
    pub(crate) contracting: BTreeMap<String, Tally>,
    pub(crate) awardees: BTreeMap<String, Tally>,
    pub(crate) divisions: BTreeMap<String, Division>,
    pub(crate) nuts: BTreeMap<String, Tally>,
    /// Contracts per (procedure type, year); a contract without type has
    /// the type `None`.
    pub(crate) procedure_years: BTreeMap<(Option<String>, i64), u64>,
    /// Awardees per number of contracts awarded.
    pub(crate) awardee_degrees: BTreeMap<u64, u64>,
    pub(crate) coaward: CoAward,
    /// Data-quality counts (report only).
    pub(crate) quality: BTreeMap<String, u64>,
}

/// PageRank's parameters, passed to lpg's `gds.pageRank.stream` too.
pub(crate) const DAMPING: f64 = 0.85;
pub(crate) const MAX_ITERATIONS: usize = 20;
pub(crate) const TOLERANCE: f64 = 1e-7;

/// What one file contributes.
#[derive(Default)]
struct Part {
    contract_ids: Vec<String>,
    contracts: Tally,
    entities: BTreeSet<String>,
    procedures: BTreeSet<String>,
    cpv: BTreeSet<String>,
    nuts_codes: BTreeSet<String>,
    locations: BTreeSet<String>,
    announcements: BTreeSet<String>,
    /// (announcement, procedure) pairs cited by contracts.
    cited: BTreeSet<(String, String)>,
    /// The contract of each modification, in file order.
    modified: Vec<String>,
    edges: BTreeMap<&'static str, u64>,
    contracting: BTreeMap<String, Tally>,
    awardees: BTreeMap<String, Tally>,
    divisions: BTreeMap<String, Division>,
    nuts: BTreeMap<String, Tally>,
    procedure_years: BTreeMap<(Option<String>, i64), u64>,
    /// Co-award pairs (smaller key, larger key).
    pairs: Vec<(String, String)>,
    quality: BTreeMap<&'static str, u64>,
}

impl Part {
    fn count(&mut self, what: &'static str) {
        *self.quality.entry(what).or_default() += 1;
    }

    fn edge(&mut self, ty: &'static str, n: usize) {
        *self.edges.entry(ty).or_default() += n as u64;
    }
}

/// A record: its fields as raw JSON.
type Raw = HashMap<String, Box<RawValue>>;

/// The JSON value of field `f`, `Null` if absent.
fn json(r: &Raw, f: &str) -> Result<Json, String> {
    r.get(f).map_or(Ok(Json::Null), |v| {
        serde_json::from_str(v.get()).map_err(|e| format!("{f}: {e}"))
    })
}

/// The trimmed, non-empty string of a JSON value.
fn str_of(v: &Json) -> Option<String> {
    let s = v.as_str()?.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

/// The entity key of the mapping: the trimmed NIF unless it is empty or
/// `-`, else `~<country>~<name>` of the trimmed texts.
fn key_of(nif: &Json, name: &Json, country: &Json) -> (String, bool) {
    match str_of(nif).filter(|n| n != "-") {
        Some(n) => (n, true),
        None => (
            format!(
                "~{}~{}",
                str_of(country).unwrap_or_default(),
                str_of(name).unwrap_or_default()
            ),
            false,
        ),
    }
}

/// The exact price of field `f`: its literal, or the content of a string.
fn price(r: &Raw, f: &str) -> Result<Option<Dec>, String> {
    let Some(raw) = r.get(f) else { return Ok(None) };
    let text = raw.get().trim();
    if text == "null" {
        return Ok(None);
    }
    let literal = if text.starts_with('"') {
        serde_json::from_str::<String>(text).map_err(|e| format!("{f}: {e}"))?
    } else {
        text.to_owned()
    };
    let literal = literal.trim();
    if literal.is_empty() {
        return Ok(None);
    }
    Dec::parse(literal)
        .map(Some)
        .map_err(|e| format!("{f}: {e}"))
}

/// The list of field `f`, empty if absent or null.
fn list(r: &Raw, f: &str) -> Result<Vec<Json>, String> {
    match json(r, f)? {
        Json::Null => Ok(Vec::new()),
        Json::Array(a) => Ok(a),
        other => Err(format!("{f} is not a list: {other}")),
    }
}

fn contract(r: &Raw, p: &mut Part) -> Result<(), String> {
    let id = str_of(&json(r, "idcontrato")?).ok_or("no idcontrato")?;
    let pr = price(r, "precoContratual")?;
    let year = json(r, "Ano")?.as_i64().ok_or("no Ano")?;
    p.contract_ids.push(id);
    p.contracts.add(pr);
    if pr.is_some_and(|d| d.units < 0) {
        p.count("contracts with a negative price");
    }
    if str_of(&json(r, "dataCelebracaoContrato")?).is_none() {
        p.count("contracts without a celebration date");
    }

    match str_of(&json(r, "idprocedimento")?) {
        Some(proc_id) => {
            let ty = json(r, "tipoprocedimento")?
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned);
            *p.procedure_years.entry((ty, year)).or_default() += 1;
            p.edge("OF_PROCEDURE", 1);
            if let Some(a) = str_of(&json(r, "IDAnuncio")?) {
                p.cited.insert((a, proc_id.clone()));
            }
            p.procedures.insert(proc_id);
        }
        None => p.count("contracts without a procedure"),
    }

    let mut roles: Vec<BTreeSet<String>> = Vec::new();
    for (field, nif, name, country) in [
        (
            "adjudicante",
            "nifEntContrato",
            "descEntContrato",
            "codPaisEntContrato",
        ),
        (
            "adjudicatarios",
            "nifEntContrato",
            "descEntContrato",
            "codPaisEntContrato",
        ),
        (
            "entidadesConvidadas",
            "NIPCEntidade",
            "Entidade",
            "AliasPais",
        ),
    ] {
        let mut keys = BTreeSet::new();
        for e in list(r, field)? {
            let null = Json::Null;
            let (k, has_nif) = key_of(
                e.get(nif).unwrap_or(&null),
                e.get(name).unwrap_or(&null),
                e.get(country).unwrap_or(&null),
            );
            if !has_nif {
                p.count("entity references without a NIF");
            }
            if !keys.insert(k) && field == "adjudicatarios" {
                p.count("awardee lists with a repeated entity");
            }
        }
        p.entities.extend(keys.iter().cloned());
        roles.push(keys);
    }
    p.edge("CONTRACTS", roles[0].len());
    p.edge("AWARDED_TO", roles[1].len());
    p.edge("INVITED_TO", roles[2].len());
    for k in &roles[0] {
        p.contracting.entry(k.clone()).or_default().add(pr);
    }
    for k in &roles[1] {
        p.awardees.entry(k.clone()).or_default().add(pr);
    }
    let awardees: Vec<&String> = roles[1].iter().collect();
    for (i, a) in awardees.iter().enumerate() {
        for b in &awardees[i + 1..] {
            p.pairs.push(((*a).clone(), (*b).clone()));
        }
    }

    let mut codes = BTreeSet::new();
    for c in list(r, "CPV")? {
        if let Some(code) = c.get("cpvID").and_then(str_of) {
            codes.insert(code);
        }
    }
    if codes.is_empty() {
        p.count("contracts without a CPV");
    }
    p.edge("HAS_CPV", codes.len());
    let mut seen_divisions = BTreeSet::new();
    for code in &codes {
        let division: String = code.chars().take(2).collect();
        let d = p.divisions.entry(division.clone()).or_default();
        d.edges += 1;
        if let Some(x) = pr {
            d.sum = d.sum.add(x);
        }
        if seen_divisions.insert(division) {
            d.contracts += 1;
        }
    }
    p.cpv.extend(codes);

    let mut nuts = BTreeSet::new();
    for n in list(r, "NUTs")? {
        if let Some(text) = str_of(&n) {
            let code = match text.split_once(" - ") {
                Some((c, _)) => c.trim().to_owned(),
                None => text,
            };
            nuts.insert(code);
        }
    }
    if nuts.is_empty() {
        p.count("contracts without a NUTS");
    }
    p.edge("IN_NUTS", nuts.len());
    for code in &nuts {
        p.nuts.entry(code.clone()).or_default().add(pr);
    }
    p.nuts_codes.extend(nuts);

    let places: BTreeSet<String> = list(r, "localExecucao")?
        .iter()
        .filter_map(str_of)
        .collect();
    if places.is_empty() {
        p.count("contracts without a location");
    }
    p.edge("EXECUTED_AT", places.len());
    p.locations.extend(places);
    Ok(())
}

/// Calls `f` with each record of the JSON array of `reader`.
fn records(reader: impl Read, f: &mut dyn FnMut(Raw) -> Result<(), String>) -> Result<u64, String> {
    struct Each<'a>(
        &'a mut dyn FnMut(Raw) -> Result<(), String>,
        &'a mut Option<String>,
    );
    impl<'de> Visitor<'de> for Each<'_> {
        type Value = u64;
        fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            out.write_str("an array of objects")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<u64, A::Error> {
            let mut n = 0;
            while let Some(r) = seq.next_element::<Raw>()? {
                if let Err(e) = (self.0)(r) {
                    *self.1 = Some(format!("record {n}: {e}"));
                    return Err(serde::de::Error::custom("stopped"));
                }
                n += 1;
            }
            Ok(n)
        }
    }
    let mut err = None;
    let mut de = serde_json::Deserializer::from_reader(std::io::BufReader::new(reader));
    let n = de.deserialize_seq(Each(f, &mut err));
    if let Some(e) = err {
        return Err(e);
    }
    let n = n.map_err(|e| e.to_string())?;
    de.end().map_err(|e| e.to_string())?;
    Ok(n)
}

/// Reads one file into its part.
fn read_file(path: &PathBuf) -> Result<Part, String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("a file name")?
        .to_owned();
    let mut p = Part::default();
    if name.starts_with("contratos") && name.ends_with(".zip") {
        let mut child = std::process::Command::new("unzip")
            .args(["-p".as_ref(), path.as_os_str()])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("unzip: {e}"))?;
        let out = child.stdout.take().ok_or("unzip stdout")?;
        let r = records(out, &mut |r| contract(&r, &mut p));
        let status = child.wait().map_err(|e| format!("unzip: {e}"))?;
        r?;
        if !status.success() {
            return Err(format!("unzip -p {name}: {status}"));
        }
    } else {
        let file = std::fs::File::open(path).map_err(|e| format!("{name}: {e}"))?;
        if name.starts_with("anuncios") {
            records(file, &mut |r| {
                let id = str_of(&json(&r, "IDAnuncio")?).ok_or("no IDAnuncio")?;
                p.announcements.insert(id);
                Ok(())
            })?;
        } else if name.starts_with("modcontrats") {
            records(file, &mut |r| {
                let c = str_of(&json(&r, "idcontrato")?).ok_or("no idcontrato")?;
                p.modified.push(c);
                Ok(())
            })?;
        } else if name == "entidades.json" {
            records(file, &mut |r| {
                let (k, has_nif) = key_of(
                    &json(&r, "nifEntidade")?,
                    &json(&r, "desigEntidade")?,
                    &json(&r, "AliasPais")?,
                );
                if !has_nif {
                    p.count("entidades.json rows without a NIF");
                }
                p.entities.insert(k);
                Ok(())
            })?;
        } else {
            return Err(format!("{name} is not a Portal BASE file"));
        }
    }
    Ok(p)
}

/// The figures of the Portal BASE files `files` (module documentation).
///
/// # Errors
///
/// A message naming the file and record that cannot be read, or a
/// contract identifier that occurs twice (the figures assume each
/// contract once, as measured on 2026-12-12).
pub(crate) fn compute(files: &[PathBuf]) -> Result<Figures, String> {
    let next = AtomicUsize::new(0);
    let parts: Mutex<Vec<Option<Result<Part, String>>>> =
        Mutex::new((0..files.len()).map(|_| None).collect());
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .clamp(1, files.len().max(1));
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(path) = files.get(i) else { break };
                    let r = read_file(path).map_err(|e| format!("{}: {e}", path.display()));
                    parts.lock().expect("no panic holds it")[i] = Some(r);
                }
            });
        }
    });
    let mut all = Part::default();
    let mut ids: HashSet<String> = HashSet::new();
    let mut announcements = BTreeSet::new();
    let mut modified = Vec::new();
    let mut quality: BTreeMap<String, u64> = BTreeMap::new();
    for part in parts.into_inner().expect("no panic holds it") {
        let p = part.expect("every file was read")?;
        for id in p.contract_ids {
            if !ids.insert(id.clone()) {
                return Err(format!("the contract {id} occurs twice"));
            }
        }
        all.contracts.merge(p.contracts);
        all.entities.extend(p.entities);
        all.procedures.extend(p.procedures);
        all.cpv.extend(p.cpv);
        all.nuts_codes.extend(p.nuts_codes);
        all.locations.extend(p.locations);
        all.cited.extend(p.cited);
        announcements.extend(p.announcements);
        modified.extend(p.modified);
        for (k, v) in p.edges {
            *all.edges.entry(k).or_default() += v;
        }
        for (k, v) in p.contracting {
            all.contracting.entry(k).or_default().merge(v);
        }
        for (k, v) in p.awardees {
            all.awardees.entry(k).or_default().merge(v);
        }
        for (k, v) in p.divisions {
            let d = all.divisions.entry(k).or_default();
            d.edges += v.edges;
            d.contracts += v.contracts;
            d.sum = d.sum.add(v.sum);
        }
        for (k, v) in p.nuts {
            all.nuts.entry(k).or_default().merge(v);
        }
        for (k, v) in p.procedure_years {
            *all.procedure_years.entry(k).or_default() += v;
        }
        all.pairs.extend(p.pairs);
        for (k, v) in p.quality {
            *quality.entry(k.to_owned()).or_default() += v;
        }
    }

    let mut f = Figures::default();
    let announces = all
        .cited
        .iter()
        .filter(|(a, _)| announcements.contains(a))
        .count() as u64;
    let dangling = all.cited.len() as u64 - announces;
    let modifies = modified.iter().filter(|c| ids.contains(*c)).count() as u64;
    quality.insert(
        "cited announcements in no file (dropped)".to_owned(),
        dangling,
    );
    quality.insert(
        "modifications of an unknown contract (dropped)".to_owned(),
        modified.len() as u64 - modifies,
    );
    quality.insert(
        "entities without a NIF".to_owned(),
        all.entities.iter().filter(|k| k.starts_with('~')).count() as u64,
    );
    for (label, n) in [
        ("Contract", ids.len()),
        ("Entity", all.entities.len()),
        ("Procedure", all.procedures.len()),
        ("CPV", all.cpv.len()),
        ("NUTS", all.nuts_codes.len()),
        ("Location", all.locations.len()),
        ("Announcement", announcements.len()),
        ("Modification", modified.len()),
    ] {
        if n > 0 {
            f.labels.insert(label.to_owned(), n as u64);
        }
    }
    let mut types: BTreeMap<String, u64> = all
        .edges
        .iter()
        .map(|(k, v)| ((*k).to_owned(), *v))
        .collect();
    types.insert("ANNOUNCES".to_owned(), announces);
    types.insert("MODIFIES".to_owned(), modifies);
    f.types = types.into_iter().filter(|(_, n)| *n > 0).collect();
    for t in all.awardees.values() {
        *f.awardee_degrees.entry(t.contracts).or_default() += 1;
    }
    f.coaward = coaward(&all.awardees, &all.pairs);
    f.contracts = all.contracts;
    f.contracting = all.contracting;
    f.awardees = all.awardees;
    f.divisions = all.divisions;
    f.nuts = all.nuts;
    f.procedure_years = all.procedure_years;
    f.quality = quality;
    Ok(f)
}

/// The co-award projection and WCC, degree and PageRank on it.
fn coaward(awardees: &BTreeMap<String, Tally>, pairs: &[(String, String)]) -> CoAward {
    let nodes: Vec<String> = awardees.keys().cloned().collect();
    let index: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, k)| (k.as_str(), i))
        .collect();
    let n = nodes.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (a, b) in pairs {
        let (i, j) = (index[a.as_str()], index[b.as_str()]);
        adj[i].push(j);
        adj[j].push(i);
    }
    // WCC: each node's component is the smallest index reachable.
    let mut wcc = vec![usize::MAX; n];
    for start in 0..n {
        if wcc[start] != usize::MAX {
            continue;
        }
        let mut stack = vec![start];
        wcc[start] = start;
        while let Some(v) = stack.pop() {
            for &w in &adj[v] {
                if wcc[w] == usize::MAX {
                    wcc[w] = start;
                    stack.push(w);
                }
            }
        }
    }
    let degree: Vec<u64> = adj.iter().map(|a| a.len() as u64).collect();
    // PageRank, GDS's delta formulation (algo::pagerank documentation).
    let mut rank = vec![1.0 - DAMPING; n];
    let mut sent: Vec<f64> = (0..n)
        .map(|v| {
            if adj[v].is_empty() {
                0.0
            } else {
                rank[v] / adj[v].len() as f64
            }
        })
        .collect();
    let mut halted = vec![false; n];
    for _ in 1..MAX_ITERATIONS {
        let mut next_sent = vec![0.0; n];
        let mut any = false;
        for v in 0..n {
            let sum: f64 = adj[v].iter().map(|&u| sent[u]).sum();
            if sum == 0.0 && halted[v] {
                continue;
            }
            let delta = DAMPING * sum;
            rank[v] += delta;
            if delta > TOLERANCE {
                next_sent[v] = delta / adj[v].len() as f64;
                halted[v] = false;
                any = true;
            } else {
                halted[v] = true;
            }
        }
        sent = next_sent;
        if !any && halted.iter().all(|h| *h) {
            break;
        }
    }
    CoAward {
        nodes,
        edges: pairs.len() as u64,
        wcc,
        degree,
        pagerank: rank,
    }
}
