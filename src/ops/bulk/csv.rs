//! CSV (TS-26 Export layouts; FR-IMP-001, FR-IMP-006; rmp #59).
//!
//! **Files.** A graph export writes one node file (`:ID`, `:LABEL`, then
//! one column per property name) and one edge file (`:START_ID`,
//! `:END_ID`, `:TYPE`, then the property columns); the property columns
//! are the union of the property names, and an absent property is an
//! empty field. An edge file with an undirected edge has the column
//! [`DIRECTED_HEADER`] after `:TYPE`, which Neo4j's files have not:
//! `FALSE` marks an undirected edge, and an edge with an empty field, or in
//! a file without the column, is directed. Fields are quoted as RFC 4180 requires (`csv` 1.4.0).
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
//! `lpg:annotated`, each value written `<type name>:<lexical form>`: the
//! `csv` crate writes an empty string without quotes, as it does an absent
//! property. A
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
//! delimiter, and labels or an edge type per file. The only options are
//! those of a point column ([`options`]). A named `:ID` column
//! connects edges only: input identifiers are not stored (FR-IMP-005).
//!
//! **Quotes** on import ([`Records`], [`Values`]; rmp #459): `""` is an
//! empty string and an empty field without quotes an absent value; a quote
//! that is not closed, or text after a closing quote, is no field.

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::export::{Analysis, ContentsMap, Rows, Seen, each_edge, each_node};
use super::files::{ITEM, Outputs, Reader, RecordMemory, TEXT_COPIES, Writer, io_error};
use super::model::{
    EdgeIn, Invalid, NodeIn, Pos, Sink, Source, annotated_value, give, lexical_error, typed_value,
};
use super::{ExportSummary, ImportRequest, InputFile, invalid_argument, invalid_input};
use crate::error::Error;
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
    // A `long` holds 64 bits.
    if seen.non_finite_point || seen.wide_integer {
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

/// The header field of the column that marks undirected edges.
const DIRECTED_HEADER: &str = ":DIRECTED:lpg:BOOLEAN";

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
    if a.undirected {
        head.push(DIRECTED_HEADER.to_owned());
    }
    head.extend(edge_cols.iter().map(|(_, _, h)| h.clone()));
    w.write_record(&head).map_err(csv_error)?;
    each_edge(engine, tx, g, &mut |e| {
        let mut rec = vec![e.src.to_string(), e.dst.to_string(), e.ty.clone()];
        if a.undirected {
            rec.push(if e.directed { "" } else { "FALSE" }.to_owned());
        }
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
    let mut null = false;
    let mut n = 0u64;
    while let Some(row) = rows.next_row(&mut contents)? {
        // Each cell: its value, and its lexical form when it holds nodes
        // or edges, rendered now with their contents.
        let mut cells = Vec::with_capacity(row.len() * 2);
        for (i, v) in row.iter().enumerate() {
            if *v == Value::Null {
                null = true;
            } else {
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
    let mut kinds: Vec<Kind> = seen.iter().map(kind_of).collect();
    // An empty field that is a whole record is written `""`, since an empty
    // line is no record: a null must not read as an empty string (rmp #459).
    if null && let [kind @ Kind::Neo4j(TypeName::String, false)] = &mut kinds[..] {
        *kind = Kind::Annotated;
    }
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
    /// The column [`DIRECTED_HEADER`].
    Directed,
    Ignore,
    Property {
        name: String,
        ty: ColType,
        /// The header's `{options}`, of a point ([`options`]).
        options: Vec<(String, String)>,
    },
}

/// The keys of a point map, in a value and in a header's options.
const POINT_KEYS: [&str; 8] = [
    "x",
    "y",
    "z",
    "longitude",
    "latitude",
    "height",
    "srid",
    "crs",
];

/// The options of `{k: v, …}` of a point column, whose keys are
/// [`POINT_KEYS`] in any case: the values without their quotes.
///
/// # Errors
///
/// What is wrong with them: an option that lpg does not read would change
/// what the column means without notice (rmp #459).
fn options(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut out: Vec<(String, String)> = Vec::new();
    for option in text.split(',') {
        let (k, v) = option
            .split_once(':')
            .map(|(k, v)| (k.trim(), v.trim().trim_matches(['\'', '"'])))
            .filter(|(k, v)| !k.is_empty() && !v.is_empty())
            .ok_or("a column option that is not `name: value`")?;
        let key = k.to_ascii_lowercase();
        if !POINT_KEYS.contains(&&*key) {
            // A key may be as long as the header.
            let k: String = k.chars().take(64).collect();
            return Err(format!("the unknown column option {k:?}"));
        }
        if out.iter().any(|(o, _)| *o == key) {
            return Err(format!("the column option {key:?} twice"));
        }
        out.push((key, v.to_owned()));
    }
    Ok(out)
}

/// Parses header field `raw` (module documentation).
///
/// # Errors
///
/// Why the field is malformed.
fn parse_field(raw: &str) -> Result<Field, String> {
    let bad = || "a malformed field".to_owned();
    if let Some(i) = raw.find(":lpg:") {
        let name = &raw[..i];
        let t = &raw[i + 5..];
        if raw.eq_ignore_ascii_case(LABELS_HEADER) {
            return Ok(Field::Label(true));
        }
        if raw.eq_ignore_ascii_case(DIRECTED_HEADER) {
            return Ok(Field::Directed);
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
        opts = options(&rest[1..close])?;
        rest = &rest[close + 1..];
        // Neo4j's `id-type` and `timezone` belong to other columns.
        if !ty.is_some_and(|t| t.eq_ignore_ascii_case("point")) {
            return Err("an option of a column that is not a point".to_owned());
        }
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
    let neo4j = |t: TypeName| -> Result<Field, String> {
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
    let mut m: BTreeMap<String, String> = header.iter().cloned().collect();
    let mut given: Vec<String> = Vec::new();
    for part in body.split(',') {
        let (k, v) = part.split_once(':')?;
        let (k, v) = (
            k.trim().to_ascii_lowercase(),
            v.trim().trim_matches(['\'', '"']),
        );
        if !POINT_KEYS.contains(&&*k) || v.is_empty() || given.contains(&k) {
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

/// The value of field `text` of a property column.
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

/// The fields of a record: the text of each, or `None` for an empty field
/// without quotes, which is an absent value. `""` is an empty text, as in
/// Neo4j (rmp #459).
pub(crate) type Values = Vec<Option<String>>;

/// Reads the CSV text of `r`, named `name`, with `delimiter`: its header,
/// then calls `f` with each record's line and fields, or an invalid record
/// ([`Records`]).
///
/// # Errors
///
/// 22N05 for a malformed or missing header, and for a quote that is not
/// closed; I/O errors; those of `f`.
#[cfg(any(test, fuzzing))]
pub(crate) fn read_file(
    r: impl std::io::Read,
    name: &Arc<str>,
    delimiter: u8,
    f: &mut RecordFn<'_>,
) -> Result<(), Error> {
    let mut chunks = Chunks::new(r, delimiter, None);
    let head = chunks.next()?;
    let fields = header(head.as_ref().map_or(&[], |c| &c.bytes), name, delimiter)?;
    while let Some(c) = chunks.next()? {
        c.each(name, delimiter, &fields, |line, item| {
            f(&fields, line, item)
        })?;
    }
    Ok(())
}

/// The error of file `name`, whose text cannot be read past `line`.
fn file_error(name: &str, line: u64, why: &str) -> Error {
    invalid_input(&format!("line {line} of the CSV file {name:?}: {why}"))
}

/// The header in `text`, the first chunk of file `name`.
///
/// # Errors
///
/// 22N05 for a malformed or missing header.
fn header(text: &[u8], name: &str, delimiter: u8) -> Result<Vec<Field_>, Error> {
    let text = text.strip_prefix(BOM).unwrap_or(text);
    let mut records = Records::new(text, 0, delimiter);
    let (line, item) = records
        .next(usize::MAX)
        .ok_or_else(|| file_error(name, 1, "a file without a header"))?;
    let bad = |why: &str| file_error(name, line, &format!("in the header, {why}"));
    item.map_err(|(_, why)| bad(why))?
        .into_iter()
        .map(|raw| parse_field(&raw.unwrap_or_default()).map(Field_))
        .collect::<Result<_, _>>()
        .map_err(|why| bad(&why))
}

/// Why a record with an opening quote and no closing one is invalid.
const UNCLOSED: &str = "a quote that is not closed";

/// The fields of a record; for an invalid one, those that could be read, and
/// why it is invalid.
type RecordResult = Result<Values, (Values, &'static str)>;

/// The records of CSV text that starts between two records: fields
/// separated by the delimiter, records by `\n`, `\r` or `\r\n`, and quotes
/// as in RFC 4180. The `csv` crate reads the same records and fields, but
/// does not tell `""` from an empty field, and takes a quote that is not
/// closed and text after a closing one as they come (csv 1.4.0; rmp #459).
/// Neo4j's import refuses both (measured on 2026.09.0).
struct Records<'b> {
    text: &'b [u8],
    delimiter: u8,
    at: usize,
    /// Line breaks of the file before `at`.
    lines: u64,
    /// The last record ended with the text, inside quotes.
    unclosed: bool,
}

impl<'b> Records<'b> {
    /// The records of `text`, which has `lines` line breaks before it.
    fn new(text: &'b [u8], lines: u64, delimiter: u8) -> Records<'b> {
        Records {
            text,
            delimiter,
            at: 0,
            lines,
            unclosed: false,
        }
    }

    /// The next record: its line and its fields, each at its place.
    /// `width` is the number of fields it must have, `usize::MAX` for any.
    fn next(&mut self, width: usize) -> Option<(u64, RecordResult)> {
        // An empty line is no record.
        while let Some(b @ (b'\n' | b'\r')) = self.text.get(self.at) {
            self.lines += u64::from(*b == b'\n');
            self.at += 1;
        }
        if self.at == self.text.len() {
            return None;
        }
        let (start, line) = (self.at, self.lines + 1);
        let mut values = Values::with_capacity(width.min(64));
        let (mut count, mut utf8, mut fault) = (0, true, None);
        loop {
            let (text, quoted, why) = self.field();
            fault = fault.or(why);
            count += 1;
            // More fields than the header has take no memory.
            if count <= width {
                let text = String::from_utf8(text);
                utf8 &= text.is_ok();
                values.push(
                    text.ok()
                        .filter(|t| why.is_none() && (quoted || !t.is_empty())),
                );
            }
            let end = self.text.get(self.at).copied();
            self.at += usize::from(end.is_some());
            if end != Some(self.delimiter) {
                break;
            }
        }
        self.lines += breaks(&self.text[start..self.at]);
        let fault = match fault {
            Some(why) => Some(why),
            None if width != usize::MAX && count != width => {
                Some("a CSV record whose field count differs from its header")
            }
            None if !utf8 => Some("a CSV record that is not UTF-8"),
            None => None,
        };
        Some((
            line,
            match fault {
                None => Ok(values),
                Some(why) => Err((values, why)),
            },
        ))
    }

    /// The text of the field at `at`, whether it is quoted, and what is
    /// wrong with it; `at` is then at the delimiter or line break after it,
    /// or at the end.
    fn field(&mut self) -> (Vec<u8>, bool, Option<&'static str>) {
        let mut out = Vec::new();
        let quoted = self.text.get(self.at) == Some(&b'"');
        if quoted {
            loop {
                self.at += 1;
                let rest = &self.text[self.at..];
                let Some(n) = rest.iter().position(|b| *b == b'"') else {
                    out.extend_from_slice(rest);
                    self.at = self.text.len();
                    self.unclosed = true;
                    return (out, true, Some(UNCLOSED));
                };
                out.extend_from_slice(&rest[..n]);
                self.at += n + 1;
                // Two quotes are one of the text.
                if self.text.get(self.at) != Some(&b'"') {
                    break;
                }
                out.push(b'"');
            }
        }
        let rest = &self.text[self.at..];
        let n = rest
            .iter()
            .position(|b| matches!(b, b'\n' | b'\r') || *b == self.delimiter)
            .unwrap_or(rest.len());
        out.extend_from_slice(&rest[..n]);
        self.at += n;
        let fault = (quoted && n > 0).then_some("text after a closing quote");
        (out, quoted, fault)
    }
}

/// The line breaks in `b`.
fn breaks(b: &[u8]) -> u64 {
    b.iter().filter(|b| **b == b'\n').count() as u64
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

/// The UTF-8 byte order mark, which is no part of the header.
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

/// Finds where records end in CSV bytes read in order, as [`Records`]
/// reads them (rmp #216): a record ends at a line break outside quotes,
/// and only a quote that starts a field opens quotes. After the end of a
/// record, [`Records`] reads from the following bytes exactly the records
/// it reads there from the whole input, so the bytes between two ends can
/// be read on any thread.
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

impl Chunk<'_> {
    /// Hands each record of the chunk, of file `name`, to `f`: its line, and
    /// its fields or an invalid record. A record has the fields `fields`.
    ///
    /// # Errors
    ///
    /// Those of `f`; 22N05 after a record whose quote is not closed, whatever
    /// `f` returned for it: it holds the rest of the file, whose records are
    /// not known.
    fn each(
        &self,
        name: &Arc<str>,
        delimiter: u8,
        fields: &[Field_],
        mut f: impl FnMut(u64, Result<Values, Invalid>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut records = Records::new(&self.bytes, self.lines_before, delimiter);
        while let Some((line, item)) = records.next(fields.len()) {
            let item = item.map_err(|(values, why)| {
                let (space, id) = id_field(fields, &values);
                Invalid {
                    file: name.clone(),
                    pos: Pos::Line(line),
                    id: id.cloned(),
                    space: space.to_owned(),
                    error: Box::new(invalid_input(why)),
                }
            });
            f(line, item)?;
            if records.unclosed {
                return Err(file_error(name, line, UNCLOSED));
            }
        }
        Ok(())
    }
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
/// A record longer than a chunk makes a chunk of its own.
/// The memory of a long record is charged as its text grows, then when its
/// chunk is cut, before it is parsed ([`RecordMemory`]; rmp #387).
struct Chunks<'p, R> {
    r: R,
    /// `None` for a reader without a database.
    pool: Option<&'p Pool>,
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
    fn new(r: R, delimiter: u8, pool: Option<&'p Pool>) -> Chunks<'p, R> {
        Chunks {
            r,
            pool,
            grow: RecordMemory::new(pool),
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
        // A byte order mark at the start of the file is no text.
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
    /// [`BATCH_RECORDS`] records; at the end of the input, all of it.
    fn cut(&self) -> Option<(usize, usize, u64)> {
        let all = (self.buf.len(), self.records, self.lines);
        self.ends
            .iter()
            .find(|(at, records, _)| self.header || *at >= BATCH_BYTES || *records >= BATCH_RECORDS)
            .copied()
            .or_else(|| (self.eof && !self.buf.is_empty()).then_some(all))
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
                let mut held = std::mem::replace(&mut self.grow, RecordMemory::new(self.pool));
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

/// [`read_file`] with the records tokenized and converted by `convert` on
/// `workers` threads and handed to `f` in file order
/// ([`super::par::ordered`]). One thread cuts the input into chunks of
/// whole records ([`Chunks`]), so the thread that calls `f` neither reads
/// nor tokenizes; the records and line numbers of a chunk are those of the
/// whole file ([`Split`]), and its records are dropped on the workers after
/// `f` has seen them. With one worker, or a cap that holds no window of
/// chunks, the calling thread does all of it, one chunk at a time. The
/// header is checked by `check` before the first record. Each record in flight is charged twice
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
    convert: impl Fn(&[Field_], u64, Values) -> Result<T, Invalid> + Sync,
    f: &mut Sink<'_, T>,
) -> Result<(), Error> {
    let pool = &engine.core().pool;
    let mut chunks = Chunks::new(r, delimiter, Some(pool));
    let head = chunks.next()?;
    let text = head.as_ref().map_or(&[][..], |c| &c.bytes[..]);
    // The header stays while the file is read, and a record copies the
    // names in it.
    let commas = text.iter().filter(|b| **b == delimiter).count() as u64;
    let held = TEXT_COPIES * text.len() as u64 + HEADER_FIELD * commas;
    let mut kept = RecordMemory::new(Some(pool));
    kept.need(held)?;
    let fields = header(text, name, delimiter)?;
    let extra = per_record(&fields) + RECORD_OVERHEAD + FIELD_OVERHEAD * fields.len() as u64;
    kept.need(held + extra)?;
    chunks.separators = Separators::of(&fields, array);
    let fields = &fields;
    let mut checked = false;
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
            c.each(name, delimiter, fields, |line, item| {
                if !checked {
                    check(fields)?;
                    checked = true;
                }
                give(f, item.and_then(|values| convert(fields, line, values)))
            })?;
        }
        return Ok(());
    };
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
                let mut items: Vec<Result<T, Option<Invalid>>> = Vec::new();
                let end = c.each(name, delimiter, fields, |line, item| {
                    let item = item.and_then(|values| convert(fields, line, values));
                    items.push(item.map_err(Some));
                    Ok(())
                });
                (items, end, c)
            },
            |(items, end, _)| {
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
                std::mem::replace(end, Ok(()))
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

/// The callback of [`read_file`]: the header, a record's line, and its
/// fields or an invalid record.
#[cfg(any(test, fuzzing))]
pub(crate) type RecordFn<'a> =
    dyn FnMut(&[Field_], u64, Result<Values, Invalid>) -> Result<(), Error> + 'a;

/// A parsed header field, opaque outside this module.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Field_(Field);

impl Input<'_> {
    fn open(&self, name: &str) -> Result<std::io::BufReader<Reader>, Error> {
        Reader::open(self.storage, &self.location, name)
    }
}

/// The properties of a record's `values` under header `fields`. An empty
/// text is a string in a `string` column, and absent in any other, as in
/// Neo4j (rmp #459); no lexical form of an `lpg:` column is empty.
fn props(
    fields: &[Field_],
    values: &[Option<String>],
    adelim: char,
) -> Result<Vec<(String, Value)>, Error> {
    let mut out: Vec<(String, Value)> = Vec::new();
    for (f, v) in fields.iter().zip(values) {
        if let (Field::Property { name, ty, options }, Some(v)) = (&f.0, v) {
            let strings = matches!(ty, ColType::Neo4j(TypeName::String, false));
            if v.is_empty() && !strings {
                continue;
            }
            let value = property_value(ty, v, options, adelim)?;
            // `check_header` refuses a name that appears twice.
            out.push((name.clone(), value));
        }
    }
    Ok(out)
}

/// Fails with 22N05 unless `fields` is the header of a file of the kind
/// asked: a node file has no `:START_ID`, `:END_ID`, `:TYPE` or
/// [`DIRECTED_HEADER`], an edge
/// file one `:START_ID` and one `:END_ID` and no `:ID` or `:LABEL`; no
/// special field or property name appears twice.
fn check_header(fields: &[Field_], edges: bool) -> Result<(), Error> {
    let count = |p: &dyn Fn(&Field) -> bool| fields.iter().filter(|f| p(&f.0)).count();
    let id = count(&|f| matches!(f, Field::Id(..)));
    let start = count(&|f| matches!(f, Field::StartId(_)));
    let end = count(&|f| matches!(f, Field::EndId(_)));
    let label = count(&|f| matches!(f, Field::Label(_)));
    let ty = count(&|f| matches!(f, Field::Type));
    let directed = count(&|f| matches!(f, Field::Directed));
    let ok = if edges {
        start == 1 && end == 1 && id == 0 && label == 0 && ty <= 1 && directed <= 1
    } else {
        start == 0 && end == 0 && ty == 0 && directed == 0 && id <= 1 && label <= 1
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

/// The id space and the text of the `:ID` field of a record with `values`
/// under header `fields`; no text for a file without the field, or for a
/// record whose field is absent or could not be read.
fn id_field<'f, 'v>(
    fields: &'f [Field_],
    values: &'v [Option<String>],
) -> (&'f str, Option<&'v String>) {
    let at = fields.iter().zip(0..).find_map(|(f, i)| match &f.0 {
        Field::Id(space, _) => Some((space, i)),
        _ => None,
    });
    at.map_or(("", None), |(space, i): (_, usize)| {
        (space, values.get(i).and_then(Option::as_ref))
    })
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
    values: &[Option<String>],
    o: Opts,
) -> Result<NodeIn, Invalid> {
    let mut labels = file.labels.clone();
    let mut named = None;
    let (space, written) = id_field(fields, values);
    // No integer is written as an empty text.
    let strings = o.ids == super::IdType::String;
    let written = written.filter(|v| strings || !v.is_empty());
    let invalid = |e: Error| Invalid {
        file: name.clone(),
        pos: Pos::Line(line),
        id: written.cloned(),
        space: space.to_owned(),
        error: Box::new(e),
    };
    let read = written.map(|v| id_value(v, o.ids)).transpose();
    let (id, mut value) = read.map_err(invalid)?.unzip();
    for (f, v) in fields.iter().zip(values) {
        let text = v.as_deref().unwrap_or_default();
        match &f.0 {
            Field::Id(_, prop) if !prop.is_empty() => {
                named = value.take().map(|v| (prop.clone(), v));
            }
            Field::Label(false) if !text.is_empty() => {
                labels.extend(text.split(o.array).map(str::to_owned));
            }
            Field::Label(true) if !text.is_empty() => {
                labels.extend(super::export::parse_labels(text).map_err(invalid)?);
            }
            _ => {}
        }
    }
    let mut props = props(fields, values, o.array).map_err(invalid)?;
    if let Some(p) = named {
        props.push(p);
    }
    Ok(NodeIn {
        file: name.clone(),
        pos: Pos::Line(line),
        id,
        space: space.to_owned(),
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
    values: &[Option<String>],
    o: Opts,
) -> Result<EdgeIn, Invalid> {
    let invalid = |e: Error| Invalid {
        file: name.clone(),
        pos: Pos::Line(line),
        id: None,
        space: String::new(),
        error: Box::new(e),
    };
    // An absent identifier is not that of the node whose identifier is "".
    let id = |space: &String, v: &Option<String>| match v {
        Some(v) => Ok((space.clone(), id_value(v, o.ids).map_err(invalid)?.0)),
        None => Err(invalid(invalid_input(
            "an edge without start or end identifier",
        ))),
    };
    let mut start = (String::new(), String::new());
    let mut end = (String::new(), String::new());
    let mut ty = file.edge_type.clone();
    let mut directed = true;
    for (f, v) in fields.iter().zip(values) {
        match &f.0 {
            Field::StartId(s) => start = id(s, v)?,
            Field::EndId(s) => end = id(s, v)?,
            Field::Type if v.is_some() => ty.clone_from(v),
            Field::Directed => {
                directed = match v.as_deref() {
                    None | Some("") => true,
                    Some(v) if v.eq_ignore_ascii_case("TRUE") => true,
                    Some(v) if v.eq_ignore_ascii_case("FALSE") => false,
                    Some(_) => {
                        return Err(invalid(invalid_input(
                            "an edge whose direction mark is no boolean",
                        )));
                    }
                }
            }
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
        directed,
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
                &mut |item| {
                    f(item.map_err(|mut inv| {
                        // As the identifiers of the valid records are.
                        let read = inv.id.as_deref().map(|v| id_value(v, self.ids));
                        if let Some(Ok((id, _))) = read {
                            inv.id = Some(id);
                        }
                        inv
                    }))
                },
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
type TestItem = (u64, Result<Values, String>);

#[cfg(test)]
fn test_item(item: Result<&(u64, Values), Invalid>) -> TestItem {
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

/// Reads the whole of `data` as one chunk, every record to `out`.
#[cfg(test)]
pub(crate) fn read_whole_for_tests(
    data: &[u8],
    out: &mut dyn FnMut(u64, Result<Values, String>),
) -> Result<(), Error> {
    let name: Arc<str> = Arc::from("t");
    let start = if data.starts_with(BOM) { BOM.len() } else { 0 };
    let mut records = Records::new(&data[start..], 0, b',');
    records.next(usize::MAX);
    let at = start + records.at;
    let fields = header(&data[..at], &name, b',')?;
    let rest = Chunk {
        bytes: data[at..].to_vec(),
        lines_before: records.lines,
        _held: RecordMemory::new(None),
    };
    rest.each(&name, b',', &fields, |line, item| {
        let (l, v) = test_item(item.map(|v| (line, v)).as_ref().map_err(Clone::clone));
        out(l, v);
        Ok(())
    })
}

/// Reads `data` with the parallel reader on `workers` workers, every
/// record to `out`.
#[cfg(test)]
pub(crate) fn read_parallel_for_tests(
    engine: &Engine,
    data: &[u8],
    workers: usize,
    out: &mut dyn FnMut(u64, Result<Values, String>),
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
