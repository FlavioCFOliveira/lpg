//! The Portal BASE converter (rmp #109; TS-30 Datasets): IMPIC's public
//! procurement files (dados.gov.pt, licence `other-pd`) to lpg's CSV
//! import format, one job per source file ([`super::prepare`]).
//!
//! **Graph mapping** (rmp #109 DECISION, graph mapping):
//!
//! | Label | Key (`:ID` space) | From |
//! |---|---|---|
//! | `:Contract` | `idcontrato` | `contratos<year>.zip` |
//! | `:Entity` | `key`: the NIF, else a fingerprint `~<country>~<name>` | contracting entities, awardees, invited entities, `entidades.json` |
//! | `:Procedure` | `idprocedimento` | each contract |
//! | `:CPV` | `code` (`cpvID`) | each contract's `CPV[]` |
//! | `:NUTS` | `code` (the part of a `NUTs` entry before ` - `) | each contract's `NUTs[]` |
//! | `:Location` | `name` (a `localExecucao` entry) | each contract |
//! | `:Announcement` | `idAnuncio` (`IDAnuncio`) | `anuncios<year>.json` |
//! | `:Modification` | `key` = `<file year>-<position in the file>` | `modcontrats<year>.json` |
//!
//! Edges: `(:Entity)-[:CONTRACTS]->(:Contract)` (contracting entity),
//! `(:Contract)-[:AWARDED_TO]->(:Entity)`, `(:Entity)-[:INVITED_TO]->(:Contract)`,
//! `(:Contract)-[:OF_PROCEDURE]->(:Procedure)`,
//! `(:Contract)-[:HAS_CPV {CPVObjeto}]->(:CPV)`, `(:Contract)-[:IN_NUTS]->(:NUTS)`,
//! `(:Contract)-[:EXECUTED_AT]->(:Location)`,
//! `(:Modification)-[:MODIFIES]->(:Contract)`, and
//! `(:Announcement)-[:ANNOUNCES]->(:Procedure)` for each contract that
//! cites an announcement (`IDAnuncio`) and its procedure. One edge per
//! distinct pair of a type (the merge deduplicates by endpoints, keeping
//! the first row); an `ANNOUNCES` edge whose announcement is in no
//! announcement file is dropped by the merge and counted
//! ([`Converter::drop_dangling`]).
//!
//! **Values.** Money as `FLOAT` and as its exact decimal text, the JSON
//! literal itself (`precoContratual` and `precoContratualDecimal`), read
//! with `serde_json`'s `RawValue`, and the contract price also as integer
//! cents (`precoContratualCents`), which GQL sums exactly; dates as `DATE` (`YYYY-MM-DD`), the
//! modification date (`dd/mm/yyyy hh:mm:ss`) as `LOCAL DATETIME`; a null,
//! an empty or blank string and an empty list are absent properties,
//! never empty strings. A NIF is the trimmed `nifEntContrato`
//! (`NIPCEntidade`, `nifEntidade`); an empty one or `-` is no NIF.
//!
//! **Entities across files.** The sources are given in time order
//! (contracts, announcements and modifications of a year by year, then
//! `entidades.json`, the latest snapshot); an entity's row is that of the
//! latest source, ties by the smallest row ([`Dedup::Latest`]).
//!
//! **Streaming.** Each file is one JSON array; its records are read one at
//! a time by a `serde::de::Visitor` over the array, each kept as its raw
//! text (`Box<RawValue>`), so a job holds one record. A contracts file is
//! decompressed by `unzip -p` into the parser.
//!
//! The independent oracle of the suite ([`super::portal_base_oracle`])
//! shares no code with this module.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::de::{Deserializer as _, SeqAccess, Visitor};
use serde_json::value::RawValue;

use super::prepare::{Converter, Dedup, Rows, Table, TableKind};

/// The node and edge tables, by index (the order of [`BaseConverter::tables`]).
pub(crate) mod t {
    pub(crate) const CONTRACT: usize = 0;
    pub(crate) const ENTITY: usize = 1;
    pub(crate) const PROCEDURE: usize = 2;
    pub(crate) const CPV: usize = 3;
    pub(crate) const NUTS: usize = 4;
    pub(crate) const LOCATION: usize = 5;
    pub(crate) const ANNOUNCEMENT: usize = 6;
    pub(crate) const MODIFICATION: usize = 7;
    pub(crate) const CONTRACTS: usize = 8;
    pub(crate) const AWARDED_TO: usize = 9;
    pub(crate) const INVITED_TO: usize = 10;
    pub(crate) const OF_PROCEDURE: usize = 11;
    pub(crate) const HAS_CPV: usize = 12;
    pub(crate) const IN_NUTS: usize = 13;
    pub(crate) const EXECUTED_AT: usize = 14;
    pub(crate) const MODIFIES: usize = 15;
    pub(crate) const ANNOUNCES: usize = 16;
}

/// The kind of a Portal BASE file, from its catalogue name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum FileKind {
    /// `contratos<year>.zip`.
    Contracts,
    /// `anuncios<year>.json`.
    Announcements,
    /// `modcontrats<year>.json`.
    Modifications,
    /// `entidades.json`.
    Entities,
}

/// The kind and year of the file named `name`; `entidades.json` has no
/// year.
#[must_use]
pub(crate) fn file_kind(name: &str) -> Option<(FileKind, Option<u32>)> {
    let year = |stem: &str, ext: &str| -> Option<u32> {
        let y = name.strip_prefix(stem)?.strip_suffix(ext)?;
        (y.len() == 4 && y.bytes().all(|b| b.is_ascii_digit()))
            .then(|| y.parse().ok())
            .flatten()
    };
    if name == "entidades.json" {
        return Some((FileKind::Entities, None));
    }
    [
        ("contratos", ".zip", FileKind::Contracts),
        ("anuncios", ".json", FileKind::Announcements),
        ("modcontrats", ".json", FileKind::Modifications),
    ]
    .into_iter()
    .find_map(|(stem, ext, kind)| year(stem, ext).map(|y| (kind, Some(y))))
}

/// The time order of the sources (module documentation, Entities across
/// files): by year, then contracts, announcements, modifications;
/// `entidades.json` last.
#[must_use]
pub(crate) fn time_order(name: &str) -> (u32, FileKind) {
    match file_kind(name) {
        Some((kind, year)) => (year.unwrap_or(u32::MAX), kind),
        None => (u32::MAX, FileKind::Entities),
    }
}

/// The Portal BASE converter.
pub(crate) struct BaseConverter;

fn nodes(name: &str, label: &str, header: &[&str], dedup: Dedup) -> Table {
    Table {
        name: name.to_owned(),
        kind: TableKind::Nodes {
            labels: vec![label.to_owned()],
        },
        header: header.iter().map(|h| (*h).to_owned()).collect(),
        dedup,
    }
}

fn edges(name: &str, ty: &str, from: &str, to: &str, props: &[&str]) -> Table {
    let mut header = vec![format!(":START_ID({from})"), format!(":END_ID({to})")];
    header.extend(props.iter().map(|p| (*p).to_owned()));
    Table {
        name: name.to_owned(),
        kind: TableKind::Edges { ty: ty.to_owned() },
        header,
        dedup: Dedup::Key(2),
    }
}

impl Converter for BaseConverter {
    fn id(&self) -> String {
        "portal-base-v2".to_owned()
    }

    fn tables(&self) -> Vec<Table> {
        vec![
            nodes(
                "contract",
                "Contract",
                &[
                    "idcontrato:ID(Contract)",
                    "objectoContrato",
                    "tipoContrato:string[]",
                    "dataPublicacao:date",
                    "dataCelebracaoContrato:date",
                    "ano:long",
                    "prazoExecucao:long",
                    "precoContratual:double",
                    "precoContratualDecimal",
                    "precoContratualCents:long",
                    "precoTotalEfetivo:double",
                    "precoTotalEfetivoDecimal",
                ],
                Dedup::Latest(1),
            ),
            nodes(
                "entity",
                "Entity",
                &["key:ID(Entity)", "nif", "name", "country", "nuts"],
                Dedup::Latest(1),
            ),
            nodes(
                "procedure",
                "Procedure",
                &["idprocedimento:ID(Procedure)", "tipoprocedimento"],
                Dedup::Latest(1),
            ),
            nodes(
                "cpv",
                "CPV",
                &["code:ID(CPV)", "descricao"],
                Dedup::Latest(1),
            ),
            nodes("nuts", "NUTS", &["code:ID(NUTS)", "name"], Dedup::Latest(1)),
            nodes(
                "location",
                "Location",
                &["name:ID(Location)"],
                Dedup::Key(1),
            ),
            nodes(
                "announcement",
                "Announcement",
                &[
                    "idAnuncio:ID(Announcement)",
                    "nAnuncio",
                    "dataPublicacao:date",
                    "precoBase:double",
                    "precoBaseDecimal",
                    "ano:long",
                ],
                Dedup::Latest(1),
            ),
            nodes(
                "modification",
                "Modification",
                &[
                    "key:ID(Modification)",
                    "idcontrato",
                    "data:localdatetime",
                    "precoAlterado:double",
                    "precoAlteradoDecimal",
                    "ano:long",
                ],
                Dedup::Key(1),
            ),
            edges("contracts", "CONTRACTS", "Entity", "Contract", &[]),
            edges("awarded_to", "AWARDED_TO", "Contract", "Entity", &[]),
            edges("invited_to", "INVITED_TO", "Entity", "Contract", &[]),
            edges("of_procedure", "OF_PROCEDURE", "Contract", "Procedure", &[]),
            edges("has_cpv", "HAS_CPV", "Contract", "CPV", &["CPVObjeto"]),
            edges("in_nuts", "IN_NUTS", "Contract", "NUTS", &[]),
            edges("executed_at", "EXECUTED_AT", "Contract", "Location", &[]),
            edges("modifies", "MODIFIES", "Modification", "Contract", &[]),
            edges("announces", "ANNOUNCES", "Announcement", "Procedure", &[]),
        ]
    }

    fn convert(&self, source: &Path, out: &mut Rows) -> Result<(), String> {
        let name = source
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (kind, year) =
            file_kind(&name).ok_or_else(|| format!("{name} is no Portal BASE file"))?;
        let mut position = 0u64;
        let mut each = |raw: &RawValue| -> Result<(), String> {
            let record: BTreeMap<String, &RawValue> = serde_json::from_str(raw.get())
                .map_err(|e| format!("record {position}: not an object: {e}"))?;
            let r = Record(&record);
            match kind {
                FileKind::Contracts => contract(&r, out),
                FileKind::Announcements => announcement(&r, out),
                FileKind::Modifications => {
                    modification(&r, year.expect("a yearly file"), position, out)
                }
                FileKind::Entities => entity_file_row(&r, out),
            }
            .map_err(|e| format!("record {position}: {e}"))?;
            position += 1;
            Ok(())
        };
        if kind == FileKind::Contracts {
            let mut child = Command::new("unzip")
                .arg("-p")
                .arg(source)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("run unzip -p {}: {e}", source.display()))?;
            let stdout = child.stdout.take().expect("piped");
            let parsed = each_record(std::io::BufReader::new(stdout), &mut each);
            let status = child
                .wait_with_output()
                .map_err(|e| format!("wait for unzip: {e}"))?;
            parsed?;
            if !status.status.success() {
                return Err(format!(
                    "unzip -p {} failed: {}",
                    source.display(),
                    String::from_utf8_lossy(&status.stderr).trim()
                ));
            }
            Ok(())
        } else {
            let file = std::fs::File::open(source)
                .map_err(|e| format!("open {}: {e}", source.display()))?;
            each_record(std::io::BufReader::new(file), &mut each)
        }
    }

    fn drop_dangling(&self) -> bool {
        true
    }
}

/// Calls `f` with the raw text of each element of the JSON array that
/// `reader` holds, in order, one element in memory at a time.
fn each_record(
    reader: impl Read,
    f: &mut dyn FnMut(&RawValue) -> Result<(), String>,
) -> Result<(), String> {
    struct Elements<'a> {
        f: &'a mut dyn FnMut(&RawValue) -> Result<(), String>,
        failed: &'a mut Option<String>,
    }
    impl<'de> Visitor<'de> for Elements<'_> {
        type Value = ();
        fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            out.write_str("a JSON array of records")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            while let Some(raw) = seq.next_element::<Box<RawValue>>()? {
                if let Err(e) = (self.f)(&raw) {
                    *self.failed = Some(e);
                    return Err(serde::de::Error::custom("stopped"));
                }
            }
            Ok(())
        }
    }
    let mut failed = None;
    let mut de = serde_json::Deserializer::from_reader(reader);
    let parsed = de.deserialize_seq(Elements {
        f,
        failed: &mut failed,
    });
    if let Some(e) = failed {
        return Err(e);
    }
    parsed.map_err(|e| format!("not a JSON array of records: {e}"))?;
    de.end().map_err(|e| format!("after the array: {e}"))
}

/// One record: its fields as raw JSON text.
struct Record<'a>(&'a BTreeMap<String, &'a RawValue>);

impl Record<'_> {
    fn raw(&self, field: &str) -> Option<&RawValue> {
        self.0.get(field).copied().filter(|r| r.get() != "null")
    }

    /// A string field: absent if missing, null, empty or blank.
    fn text(&self, field: &str) -> Result<Option<String>, String> {
        let Some(raw) = self.raw(field) else {
            return Ok(None);
        };
        let s: String =
            serde_json::from_str(raw.get()).map_err(|e| format!("{field} is not a string: {e}"))?;
        Ok((!s.trim().is_empty()).then_some(s))
    }

    /// A string field, trimmed; absent if empty.
    fn trimmed(&self, field: &str) -> Result<Option<String>, String> {
        Ok(self
            .text(field)?
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()))
    }

    /// An integer field as decimal text.
    fn int(&self, field: &str) -> Result<String, String> {
        let Some(raw) = self.raw(field) else {
            return Ok(String::new());
        };
        let n: i64 = serde_json::from_str(raw.get())
            .map_err(|e| format!("{field} is not an integer: {e}"))?;
        Ok(n.to_string())
    }

    /// A money field: its exact decimal text, the JSON number literal or
    /// the content of a string; empty if absent.
    fn money(&self, field: &str) -> Result<String, String> {
        let Some(raw) = self.raw(field) else {
            return Ok(String::new());
        };
        let text = raw.get();
        let literal = if text.starts_with('"') {
            serde_json::from_str::<String>(text).map_err(|e| format!("{field}: {e}"))?
        } else {
            text.to_owned()
        };
        let literal = literal.trim().to_owned();
        if literal.is_empty() {
            return Ok(literal);
        }
        if !is_decimal(&literal) {
            return Err(format!("{field} is not a decimal number: {literal:?}"));
        }
        Ok(literal)
    }

    /// A money field as [`Record::money`], absent also when it is the
    /// string `marker`, a publisher's text for "no value".
    fn money_or_marker(&self, field: &str, marker: &str) -> Result<String, String> {
        if let Some(raw) = self.raw(field)
            && raw.get().starts_with('"')
            && serde_json::from_str::<String>(raw.get()).is_ok_and(|s| s.trim() == marker)
        {
            return Ok(String::new());
        }
        self.money(field)
    }

    /// A date field `YYYY-MM-DD`; empty if absent.
    fn date(&self, field: &str) -> Result<String, String> {
        let Some(s) = self.trimmed(field)? else {
            return Ok(String::new());
        };
        let b = s.as_bytes();
        let ok = b.len() == 10
            && b[4] == b'-'
            && b[7] == b'-'
            && b.iter()
                .enumerate()
                .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
        if ok {
            Ok(s)
        } else {
            Err(format!("{field} is not a date YYYY-MM-DD: {s:?}"))
        }
    }

    /// A list field of JSON values; empty if absent.
    fn list(&self, field: &str) -> Result<Vec<serde_json::Value>, String> {
        let Some(raw) = self.raw(field) else {
            return Ok(Vec::new());
        };
        serde_json::from_str(raw.get()).map_err(|e| format!("{field} is not a list: {e}"))
    }
}

/// Whether `s` is a decimal number: an optional `-`, digits, and an
/// optional `.` with digits.
fn is_decimal(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = digits.split_once('.').unwrap_or((digits, "0"));
    !int.is_empty()
        && !frac.is_empty()
        && int.bytes().all(|b| b.is_ascii_digit())
        && frac.bytes().all(|b| b.is_ascii_digit())
}

/// The integer cents of a decimal of at most two decimals, as decimal
/// text; `None` for more decimals or out of `i64` range. Every
/// `precoContratual` has two (rmp #109 FINDING), and GQL in lpg has no
/// `FLOOR`, `ROUND` nor `CAST` (GF01, GA05), so the exact money sums of
/// the suite add this integer.
fn cents(decimal: &str) -> Option<String> {
    let (neg, body) = match decimal.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, decimal),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    if frac.len() > 2 {
        return None;
    }
    let units: i64 = format!("{int}{frac:0<2}").parse().ok()?;
    Some(if neg { -units } else { units }.to_string())
}

/// The string member `field` of a JSON object, trimmed; `None` if absent,
/// not a string or blank.
fn member(v: &serde_json::Value, field: &str) -> Option<String> {
    v.get(field)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The NIF of a raw NIF text: trimmed; none if empty or `-`.
fn nif(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && *s != "-")
        .map(str::to_owned)
}

/// The entity row `key, nif, name, country, nuts` (module documentation).
fn entity_row(
    nif_text: Option<&str>,
    name: Option<String>,
    country: Option<String>,
    nuts: Option<String>,
) -> Vec<String> {
    let nif = nif(nif_text);
    let key = nif.clone().unwrap_or_else(|| {
        format!(
            "~{}~{}",
            country.as_deref().unwrap_or(""),
            name.as_deref().unwrap_or("")
        )
    });
    vec![
        key,
        nif.unwrap_or_default(),
        name.unwrap_or_default(),
        country.unwrap_or_default(),
        nuts.unwrap_or_default(),
    ]
}

/// The `;`-separated array field of `items`, which has no escape (TS-26).
///
/// # Errors
///
/// An item that holds `;`.
fn array_field(items: &[String]) -> Result<String, String> {
    match items.iter().find(|s| s.contains(';')) {
        Some(s) => Err(format!("the list item {s:?} holds the delimiter")),
        None => Ok(items.join(";")),
    }
}

fn contract(r: &Record<'_>, out: &mut Rows) -> Result<(), String> {
    let id = r
        .trimmed("idcontrato")?
        .ok_or("a contract without idcontrato")?;
    let kinds: Vec<String> = r
        .list("tipoContrato")?
        .iter()
        .filter_map(|v| v.as_str().map(str::trim))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let price = r.money("precoContratual")?;
    let cents = if price.is_empty() {
        String::new()
    } else {
        cents(&price)
            .ok_or_else(|| format!("precoContratual {price:?} has more than two decimals"))?
    };
    let total = r.money("PrecoTotalEfetivo")?;
    out.push(
        t::CONTRACT,
        vec![
            id.clone(),
            r.text("objectoContrato")?.unwrap_or_default(),
            array_field(&kinds)?,
            r.date("dataPublicacao")?,
            r.date("dataCelebracaoContrato")?,
            r.int("Ano")?,
            r.int("prazoExecucao")?,
            price.clone(),
            price,
            cents,
            total.clone(),
            total,
        ],
    );

    let procedure = r.trimmed("idprocedimento")?;
    if let Some(p) = &procedure {
        out.push(
            t::PROCEDURE,
            vec![p.clone(), r.text("tipoprocedimento")?.unwrap_or_default()],
        );
        out.push(t::OF_PROCEDURE, vec![id.clone(), p.clone()]);
        if let Some(a) = r.trimmed("IDAnuncio")? {
            out.push(t::ANNOUNCES, vec![a, p.clone()]);
        }
    }

    let party = |v: &serde_json::Value| {
        entity_row(
            v.get("nifEntContrato").and_then(serde_json::Value::as_str),
            member(v, "descEntContrato"),
            member(v, "codPaisEntContrato"),
            member(v, "NUTsCod"),
        )
    };
    for e in r.list("adjudicante")? {
        let row = party(&e);
        out.push(t::CONTRACTS, vec![row[0].clone(), id.clone()]);
        out.push(t::ENTITY, row);
    }
    for e in r.list("adjudicatarios")? {
        let row = party(&e);
        out.push(t::AWARDED_TO, vec![id.clone(), row[0].clone()]);
        out.push(t::ENTITY, row);
    }
    for e in r.list("entidadesConvidadas")? {
        let row = entity_row(
            e.get("NIPCEntidade").and_then(serde_json::Value::as_str),
            member(&e, "Entidade"),
            member(&e, "AliasPais"),
            None,
        );
        out.push(t::INVITED_TO, vec![row[0].clone(), id.clone()]);
        out.push(t::ENTITY, row);
    }

    for c in r.list("CPV")? {
        let Some(code) = member(&c, "cpvID") else {
            continue;
        };
        out.push(
            t::CPV,
            vec![code.clone(), member(&c, "cpvdescricao").unwrap_or_default()],
        );
        out.push(
            t::HAS_CPV,
            vec![
                id.clone(),
                code,
                member(&c, "CPVObjeto").unwrap_or_default(),
            ],
        );
    }
    for n in r.list("NUTs")? {
        let Some(text) = n.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let (code, name) = match text.split_once(" - ") {
            Some((c, n)) => (c.trim().to_owned(), n.trim().to_owned()),
            None => (text.to_owned(), String::new()),
        };
        out.push(t::NUTS, vec![code.clone(), name]);
        out.push(t::IN_NUTS, vec![id.clone(), code]);
    }
    for l in r.list("localExecucao")? {
        let Some(place) = l.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        out.push(t::LOCATION, vec![place.to_owned()]);
        out.push(t::EXECUTED_AT, vec![id.clone(), place.to_owned()]);
    }
    Ok(())
}

fn announcement(r: &Record<'_>, out: &mut Rows) -> Result<(), String> {
    let Some(id) = r.trimmed("IDAnuncio")? else {
        return Err("an announcement without IDAnuncio".to_owned());
    };
    // `PrecoBase` is the text "Inexistente" (nonexistent) in 14 108 of
    // the announcements of 2012 to 2026, the only money value of the
    // full tier that is not a decimal number: no base price, so absent
    // (rmp #109 FINDING).
    let price = r.money_or_marker("PrecoBase", "Inexistente")?;
    out.push(
        t::ANNOUNCEMENT,
        vec![
            id,
            r.text("nAnuncio")?.unwrap_or_default(),
            r.date("dataPublicacao")?,
            price.clone(),
            price,
            r.int("Ano")?,
        ],
    );
    Ok(())
}

/// `dd/mm/yyyy hh:mm:ss` as `yyyy-mm-ddThh:mm:ss`.
fn local_datetime(field: &str, s: &str) -> Result<String, String> {
    let b = s.as_bytes();
    let ok = b.len() == 19
        && b[2] == b'/'
        && b[5] == b'/'
        && b[10] == b' '
        && b[13] == b':'
        && b[16] == b':'
        && b.iter()
            .enumerate()
            .all(|(i, c)| [2, 5, 10, 13, 16].contains(&i) || c.is_ascii_digit());
    if !ok {
        return Err(format!("{field} is not dd/mm/yyyy hh:mm:ss: {s:?}"));
    }
    Ok(format!(
        "{}-{}-{}T{}",
        &s[6..10],
        &s[3..5],
        &s[0..2],
        &s[11..19]
    ))
}

fn modification(r: &Record<'_>, year: u32, position: u64, out: &mut Rows) -> Result<(), String> {
    let contract = r
        .trimmed("idcontrato")?
        .ok_or("a modification without idcontrato")?;
    let key = format!("{year}-{position}");
    let date = match r.trimmed("modifContratoData")? {
        Some(s) => local_datetime("modifContratoData", &s)?,
        None => String::new(),
    };
    let price = r.money("modifContratoPrecoAlterado")?;
    out.push(
        t::MODIFICATION,
        vec![
            key.clone(),
            contract.clone(),
            date,
            price.clone(),
            price,
            r.int("Ano")?,
        ],
    );
    out.push(t::MODIFIES, vec![key, contract]);
    Ok(())
}

fn entity_file_row(r: &Record<'_>, out: &mut Rows) -> Result<(), String> {
    let raw_nif = r.text("nifEntidade")?;
    out.push(
        t::ENTITY,
        entity_row(
            raw_nif.as_deref(),
            r.trimmed("desigEntidade")?,
            r.trimmed("AliasPais")?,
            None,
        ),
    );
    Ok(())
}

/// rmp #109: `PrecoBase` "Inexistente" is absent; any other text that is
/// not a decimal number is still refused, and numbers keep their literal.
#[test]
fn a_money_marker_is_absent_and_other_text_is_refused() {
    let raws: Vec<(&str, Box<RawValue>)> = [
        ("marker", "\" Inexistente \""),
        ("number", "1234.50"),
        ("text", "\"1234.50\""),
        ("other", "\"N/A\""),
    ]
    .into_iter()
    .map(|(k, v)| (k, RawValue::from_string(v.to_owned()).expect("raw JSON")))
    .collect();
    let map: BTreeMap<String, &RawValue> =
        raws.iter().map(|(k, v)| ((*k).to_owned(), &**v)).collect();
    let r = Record(&map);
    let m = |f: &str| r.money_or_marker(f, "Inexistente");
    assert_eq!(m("marker"), Ok(String::new()));
    assert_eq!(m("number"), Ok("1234.50".to_owned()));
    assert_eq!(m("text"), Ok("1234.50".to_owned()));
    assert_eq!(m("missing"), Ok(String::new()));
    assert!(
        m("other")
            .expect_err("refused")
            .contains("not a decimal number")
    );
    assert!(r.money("marker").is_err(), "money alone refuses the marker");
}
