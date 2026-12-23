//! CSV (TS-26 Export layouts; FR-IMP-001, FR-IMP-006; rmp #59).
//!
//! **Files.** A graph export writes one node file (`:ID`, `:LABEL`, then
//! one column per property name) and one edge file (`:START_ID`,
//! `:END_ID`, `:TYPE`, then the property columns); the property columns
//! are the union of the property names, and an absent property is an
//! empty field. Fields are quoted as RFC 4180 requires (`csv` 1.4.0).
//! Inside an array or `:LABEL` field the elements are separated by the
//! array delimiter, `;` on export, and every other character is text: there
//! is no escape, as in Neo4j (rmp #456). A string list or a label that holds
//! `;` is written in the lexical form of `LIST<STRING>`: the property's
//! column type is then `lpg:LIST<STRING>`, the label column's header
//! [`LABELS_HEADER`].
//!
//! **Column types** (TS-26 table, [`Kind`]): a uniform property of a
//! Neo4j type has that column type (`long`, `double`, `boolean`, `string`,
//! `date`, `localtime`, `time`, `localdatetime`, `datetime`, `point`, and
//! `<type>[]`); any other uniform type is `lpg:<type name>`; a mixed
//! property, or a string property that holds an empty string, is
//! `lpg:annotated`, each value written `<type name>:<lexical form>`. A
//! property name that holds `:`, or is empty, fails the export with 22N11.
//!
//! **Header grammar** on import: `<name>:lpg:<type name>` and
//! `<name>:lpg:annotated`, else APOC's field grammar `name`, `:type`,
//! `{options}`, `(idspace)`, `[]`, ported to a hand-written parser from
//! APOC's `CsvHeaderField` and `CsvLoaderConstants.FIELD_PATTERN`
//! (R-APOC @ `e52bc20`
//! `core/src/main/java/apoc/export/csv/CsvHeaderField.java`,
//! `CsvLoaderConstants.java:28-36`; Apache-2.0,
//! `Copyright (c) "Neo4j" Neo4j Sweden AB [http://neo4j.com]`; notice in
//! `LICENSE-APACHE`). Type names are read case-insensitively; `int`, `short` and `byte` read as
//! `long`, `float` as `double` (TS-26; Neo4j's `DataFactories` and
//! `Extractors` were studied, GPL, nothing copied). Neo4j input (TS-26
//! item A): id spaces, `:IGNORE`, a one-byte delimiter and array
//! delimiter, and labels or an edge type per file. A named `:ID` column
//! connects edges only: input identifiers are not stored (FR-IMP-005).

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::export::{Analysis, ContentsMap, Rows, Seen, each_edge, each_node};
use super::files::{ITEM, Outputs, Reader, RecordMemory, TEXT_COPIES, Writer, io_error};
use super::model::{
    EdgeIn, Invalid, NodeIn, Pos, Sink, Source, annotated_value, give, lexical_error, typed_value,
};
use super::{ExportSummary, ImportRequest, InputFile, invalid_argument, invalid_input};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::storage::Storage;
use crate::storage::engine::Engine;
use crate::storage::graph::Graph;
use crate::storage::pool::Pool;
use crate::sync::Arc;
use crate::tx::Transaction;
use crate::types::lexical::{Contents, NoContents, TypeName, annotated, float_text, lexical_with};
use crate::types::{Point, Srid, Value};

/// The column type of a property or result column (TS-26 table).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A Neo4j column type, of a list column if `list`.
    Neo4j(TypeName, bool),
    /// `lpg:<type name>`.
    Lpg(TypeName),
    /// `lpg:annotated`.
    Annotated,
}

/// The Neo4j type name of a column of values of type `t`, if one applies.
fn neo4j_name(t: &TypeName) -> Option<&'static str> {
    Some(match t {
        TypeName::Boolean => "boolean",
        TypeName::Integer => "long",
        TypeName::Float => "double",
        TypeName::String => "string",
        TypeName::Date => "date",
        TypeName::LocalTime => "localtime",
        TypeName::ZonedTime => "time",
        TypeName::LocalDateTime => "localdatetime",
        TypeName::ZonedDateTime => "datetime",
        TypeName::Point => "point",
        _ => return None,
    })
}

/// The column type of values `seen` (TS-26 table).
pub(crate) fn kind_of(seen: &Seen) -> Kind {
    let Some(t) = seen.uniform() else {
        return Kind::Annotated;
    };
    if seen.empty_string {
        return Kind::Annotated;
    }
    // Neo4j 2026.09.0 refuses a point with a non-finite coordinate
    // (measured, rmp #59 FINDING 436): such a `point` or `point[]` column
    // is an `lpg:` column (DECISION 445, 448).
    if seen.non_finite_point {
        return Kind::Lpg(t.clone());
    }
    if neo4j_name(t).is_some() {
        return Kind::Neo4j(t.clone(), false);
    }
    // A `string[]` field has no escape for its delimiter (rmp #456).
    if seen.delimiter {
        return Kind::Lpg(t.clone());
    }
    if let TypeName::List(Some(inner)) = t
        && neo4j_name(inner).is_some()
    {
        return Kind::Neo4j((**inner).clone(), true);
    }
    Kind::Lpg(t.clone())
}

/// The header field of property `name` of column type `kind`.
///
/// # Errors
///
/// 22N11 for a name that holds `:` or is empty: APOC's field grammar
/// names a column `[^:]*` (`CsvLoaderConstants.java:29`).
pub(crate) fn header_field(name: &str, kind: &Kind) -> Result<String, Error> {
    if name.is_empty() || name.contains(':') {
        return Err(invalid_argument(&format!(
            "the property name {name:?} cannot be a CSV column name"
        )));
    }
    Ok(match kind {
        Kind::Neo4j(t, false) => format!("{name}:{}", neo4j_name(t).expect("a Neo4j type")),
        Kind::Neo4j(t, true) => format!("{name}:{}[]", neo4j_name(t).expect("a Neo4j type")),
        Kind::Lpg(t) => format!("{name}:lpg:{t}"),
        Kind::Annotated => format!("{name}:lpg:annotated"),
    })
}

/// The text of a value in a Neo4j column: a string as itself, a float in
/// the float form (`NaN`, `Infinity`, `-Infinity` included), every other
/// value in its lexical form.
fn neo4j_text(v: &Value, c: &dyn Contents) -> String {
    match v {
        Value::String(s) => s.to_string(),
        Value::Float(x) => float_text(*x),
        v => lexical_with(v, c),
    }
}

/// The field of value `v` in a column of type `kind`; `pre` is its
/// lexical form when already rendered with its contents.
pub(crate) fn field(v: &Value, kind: &Kind, c: &dyn Contents) -> String {
    match kind {
        Kind::Neo4j(_, false) => neo4j_text(v, c),
        Kind::Neo4j(_, true) => {
            let Value::List(items) = v else {
                return neo4j_text(v, c);
            };
            let items: Vec<String> = items.iter().map(|i| neo4j_text(i, c)).collect();
            items.join(";")
        }
        Kind::Lpg(_) => lexical_with(v, c),
        Kind::Annotated => annotated(v, c),
    }
}

fn csv_error(e: ::csv::Error) -> Error {
    match e.into_kind() {
        ::csv::ErrorKind::Io(e) => io_error(e),
        _ => crate::api::internal("a CSV write failed"),
    }
}

fn writer(w: &mut Writer) -> ::csv::Writer<&mut Writer> {
    ::csv::WriterBuilder::new().flexible(true).from_writer(w)
}

/// The header field of a label column whose fields are the lexical form of
/// a `LIST<STRING>`: that of a node file with a label that a `:LABEL`
/// field cannot hold ([`Analysis::typed_labels`]).
const LABELS_HEADER: &str = ":LABEL:lpg:LIST<STRING>";

/// The header field of the label column of nodes `a`.
pub(crate) fn labels_header(a: &Analysis) -> &'static str {
    if a.typed_labels {
        LABELS_HEADER
    } else {
        ":LABEL"
    }
}

/// The labels field of a node in the column of [`labels_header`]: empty
/// without labels.
pub(crate) fn labels_field(labels: &[String], a: &Analysis) -> String {
    if a.typed_labels && !labels.is_empty() {
        super::export::labels_lexical(labels)
    } else {
        labels.join(";")
    }
}

/// Writes graph `g` to the node file `files[0]` and the edge file
/// `files[1]` of `out`, with the column types of `a`.
///
/// # Errors
///
/// 22N11 for a property name a CSV column cannot hold; storage and I/O
/// errors.
pub(crate) fn write_graph(
    engine: &Engine,
    tx: &mut Transaction,
    g: &Graph,
    a: &Analysis,
    out: &mut Outputs<'_>,
    files: &[usize],
    summary: &mut ExportSummary,
) -> Result<(), Error> {
    let columns = |m: &BTreeMap<String, Seen>| -> Result<Vec<(String, Kind, String)>, Error> {
        m.iter()
            .map(|(n, s)| {
                let k = kind_of(s);
                let h = header_field(n, &k)?;
                Ok((n.clone(), k, h))
            })
            .collect()
    };
    let (node_cols, edge_cols) = (columns(&a.node)?, columns(&a.edge)?);
    {
        let mut w = writer(out.writer(files[0]));
        let mut head = vec![":ID".to_owned(), labels_header(a).to_owned()];
        head.extend(node_cols.iter().map(|(_, _, h)| h.clone()));
        w.write_record(&head).map_err(csv_error)?;
        each_node(engine, tx, g, &mut |n| {
            let mut rec = vec![n.id.to_string(), labels_field(&n.labels, a)];
            for (name, kind, _) in &node_cols {
                rec.push(match n.props.iter().find(|(k, _)| k == name) {
                    Some((_, v)) => field(v, kind, &NoContents),
                    None => String::new(),
                });
            }
            summary.nodes += 1;
            w.write_record(&rec).map_err(csv_error)
        })?;
        w.flush().map_err(io_error)?;
    }
    let mut w = writer(out.writer(files[1]));
    let mut head = vec![
        ":START_ID".to_owned(),
        ":END_ID".to_owned(),
        ":TYPE".to_owned(),
    ];
    head.extend(edge_cols.iter().map(|(_, _, h)| h.clone()));
    w.write_record(&head).map_err(csv_error)?;
    each_edge(engine, tx, g, &mut |e| {
        let mut rec = vec![e.src.to_string(), e.dst.to_string(), e.ty.clone()];
        for (name, kind, _) in &edge_cols {
            rec.push(match e.props.iter().find(|(k, _)| k == name) {
                Some((_, v)) => field(v, kind, &NoContents),
                None => String::new(),
            });
        }
        summary.edges += 1;
        w.write_record(&rec).map_err(csv_error)
    })?;
    w.flush().map_err(io_error)
}

/// Writes the rows of a query result: one record per row, a column per
/// result column, typed as a property column is; a null is an empty
/// field. The rows are spooled first ([`super::export`]), since the column
/// types depend on every row.
///
/// # Errors
///
/// The statement's errors; 22N11 for a column name a CSV column cannot
/// hold; storage and I/O errors.
pub(crate) fn write_rows(
    engine: &Engine,
    rows: &mut dyn Rows,
    w: &mut Writer,
    summary: &mut ExportSummary,
) -> Result<(), Error> {
    let columns = rows.columns();
    let mut seen = vec![Seen::default(); columns.len()];
    let memory =
        (engine.core().accountant.cap() / 64).clamp(crate::storage::sort::MIN_MEMORY, 16 << 20);
    let mut spool = engine.sorter(memory)?;
    let mut contents = ContentsMap::default();
    let mut n = 0u64;
    while let Some(row) = rows.next_row(&mut contents)? {
        // Each cell: its value, and its lexical form when it holds nodes
        // or edges, rendered now with their contents.
        let mut cells = Vec::with_capacity(row.len() * 2);
        for (i, v) in row.iter().enumerate() {
            if *v != Value::Null {
                seen[i].add(v);
            }
            cells.push((2 * i as u64, v.clone()));
            let (mut ns, mut es) = (Vec::new(), Vec::new());
            super::export::elements(v, &mut ns, &mut es);
            if !ns.is_empty() || !es.is_empty() {
                cells.push((2 * i as u64 + 1, Value::string(&lexical_with(v, &contents))));
            }
        }
        let mut b = Vec::new();
        crate::types::record::encode(&[], &cells, &mut b)
            .map_err(|_| invalid_argument("a result row too large to export"))?;
        spool.push(&n.to_be_bytes(), &b)?;
        n += 1;
        contents = ContentsMap::default();
    }
    let kinds: Vec<Kind> = seen.iter().map(kind_of).collect();
    let mut cw = writer(w);
    let head = columns
        .iter()
        .zip(&kinds)
        .map(|(c, k)| header_field(c, k))
        .collect::<Result<Vec<_>, _>>()?;
    cw.write_record(&head).map_err(csv_error)?;
    let mut sorted = spool.finish()?;
    while let Some((_, b)) = sorted.next_record()? {
        let (_, cells) = crate::types::record::decode(b)
            .ok_or_else(|| crate::api::internal("a spooled row does not decode"))?;
        let mut rec = Vec::with_capacity(columns.len());
        for (i, kind) in kinds.iter().enumerate() {
            let v = cells
                .iter()
                .find(|(k, _)| *k == 2 * i as u64)
                .map(|(_, v)| v);
            let pre =
                cells
                    .iter()
                    .find(|(k, _)| *k == 2 * i as u64 + 1)
                    .and_then(|(_, v)| match v {
                        Value::String(s) => Some(s.to_string()),
                        _ => None,
                    });
            rec.push(match (v, pre) {
                (None | Some(Value::Null), _) => String::new(),
                (Some(v), Some(pre)) => match kind {
                    Kind::Annotated => format!("{}:{pre}", TypeName::of(v)),
                    _ => pre,
                },
                (Some(v), None) => field(v, kind, &NoContents),
            });
        }
        cw.write_record(&rec).map_err(csv_error)?;
        summary.rows += 1;
    }
    cw.flush().map_err(io_error)
}

// ---------------------------------------------------------------------------
// Import.

/// The type of a property column on import.
#[derive(Debug, Clone, PartialEq)]
enum ColType {
    /// A Neo4j scalar type, of an array column if the flag is set.
    Neo4j(TypeName, bool),
    Lpg(TypeName),
    Annotated,
}

/// One header field on import.
#[derive(Debug, Clone, PartialEq)]
enum Field {
    /// `name:ID(space)`: the id space, and the property name, empty for
    /// an unnamed column.
    Id(String, String),
    StartId(String),
    EndId(String),
    /// The label column: `:LABEL`, or, if set, [`LABELS_HEADER`].
    Label(bool),
    Type,
    Ignore,
    Property {
        name: String,
        ty: ColType,
        /// The header's `{options}`: a point's `srid` or `crs`.
        options: Vec<(String, String)>,
    },
}

/// The options of `{k: v, …}`, as APOC's `KEY_VALUE_PATTERN` reads them
/// (`CsvLoaderConstants.java:31-32`).
fn options(text: &str) -> Vec<(String, String)> {
    text.split(',')
        .filter_map(|kv| {
            let (k, v) = kv.split_once(':')?;
            let (k, v) = (k.trim(), v.trim());
            (!k.is_empty() && !v.is_empty()).then(|| (k.to_owned(), v.to_owned()))
        })
        .collect()
}

/// Parses header field `raw` (module documentation).
///
/// # Errors
///
/// 22N05 for a malformed field (TS-26: a malformed header fails the
/// import).
fn parse_field(raw: &str) -> Result<Field, Error> {
    let bad = || invalid_input("a malformed CSV header field");
    if let Some(i) = raw.find(":lpg:") {
        let name = &raw[..i];
        let t = &raw[i + 5..];
        if raw.eq_ignore_ascii_case(LABELS_HEADER) {
            return Ok(Field::Label(true));
        }
        if name.contains(':') {
            return Err(bad());
        }
        let ty = if t == "annotated" {
            ColType::Annotated
        } else {
            ColType::Lpg(TypeName::parse(t).ok_or_else(bad)?)
        };
        return Ok(Field::Property {
            name: name.to_owned(),
            ty,
            options: Vec::new(),
        });
    }
    // `^(?<name>[^:]*)(:(?<type>\w+))?(?<optPar>\{.*})?(\((?<idspace>[-a-zA-Z_0-9]+)\))?(?<array>\[\])?$`
    let (name, mut rest) = match raw.find(':') {
        Some(i) => (&raw[..i], &raw[i..]),
        None => (raw, ""),
    };
    let mut ty = None;
    if let Some(r) = rest.strip_prefix(':') {
        let n = r
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        if n == 0 {
            return Err(bad());
        }
        ty = Some(&r[..n]);
        rest = &r[n..];
    }
    let mut opts = Vec::new();
    if rest.starts_with('{') {
        let close = rest.rfind('}').ok_or_else(bad)?;
        opts = options(&rest[1..close]);
        rest = &rest[close + 1..];
    }
    let mut space = String::new();
    if let Some(r) = rest.strip_prefix('(') {
        let close = r.find(')').ok_or_else(bad)?;
        space = r[..close].to_owned();
        if space.is_empty()
            || !space
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(bad());
        }
        rest = &r[close + 1..];
    }
    let array = match rest {
        "" => false,
        "[]" => true,
        _ => return Err(bad()),
    };
    let upper = ty.map(str::to_ascii_uppercase);
    let special = |f: Field| {
        if array { Err(bad()) } else { Ok(f) }
    };
    let neo4j = |t: TypeName| -> Result<Field, Error> {
        if !space.is_empty() {
            return Err(bad());
        }
        Ok(Field::Property {
            name: name.to_owned(),
            ty: ColType::Neo4j(t, array),
            options: opts.clone(),
        })
    };
    match upper.as_deref() {
        Some("ID") => special(Field::Id(space.clone(), name.to_owned())),
        Some("START_ID") => special(Field::StartId(space.clone())),
        Some("END_ID") => special(Field::EndId(space.clone())),
        Some("LABEL") => Ok(Field::Label(false)),
        Some("TYPE") => special(Field::Type),
        Some("IGNORE") => Ok(Field::Ignore),
        None | Some("STRING") => neo4j(TypeName::String),
        Some("LONG" | "INT" | "SHORT" | "BYTE") => neo4j(TypeName::Integer),
        Some("DOUBLE" | "FLOAT") => neo4j(TypeName::Float),
        Some("BOOLEAN") => neo4j(TypeName::Boolean),
        Some("DATE") => neo4j(TypeName::Date),
        Some("LOCALTIME") => neo4j(TypeName::LocalTime),
        Some("TIME") => neo4j(TypeName::ZonedTime),
        Some("LOCALDATETIME") => neo4j(TypeName::LocalDateTime),
        Some("DATETIME") => neo4j(TypeName::ZonedDateTime),
        Some("POINT") => neo4j(TypeName::Point),
        Some(_) => Err(bad()),
    }
}

/// A point of a Neo4j map `{k: v, …}` with the keys `x`, `y`, `z`,
/// `longitude`, `latitude`, `height`, `srid` and `crs`, the header's
/// options merged in, the value's winning (Neo4j's `PointValue`, GPL,
/// studied only: TS-26 point column). `None` for a value that holds
/// anything else: a key twice, an unknown key, a part that is not `k: v`, or
/// Cartesian and geographic names together (rmp #439).
fn neo4j_point(text: &str, header: &[(String, String)]) -> Option<Point> {
    let body = text.trim().strip_prefix('{')?.strip_suffix('}')?;
    let mut m: BTreeMap<String, String> = header
        .iter()
        .map(|(k, v)| {
            (
                k.to_ascii_lowercase(),
                v.trim_matches(['\'', '"']).to_owned(),
            )
        })
        .collect();
    let mut given: Vec<String> = Vec::new();
    for part in body.split(',') {
        let (k, v) = part.split_once(':')?;
        let (k, v) = (
            k.trim().to_ascii_lowercase(),
            v.trim().trim_matches(['\'', '"']),
        );
        let known = matches!(
            k.as_str(),
            "x" | "y" | "z" | "longitude" | "latitude" | "height" | "srid" | "crs"
        );
        if !known || v.is_empty() || given.contains(&k) {
            return None;
        }
        m.insert(k.clone(), v.to_owned());
        given.push(k);
    }
    let num = |k: &str| -> Option<Option<f64>> {
        match m.get(k) {
            None => Some(None),
            Some(v) => Some(Some(match v.as_str() {
                "NaN" => f64::NAN,
                "Infinity" => f64::INFINITY,
                "-Infinity" => f64::NEG_INFINITY,
                v => v.parse().ok()?,
            })),
        }
    };
    let geo = m.contains_key("longitude") || m.contains_key("latitude");
    if geo && (m.contains_key("x") || m.contains_key("y"))
        || m.contains_key("z") && m.contains_key("height")
    {
        return None;
    }
    let (x, y) = if geo {
        (num("longitude")??, num("latitude")??)
    } else {
        (num("x")??, num("y")??)
    };
    let z = num("z")?.or(num("height")?);
    let srid = match (m.get("srid"), m.get("crs")) {
        (Some(_), Some(_)) => return None,
        (Some(s), None) => Srid::from_code(s.parse().ok()?)?,
        (None, Some(c)) => match c.to_ascii_lowercase().as_str() {
            "cartesian" => Srid::Cartesian2D,
            "cartesian-3d" => Srid::Cartesian3D,
            "wgs-84" => Srid::Wgs84_2D,
            "wgs-84-3d" => Srid::Wgs84_3D,
            _ => return None,
        },
        (None, None) => match (geo, z.is_some()) {
            (false, false) => Srid::Cartesian2D,
            (false, true) => Srid::Cartesian3D,
            (true, false) => Srid::Wgs84_2D,
            (true, true) => Srid::Wgs84_3D,
        },
    };
    match z {
        Some(z) => Point::new(srid, &[x, y, z]),
        None => Point::new(srid, &[x, y]),
    }
}

/// The number of `text` in a `double` or `float` column (TS-26; rmp #453),
/// in the forms that Neo4j's import takes, measured on 2026.09.0: a decimal
/// number with an optional `f` or `d` suffix, `NaN` or `Infinity`, each with
/// an optional sign, between spaces. `None` for any other text; for a
/// hexadecimal number, which Neo4j also takes; and for a number past the
/// range of the type, which Neo4j stores as an infinity.
fn neo4j_double(text: &str) -> Option<f64> {
    let text = text.trim();
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    match unsigned {
        "NaN" => return Some(f64::NAN),
        "Infinity" if text.starts_with('-') => return Some(f64::NEG_INFINITY),
        "Infinity" => return Some(f64::INFINITY),
        _ => {}
    }
    // `f64::from_str` takes more words than these two, in any case.
    if !unsigned.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let number = text.strip_suffix(['f', 'F', 'd', 'D']).unwrap_or(text);
    number.parse().ok().filter(|x: &f64| x.is_finite())
}

/// The value of `text` in a Neo4j column of type `t`.
fn neo4j_value(t: &TypeName, text: &str, options: &[(String, String)]) -> Result<Value, Error> {
    let err = || lexical_error(t);
    Ok(match t {
        TypeName::String => Value::string(text),
        TypeName::Integer => Value::Int(text.parse().map_err(|_| err())?),
        TypeName::Float => Value::Float(neo4j_double(text).ok_or_else(err)?),
        TypeName::Boolean => {
            if text.eq_ignore_ascii_case("true") {
                Value::Bool(true)
            } else if text.eq_ignore_ascii_case("false") {
                Value::Bool(false)
            } else {
                return Err(err());
            }
        }
        TypeName::Point => match Point::parse(text).or_else(|| neo4j_point(text, options)) {
            Some(p) => Value::Point(Box::new(p)),
            None => return Err(err()),
        },
        t => typed_value(t, text)?,
    })
}

/// The value of a non-empty field `text` of a property column.
fn property_value(
    ty: &ColType,
    text: &str,
    options: &[(String, String)],
    adelim: char,
) -> Result<Value, Error> {
    match ty {
        ColType::Neo4j(t, false) => neo4j_value(t, text, options),
        ColType::Neo4j(t, true) => Ok(Value::List(
            text.split(adelim)
                .map(|e| neo4j_value(t, e, options))
                .collect::<Result<Vec<_>, _>>()?
                .into(),
        )),
        ColType::Lpg(t) => typed_value(t, text),
        ColType::Annotated => annotated_value(text),
    }
}

/// The CSV files of an import request.
pub(crate) struct Input<'s> {
    storage: &'s dyn Storage,
    location: PathBuf,
    nodes: Vec<InputFile>,
    edges: Vec<InputFile>,
    delimiter: u8,
    array: u8,
    ids: super::IdType,
    /// The threads that convert records.
    workers: usize,
    /// The engine whose cap holds the records in flight.
    engine: Engine,
}

impl<'s> Input<'s> {
    /// The input with its records converted on `workers` threads, the
    /// batches in flight reserved from `engine`'s cap (rmp #216; [`par`]).
    /// The records reach the sink in file order, as with one thread.
    ///
    /// [`par`]: super::par
    pub(crate) fn new(
        storage: &'s dyn Storage,
        req: &ImportRequest,
        workers: usize,
        engine: &Engine,
    ) -> Input<'s> {
        Input {
            storage,
            location: req.location.clone(),
            nodes: req.nodes.clone(),
            edges: req.edges.clone(),
            delimiter: req.delimiter,
            array: req.array_delimiter,
            ids: req.id_type,
            workers: workers.max(1),
            engine: Engine::handle(engine.core_arc()),
        }
    }
}

/// Reads the CSV text of `r`, named `name`, with `delimiter`: its header,
/// then calls `f` with each record's line and fields, or an invalid record
/// for a record that is not UTF-8 or has the wrong number of fields.
///
/// # Errors
///
/// 22N05 for a malformed or missing header; I/O errors; those of `f`.
pub(crate) fn read_file(
    r: impl std::io::Read,
    name: &Arc<str>,
    delimiter: u8,
    f: &mut RecordFn<'_>,
) -> Result<(), Error> {
    let (mut rd, fields) = open_csv(r, delimiter)?;
    let mut rec = ::csv::ByteRecord::new();
    loop {
        if !rd.read_byte_record(&mut rec).map_err(csv_error)? {
            return Ok(());
        }
        let line = rec.position().map_or(0, ::csv::Position::line);
        let item = record_values(&rec, fields.len(), name, line);
        f(&fields, line, item)?;
    }
}

/// A CSV reader of `r` with `delimiter`, past its header, and the header.
///
/// # Errors
///
/// 22N05 for a malformed or missing header; I/O errors.
fn open_csv<R: std::io::Read>(
    r: R,
    delimiter: u8,
) -> Result<(::csv::Reader<R>, Vec<Field_>), Error> {
    let mut rd = csv_reader(r, delimiter);
    let mut rec = ::csv::ByteRecord::new();
    let more = rd.read_byte_record(&mut rec).map_err(csv_error)?;
    if !more {
        return Err(invalid_input("a CSV file without a header"));
    }
    let mut fields = Vec::with_capacity(rec.len());
    for raw in rec.iter() {
        let raw = std::str::from_utf8(raw)
            .map_err(|_| invalid_input("a CSV header that is not UTF-8"))?;
        fields.push(Field_(parse_field(raw)?));
    }
    Ok((rd, fields))
}

/// The fields of record `rec` on `line` of file `name`, whose header has
/// `width` fields, or an invalid record for a wrong field count or a field
/// that is not UTF-8.
fn record_values(
    rec: &::csv::ByteRecord,
    width: usize,
    name: &Arc<str>,
    line: u64,
) -> Result<Vec<String>, Invalid> {
    let bad = |why: &str| {
        Err(Invalid::new(
            name,
            Pos::Line(line),
            None,
            codes::C22N05,
            &format!("input failed validation: {why}"),
        ))
    };
    if rec.len() != width {
        return bad("a CSV record whose field count differs from its header");
    }
    rec.iter()
        .map(|b| std::str::from_utf8(b).map(str::to_owned))
        .collect::<Result<Vec<_>, _>>()
        .or_else(|_| bad("a CSV record that is not UTF-8"))
}

/// Raw bytes of the records of one chunk of a parallel read, at most
/// (one longer record is a chunk of its own). Tests use small chunks, so
/// that small files have many.
const BATCH_BYTES: usize = if cfg!(test) { 64 } else { 64 << 10 };

/// Records of one chunk of a parallel read, at most.
const BATCH_RECORDS: usize = if cfg!(test) { 4 } else { 512 };

/// Bytes the splitter asks of the input per read.
const READ_BYTES: usize = if cfg!(test) { 7 } else { 64 << 10 };

/// Memory charged per field of a record in flight besides its text: the
/// field's `String` and its `Value` or name copy, with allocation
/// overhead. A fixed estimate, as [`super::model::ENTRY_OVERHEAD`] is.
const FIELD_OVERHEAD: u64 = 96;

/// Memory charged per record in flight besides its fields: the record's
/// `NodeIn` or `EdgeIn` and their vectors.
const RECORD_OVERHEAD: u64 = 256;

/// The cap's share a parallel read may hold in chunks: a sixteenth, as a
/// sort of the load ([`super::fast`]).
fn window_memory(engine: &Engine) -> u64 {
    engine.core().accountant.cap() / 16
}

/// The UTF-8 byte order mark, which a CSV reader strips from the start of
/// its input.
const BOM: &[u8] = b"\xef\xbb\xbf";

/// A state of [`Split`]: the states of `csv-core`'s reader (`NfaState`,
/// csv-core 0.1.13 `src/reader.rs` `transition_nfa`) that decide where a
/// record ends, with the CSV options an import uses (quote `"`, doubled
/// quotes, no escape, no comment, any of `\r`, `\n` and `\r\n` ends a
/// record).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum St {
    /// `StartRecord`: between records; a line break is an empty line.
    Record,
    /// `CRLF`: a record ended with `\r`; a `\n` next is part of its end.
    Cr,
    /// `StartField`.
    Field,
    /// `InField`: a quote here is text.
    InField,
    /// `InQuotedField`.
    Quoted,
    /// `InDoubleEscapedQuote`: a quote ended or doubles.
    QuoteQuote,
}

/// Finds where records end in CSV bytes read in order, as `csv-core`
/// reads them (rmp #216): a record ends at a line break outside quotes,
/// and only a quote that starts a field opens quotes. After the end of a
/// record, a fresh reader of the following bytes reads exactly the
/// records, fields and line numbers a reader of the whole input reads from
/// there, so the bytes between two ends can be read on any thread.
///
/// Polars splits a CSV file at line breaks outside quotes by the parity
/// of the quotes before them (R-POLARS @ `8aad316`
/// `crates/polars-io/src/csv/read/parser.rs:669-790`, `CountLines`; MIT,
/// studied, nothing copied), which reads a quote inside an unquoted field
/// differently from `csv-core`; DuckDB's parallel reader guesses where a
/// range's first record starts and fails the read when the guesses of
/// two ranges disagree (R-DUCKDB @ `7d751a9`
/// `src/execution/operator/csv_scanner/scanner/string_value_scanner.cpp:1975-2050`,
/// `SetStart`; `src/execution/operator/csv_scanner/util/csv_validator.cpp:20-45`,
/// `ThreadLines::Verify`; MIT, studied). An import must read every input
/// exactly as one thread does, so this scan follows `csv-core`'s states on
/// one thread, ahead of the threads that read the fields.
struct Split {
    delimiter: u8,
    st: St,
}

impl Split {
    fn new(delimiter: u8) -> Split {
        Split {
            delimiter,
            st: St::Record,
        }
    }

    /// Reads `b`; `true` if a record ends with it (after it a fresh reader
    /// starts as a reader of the whole input continues).
    #[inline]
    fn step(&mut self, b: u8) -> bool {
        let mut st = self.st;
        if st == St::Cr {
            if b == b'\n' {
                self.st = St::Record;
                return false;
            }
            st = St::Record;
        }
        if st == St::Record {
            if b == b'\n' || b == b'\r' {
                self.st = St::Record;
                return false;
            }
            st = St::Field;
        }
        let (next, end) = match (st, b) {
            (St::Quoted, b'"') => (St::QuoteQuote, false),
            (St::Quoted, _) => (St::Quoted, false),
            (St::Field, b'"') | (St::QuoteQuote, b'"') => (St::Quoted, false),
            (_, b'\n') => (St::Record, true),
            (_, b'\r') => (St::Cr, true),
            (_, b) if b == self.delimiter => (St::Field, false),
            _ => (St::InField, false),
        };
        self.st = next;
        end
    }
}

/// Memory charged per field of the header, which stays while the file is
/// read: its parsed form, and its place in the reader's record.
const HEADER_FIELD: u64 = 256;

/// A chunk of a parallel read: whole records, and the line breaks of the
/// file before them.
struct Chunk<'p> {
    bytes: Vec<u8>,
    lines_before: u64,
    /// The memory of the chunk and its records past the allowance.
    _held: RecordMemory<'p>,
}

/// The bytes that separate the items of a header's list columns: the array
/// delimiter of an array or `:LABEL` column, and `,` of an `lpg:` column.
#[derive(Debug, Clone, Copy, Default)]
struct Separators {
    array: Option<u8>,
    lexical: bool,
}

impl Separators {
    fn of(fields: &[Field_], array: u8) -> Separators {
        let any = |p: fn(&Field) -> bool| fields.iter().any(|f| p(&f.0));
        Separators {
            array: any(|f| {
                matches!(
                    f,
                    Field::Label(false)
                        | Field::Property {
                            ty: ColType::Neo4j(_, true),
                            ..
                        }
                )
            })
            .then_some(array),
            lexical: any(|f| {
                matches!(
                    f,
                    Field::Label(true)
                        | Field::Property {
                            ty: ColType::Lpg(_) | ColType::Annotated,
                            ..
                        }
                )
            }),
        }
    }

    /// The items `bytes` may hold.
    fn count(self, bytes: &[u8]) -> u64 {
        let n = |b: u8| bytes.iter().filter(|x| **x == b).count() as u64;
        self.array.map_or(0, n) + if self.lexical { n(b',') } else { 0 }
    }
}

/// Cuts the CSV text of `r` into chunks of whole records ([`Split`]):
/// the header first, then chunks of at most [`BATCH_RECORDS`] records
/// that end at the first record end at or after [`BATCH_BYTES`] bytes.
/// A chunk never starts with a byte order mark, which a fresh reader
/// would strip. A record longer than a chunk makes a chunk of its own.
/// The memory of a long record is charged as its text grows, then when its
/// chunk is cut, before it is parsed ([`RecordMemory`]; rmp #387).
struct Chunks<'p, R> {
    r: R,
    pool: &'p Pool,
    grow: RecordMemory<'p>,
    separators: Separators,
    split: Split,
    buf: Vec<u8>,
    /// Bytes of `buf` already scanned, and the record ends among them:
    /// (position, records up to it, line breaks before it).
    scanned: usize,
    ends: Vec<(usize, usize, u64)>,
    /// Records ended in the scanned bytes, and line breaks in them.
    records: usize,
    lines: u64,
    /// Line breaks of the file before `buf`.
    lines_before: u64,
    eof: bool,
    header: bool,
}

impl<'p, R: std::io::Read> Chunks<'p, R> {
    fn new(r: R, delimiter: u8, pool: &'p Pool) -> Chunks<'p, R> {
        Chunks {
            r,
            pool,
            grow: RecordMemory::new(Some(pool)),
            separators: Separators::default(),
            split: Split::new(delimiter),
            buf: Vec::new(),
            scanned: 0,
            ends: Vec::new(),
            records: 0,
            lines: 0,
            lines_before: 0,
            eof: false,
            header: true,
        }
    }

    /// Reads more input into `buf`; `false` at its end.
    fn fill(&mut self) -> Result<bool, Error> {
        if self.eof {
            return Ok(false);
        }
        let at = self.buf.len();
        // The buffer doubles as it grows.
        self.grow.need(2 * (at + READ_BYTES) as u64)?;
        self.buf.resize(at + READ_BYTES, 0);
        let n = loop {
            match self.r.read(&mut self.buf[at..]) {
                Ok(n) => break n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.buf.truncate(at);
                    return Err(io_error(e));
                }
            }
        };
        self.buf.truncate(at + n);
        self.eof = n == 0;
        Ok(n > 0)
    }

    /// Scans the unscanned bytes of `buf`.
    fn scan(&mut self) {
        // The byte order mark at the start of the file is stripped by the
        // reader of the header, as by a reader of the whole file.
        if self.header && self.scanned == 0 {
            if self.buf.len() < BOM.len() && !self.eof {
                return;
            }
            if self.buf.starts_with(BOM) {
                self.scanned = BOM.len();
            }
        }
        while self.scanned < self.buf.len() {
            let b = self.buf[self.scanned];
            self.scanned += 1;
            self.lines += u64::from(b == b'\n');
            if self.split.step(b) {
                self.records += 1;
                self.ends.push((self.scanned, self.records, self.lines));
            }
        }
    }

    /// The end of the chunk to cut, if one can be cut now, with the
    /// records and line breaks before it: the header's end, else the
    /// first record end at or after [`BATCH_BYTES`] or at
    /// [`BATCH_RECORDS`] records whose next bytes are known not to be a
    /// byte order mark; at the end of the input, all of it.
    fn cut(&self) -> Option<(usize, usize, u64)> {
        for &(at, records, lines) in &self.ends {
            if !(self.header || at >= BATCH_BYTES || records >= BATCH_RECORDS) {
                continue;
            }
            let next = &self.buf[at..];
            if next.len() < BOM.len() && !self.eof {
                return None;
            }
            if !next.starts_with(BOM) {
                return Some((at, records, lines));
            }
        }
        (self.eof && !self.buf.is_empty()).then_some((self.buf.len(), self.records, self.lines))
    }

    /// The next chunk; `None` at the end of the input.
    ///
    /// # Errors
    ///
    /// 51N72 when the cap cannot hold a long record; I/O errors.
    fn next(&mut self) -> Result<Option<Chunk<'p>>, Error> {
        loop {
            self.scan();
            if let Some((at, records, lines)) = self.cut() {
                let rest = self.buf.split_off(at);
                let mut bytes = std::mem::replace(&mut self.buf, rest);
                if at > 2 * BATCH_BYTES {
                    // A long record's buffer has doubled as it grew.
                    bytes.shrink_to_fit();
                }
                // What the window of a parallel read does not hold: the
                // copies of a record longer than a chunk, and list items.
                let mut held =
                    std::mem::replace(&mut self.grow, RecordMemory::new(Some(self.pool)));
                held.need(
                    TEXT_COPIES * bytes.len().saturating_sub(BATCH_BYTES) as u64
                        + ITEM * self.separators.count(&bytes),
                )?;
                let chunk = Chunk {
                    bytes,
                    lines_before: self.lines_before,
                    _held: held,
                };
                self.lines_before += lines;
                self.scanned -= at;
                self.records -= records;
                self.lines -= lines;
                self.ends.retain(|e| e.0 > at);
                for e in &mut self.ends {
                    e.0 -= at;
                    e.1 -= records;
                    e.2 -= lines;
                }
                self.header = false;
                return Ok(Some(chunk));
            }
            if !self.fill()? && self.buf.is_empty() {
                return Ok(None);
            }
        }
    }
}

/// The records of `chunk` read by a fresh reader, each with its line in
/// the file, through `f`.
fn chunk_records(
    chunk: &Chunk<'_>,
    delimiter: u8,
    rec: &mut ::csv::ByteRecord,
    mut f: impl FnMut(&::csv::ByteRecord, u64),
) {
    let mut rd = csv_reader(&chunk.bytes[..], delimiter);
    // Reading a byte slice cannot fail.
    while rd.read_byte_record(rec).unwrap_or(false) {
        let line = chunk.lines_before + rec.position().map_or(0, ::csv::Position::line);
        f(rec, line);
    }
}

/// The records of `r` past its header `fields`, as [`read_file`] reads
/// them, converted by `convert` and handed to `f`; the header is checked
/// by `check` before the first record.
///
/// # Errors
///
/// I/O errors; those of `check` and `f`.
fn read_serial<T>(
    r: impl std::io::Read,
    name: &Arc<str>,
    delimiter: u8,
    check: fn(&[Field_]) -> Result<(), Error>,
    convert: &impl Fn(&[Field_], u64, Vec<String>) -> Result<T, Invalid>,
    f: &mut Sink<'_, T>,
) -> Result<(), Error> {
    let mut checked = false;
    read_file(r, name, delimiter, &mut |fields, line, item| {
        if !checked {
            check(fields)?;
            checked = true;
        }
        give(f, item.and_then(|values| convert(fields, line, values)))
    })
}

/// [`read_file`] with the records tokenized and converted by `convert` on
/// `workers` threads and handed to `f` in file order
/// ([`super::par::ordered`]). One thread cuts the input into chunks of
/// whole records ([`Chunks`]), so the thread that calls `f` neither reads
/// nor tokenizes; each chunk is read by a fresh CSV reader, whose records
/// and line numbers are those a reader of the whole file gives
/// ([`Split`]), and its records are dropped on the workers after `f` has
/// seen them. With one worker, or a cap that holds no window of chunks,
/// the calling thread does all of it, one chunk at a time. The header is
/// checked by `check` before the first record,
/// as the serial reader checks it. Each record in flight is charged twice
/// its raw bytes (the text and the strings copied from it), `per_record`
/// bytes for the names and labels its conversion copies, and the
/// overheads above; at most [`window_memory`] is held, reserved when the
/// read starts. `array` is the array delimiter.
///
/// # Errors
///
/// As [`read_file`]; 51N72 when the cap cannot hold the header or one
/// record longer than a chunk.
#[allow(clippy::too_many_arguments)]
fn read_parallel<T: Send>(
    r: impl std::io::Read + Send,
    name: &Arc<str>,
    (delimiter, array): (u8, u8),
    workers: usize,
    engine: &Engine,
    check: fn(&[Field_]) -> Result<(), Error>,
    per_record: impl Fn(&[Field_]) -> u64,
    convert: impl Fn(&[Field_], u64, Vec<String>) -> Result<T, Invalid> + Sync,
    f: &mut Sink<'_, T>,
) -> Result<(), Error> {
    if matches!(delimiter, b'"' | b'\r' | b'\n') {
        // `Split` follows the reader's states for a delimiter that is
        // none of the quote and the line breaks.
        return read_serial(r, name, delimiter, check, &convert, f);
    }
    let pool = &engine.core().pool;
    let mut chunks = Chunks::new(r, delimiter, pool);
    // The first chunk holds the header, and more records only when the
    // bytes after the header start with a byte order mark.
    let head = chunks.next()?;
    let text = head.as_ref().map_or(&[][..], |c| &c.bytes[..]);
    // The header stays while the file is read, and a record copies the
    // names in it.
    let commas = text.iter().filter(|b| **b == delimiter).count() as u64;
    let header = TEXT_COPIES * text.len() as u64 + HEADER_FIELD * commas;
    let mut kept = RecordMemory::new(Some(pool));
    kept.need(header)?;
    let (mut hd, fields) = open_csv(text, delimiter)?;
    let extra = per_record(&fields) + RECORD_OVERHEAD + FIELD_OVERHEAD * fields.len() as u64;
    kept.need(header + extra)?;
    chunks.separators = Separators::of(&fields, array);
    let width = fields.len();
    let mut checked = false;
    let mut rec = ::csv::ByteRecord::new();
    let mut serial = |rd: &mut ::csv::Reader<&[u8]>,
                      lines_before: u64,
                      checked: &mut bool,
                      f: &mut Sink<'_, T>|
     -> Result<(), Error> {
        // Reading a byte slice cannot fail.
        while rd.read_byte_record(&mut rec).unwrap_or(false) {
            if !*checked {
                check(&fields)?;
                *checked = true;
            }
            let line = lines_before + rec.position().map_or(0, ::csv::Position::line);
            let values = record_values(&rec, width, name, line);
            if rec.as_slice().len() > 2 * BATCH_BYTES {
                // A long record's fields are not held beside its values.
                rec = ::csv::ByteRecord::new();
            }
            give(f, values.and_then(|v| convert(&fields, line, v)))?;
        }
        Ok(())
    };
    serial(&mut hd, 0, &mut checked, f)?;
    let chunk_charge = 2 * BATCH_BYTES as u64 + extra * BATCH_RECORDS as u64;
    // In flight: the window of chunks, one waiting to be taken and one the
    // splitter is cutting.
    let window = (window_memory(engine) / chunk_charge)
        .saturating_sub(2)
        .min(2 * workers as u64) as usize;
    let held = if workers > 1 && window >= 2 {
        engine
            .core()
            .pool
            .reserve((window as u64 + 2) * chunk_charge)
            .ok()
    } else {
        None
    };
    let Some(_held) = held else {
        // One worker, or a cap that holds no window of chunks: the chunks
        // are read on this thread, one at a time.
        while let Some(c) = chunks.next()? {
            serial(
                &mut csv_reader(&c.bytes[..], delimiter),
                c.lines_before,
                &mut checked,
                f,
            )?;
        }
        return Ok(());
    };
    drop(serial);
    let fields = &fields;
    std::thread::scope(|s| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Chunk<'_>, Error>>(1);
        let cutter = s.spawn(move || {
            loop {
                match chunks.next() {
                    Ok(Some(c)) => {
                        if tx.send(Ok(c)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => return,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                }
            }
        });
        let r = super::par::ordered(
            workers,
            window,
            || rx.recv().ok().transpose(),
            |c: Chunk<'_>| {
                let mut rec = ::csv::ByteRecord::new();
                let mut items: Vec<Result<T, Option<Invalid>>> = Vec::new();
                chunk_records(&c, delimiter, &mut rec, |rec, line| {
                    items.push(
                        record_values(rec, width, name, line)
                            .and_then(|values| convert(fields, line, values))
                            .map_err(Some),
                    );
                });
                (items, c)
            },
            |(items, _)| {
                for item in items.iter_mut() {
                    if !checked {
                        check(fields)?;
                        checked = true;
                    }
                    match item {
                        Ok(t) => f(Ok(&*t))?,
                        Err(inv) => f(Err(inv.take().expect("each invalid record is given once")))?,
                    }
                }
                Ok(())
            },
        );
        // The cutter ends once the receiver is gone; its panic is resumed,
        // which `rx` saw as the end of the input.
        drop(rx);
        if let Err(p) = cutter.join() {
            std::panic::resume_unwind(p);
        }
        r
    })
}

/// A CSV reader of `r` with `delimiter`, every record a record (the
/// header is read as one).
fn csv_reader<R: std::io::Read>(r: R, delimiter: u8) -> ::csv::Reader<R> {
    let mut rd = ::csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .flexible(true)
        .from_reader(r);
    // With headers of its own, the reader gives the first record as any
    // other. Without them it keeps two copies of that record, each with
    // the spare capacity of its buffer, until the reader ends (csv 1.4.0
    // `Reader::read_byte_record`, `set_headers_impl`; rmp #387).
    rd.set_byte_headers(::csv::ByteRecord::new());
    rd
}

/// The callback of [`read_file`]: the header, a record's line, and its
/// fields or an invalid record.
pub(crate) type RecordFn<'a> =
    dyn FnMut(&[Field_], u64, Result<Vec<String>, Invalid>) -> Result<(), Error> + 'a;

/// A parsed header field, opaque outside this module.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Field_(Field);

impl Input<'_> {
    fn open(&self, name: &str) -> Result<std::io::BufReader<Reader>, Error> {
        Reader::open(self.storage, &self.location, name)
    }
}

/// The properties of a record's `values` under header `fields`.
fn props(
    fields: &[Field_],
    values: &[String],
    adelim: char,
) -> Result<Vec<(String, Value)>, Error> {
    let mut out: Vec<(String, Value)> = Vec::new();
    for (f, v) in fields.iter().zip(values) {
        if let Field::Property { name, ty, options } = &f.0
            && !v.is_empty()
        {
            let value = property_value(ty, v, options, adelim)?;
            // `check_header` refuses a name that appears twice.
            out.push((name.clone(), value));
        }
    }
    Ok(out)
}

/// Fails with 22N05 unless `fields` is the header of a file of the kind
/// asked: a node file has no `:START_ID`, `:END_ID` or `:TYPE`, an edge
/// file one `:START_ID` and one `:END_ID` and no `:ID` or `:LABEL`; no
/// special field or property name appears twice.
fn check_header(fields: &[Field_], edges: bool) -> Result<(), Error> {
    let count = |p: &dyn Fn(&Field) -> bool| fields.iter().filter(|f| p(&f.0)).count();
    let id = count(&|f| matches!(f, Field::Id(..)));
    let start = count(&|f| matches!(f, Field::StartId(_)));
    let end = count(&|f| matches!(f, Field::EndId(_)));
    let label = count(&|f| matches!(f, Field::Label(_)));
    let ty = count(&|f| matches!(f, Field::Type));
    let ok = if edges {
        start == 1 && end == 1 && id == 0 && label == 0 && ty <= 1
    } else {
        start == 0 && end == 0 && ty == 0 && id <= 1 && label <= 1
    };
    let mut names: Vec<&str> = fields
        .iter()
        .filter_map(|f| match &f.0 {
            Field::Property { name, .. } => Some(name.as_str()),
            Field::Id(_, name) if !name.is_empty() => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let n = names.len();
    names.sort_unstable();
    names.dedup();
    if ok && names.len() == n {
        Ok(())
    } else {
        Err(invalid_input(
            "a CSV header whose fields do not fit its file",
        ))
    }
}

/// How the identifiers of a CSV import read (TS-26 Named ID column).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Opts {
    /// The array and `:LABEL` delimiter.
    pub(crate) array: char,
    /// The type of `:ID`, `:START_ID` and `:END_ID` values.
    pub(crate) ids: super::IdType,
}

/// The identifier `v` of an `:ID`, `:START_ID` or `:END_ID` field under
/// `ids`: the text itself, or, for `integer`, the integer's decimal form,
/// so that `042` and `42` name one node, as Neo4j's `--id-type=integer`
/// compares numbers (rmp #59 DECISION 444; TS-26 Named ID column). The
/// value of a named column is returned with it.
fn id_value(v: &str, ids: super::IdType) -> Result<(String, Value), Error> {
    match ids {
        super::IdType::String => Ok((v.to_owned(), Value::string(v))),
        super::IdType::Integer => match v.parse::<i64>() {
            Ok(i) => Ok((i.to_string(), Value::Int(i))),
            Err(_) => Err(lexical_error(&TypeName::Integer)),
        },
    }
}

/// The node record of `values` on `line` of file `file`. A named `:ID`
/// column is also stored as a property of its name, typed by `id_type`
/// (FR-IMP-005, TS-26 Named ID column; Neo4j's import tool stores named
/// ID parts as properties, `CsvInputParser.java:202-210`, studied only).
pub(crate) fn node_record(
    file: &InputFile,
    name: &Arc<str>,
    fields: &[Field_],
    line: u64,
    values: &[String],
    o: Opts,
) -> Result<NodeIn, Invalid> {
    let mut id = None;
    let mut space = String::new();
    let mut labels = file.labels.clone();
    let mut named = None;
    let invalid = |id: Option<String>, e: Error| Invalid {
        file: name.clone(),
        pos: Pos::Line(line),
        id,
        error: Box::new(e),
    };
    for (f, v) in fields.iter().zip(values) {
        match &f.0 {
            Field::Id(s, prop) => {
                space.clone_from(s);
                if !v.is_empty() {
                    let (key, value) =
                        id_value(v, o.ids).map_err(|e| invalid(Some(v.clone()), e))?;
                    id = Some(key);
                    if !prop.is_empty() {
                        named = Some((prop.clone(), value));
                    }
                }
            }
            Field::Label(false) if !v.is_empty() => {
                labels.extend(v.split(o.array).map(str::to_owned));
            }
            Field::Label(true) if !v.is_empty() => {
                labels.extend(super::export::parse_labels(v).map_err(|e| invalid(None, e))?);
            }
            _ => {}
        }
    }
    let mut props = props(fields, values, o.array).map_err(|e| invalid(id.clone(), e))?;
    if let Some(p) = named {
        props.push(p);
    }
    Ok(NodeIn {
        file: name.clone(),
        pos: Pos::Line(line),
        id,
        space,
        labels,
        props,
    })
}

/// The edge record of `values` on `line` of file `file`.
pub(crate) fn edge_record(
    file: &InputFile,
    name: &Arc<str>,
    fields: &[Field_],
    line: u64,
    values: &[String],
    o: Opts,
) -> Result<EdgeIn, Invalid> {
    let invalid = |e: Error| Invalid {
        file: name.clone(),
        pos: Pos::Line(line),
        id: None,
        error: Box::new(e),
    };
    let mut start = (String::new(), String::new());
    let mut end = (String::new(), String::new());
    let mut ty = file.edge_type.clone();
    for (f, v) in fields.iter().zip(values) {
        match &f.0 {
            Field::StartId(s) => start = (s.clone(), id_value(v, o.ids).map_err(invalid)?.0),
            Field::EndId(s) => end = (s.clone(), id_value(v, o.ids).map_err(invalid)?.0),
            Field::Type if !v.is_empty() => ty = Some(v.clone()),
            _ => {}
        }
    }
    let Some(ty) = ty else {
        return Err(invalid(invalid_input("an edge without a type")));
    };
    let props = props(fields, values, o.array).map_err(invalid)?;
    Ok(EdgeIn {
        file: name.clone(),
        pos: Pos::Line(line),
        id: None,
        start,
        end,
        ty,
        props,
    })
}

/// The bytes a record's conversion copies from header `fields` and file
/// `file` besides its own text: property and named `:ID` names, and the
/// file's labels ([`read_parallel`]).
fn copied_names(fields: &[Field_], file: &InputFile) -> u64 {
    let names: usize = fields
        .iter()
        .map(|f| match &f.0 {
            Field::Property { name, .. } => name.len(),
            Field::Id(space, name) => space.len() + name.len(),
            Field::StartId(s) | Field::EndId(s) => s.len(),
            _ => 0,
        })
        .sum();
    let labels: usize = file.labels.iter().map(|l| l.len() + 24).sum();
    (names + labels + file.edge_type.as_ref().map_or(0, String::len)) as u64
}

impl Source for Input<'_> {
    fn nodes(&mut self, f: &mut Sink<'_, NodeIn>) -> Result<(), Error> {
        let files = self.nodes.clone();
        for file in &files {
            let name: Arc<str> = Arc::from(file.name.as_str());
            let r = self.open(&file.name)?;
            let adelim = Opts {
                array: char::from(self.array),
                ids: self.ids,
            };
            read_parallel(
                r,
                &name,
                (self.delimiter, self.array),
                self.workers,
                &self.engine,
                |fields| check_header(fields, false),
                |fields| copied_names(fields, file),
                |fields, line, values| node_record(file, &name, fields, line, &values, adelim),
                f,
            )?;
        }
        Ok(())
    }

    fn edges(&mut self, f: &mut Sink<'_, EdgeIn>) -> Result<(), Error> {
        let files = self.edges.clone();
        for file in &files {
            let name: Arc<str> = Arc::from(file.name.as_str());
            let r = self.open(&file.name)?;
            let adelim = Opts {
                array: char::from(self.array),
                ids: self.ids,
            };
            read_parallel(
                r,
                &name,
                (self.delimiter, self.array),
                self.workers,
                &self.engine,
                |fields| check_header(fields, true),
                |fields| copied_names(fields, file),
                |fields, line, values| edge_record(file, &name, fields, line, &values, adelim),
                f,
            )?;
        }
        Ok(())
    }
}

/// The options of the `csv_read` fuzz target.
#[cfg(any(test, fuzzing))]
const FUZZ_OPTS: Opts = Opts {
    array: ';',
    ids: super::IdType::String,
};

/// Reads `data` as a CSV node file, then as an edge file, as an import
/// does (the `csv_read` fuzz target): never panics.
#[cfg(any(test, fuzzing))]
pub(crate) fn read_all(data: &[u8]) -> u64 {
    let name: Arc<str> = Arc::from("fuzz");
    let file = InputFile::new("fuzz");
    let mut n = 0u64;
    for edges in [false, true] {
        let _ = read_file(data, &name, b',', &mut |fields, line, item| {
            check_header(fields, edges)?;
            let ok = match item {
                Ok(values) if edges => {
                    edge_record(&file, &name, fields, line, &values, FUZZ_OPTS).is_ok()
                }
                Ok(values) => node_record(&file, &name, fields, line, &values, FUZZ_OPTS).is_ok(),
                Err(_) => false,
            };
            n += u64::from(ok);
            Ok(())
        });
    }
    n
}

/// A record read in a test: its line and fields, or its invalid record.
#[cfg(test)]
type TestItem = (u64, Result<Vec<String>, String>);

#[cfg(test)]
fn test_item(item: Result<&(u64, Vec<String>), Invalid>) -> TestItem {
    match item {
        Ok((line, values)) => (*line, Ok(values.clone())),
        Err(inv) => {
            let line = match inv.pos {
                Pos::Line(n) => n,
                _ => u64::MAX,
            };
            (line, Err(format!("{inv:?}")))
        }
    }
}

/// Reads `data` with the serial reader, every record to `out`.
#[cfg(test)]
pub(crate) fn read_file_for_tests(
    data: &[u8],
    out: &mut dyn FnMut(u64, Result<Vec<String>, String>),
) -> Result<(), Error> {
    let name: Arc<str> = Arc::from("t");
    read_serial(
        data,
        &name,
        b',',
        |_| Ok(()),
        &|_, line, values| Ok((line, values)),
        &mut |item| {
            let (l, v) = test_item(item);
            out(l, v);
            Ok(())
        },
    )
}

/// Reads `data` with the parallel reader on `workers` workers, every
/// record to `out`.
#[cfg(test)]
pub(crate) fn read_parallel_for_tests(
    engine: &Engine,
    data: &[u8],
    workers: usize,
    out: &mut dyn FnMut(u64, Result<Vec<String>, String>),
) -> Result<(), Error> {
    let name: Arc<str> = Arc::from("t");
    read_parallel(
        data,
        &name,
        (b',', b';'),
        workers,
        engine,
        |_| Ok(()),
        |_| 0,
        |_, line, values| Ok((line, values)),
        &mut |item| {
            let (l, v) = test_item(item);
            out(l, v);
            Ok(())
        },
    )
}
