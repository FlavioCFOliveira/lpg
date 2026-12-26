//! A client of Neo4j's Query API for the differential runner (rmp #468):
//! HTTP over a socket of the standard library, and the typed JSON format
//! `application/vnd.neo4j.query`, which keeps the type of every value and
//! every bit of a float.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value as Json, json};

use super::ast::{Dialect, Query, print};
use super::eval::{Edge, Graph, Node};
use super::run::{Failure, Outcome, insert};
use crate::api::Parameters;
use crate::types::{IsoDuration, Srid, Value, temporal};

/// A server, and the elements of the loaded graph by Neo4j's identifiers.
pub(crate) struct Neo4j {
    address: String,
    ids: HashMap<String, u64>,
}

fn typed(kind: &str, value: Json) -> Json {
    json!({"$type": kind, "_value": value})
}

/// `v` in the typed format; `None` for a value Neo4j does not have.
fn encode(v: &Value) -> Option<Json> {
    let text = || temporal::format(v).unwrap();
    Some(match v {
        Value::Null => typed("Null", Json::Null),
        Value::Bool(b) => typed("Boolean", json!(b)),
        Value::Int(i) => typed("Integer", json!(i.to_string())),
        Value::Float(f) => typed(
            "Float",
            json!(if f.is_nan() {
                "NaN".to_owned()
            } else if f.is_infinite() {
                if *f > 0.0 { "Infinity" } else { "-Infinity" }.to_owned()
            } else {
                format!("{f:e}")
            }),
        ),
        Value::String(s) => typed("String", json!(&**s)),
        Value::Date(_) => typed("Date", json!(text())),
        Value::LocalTime(_) => typed("LocalTime", json!(text())),
        Value::ZonedTime(_) => typed("Time", json!(text())),
        Value::LocalDateTime(_) => typed("LocalDateTime", json!(text())),
        Value::ZonedDateTime(z) if z.zone_name().is_some() => typed("ZonedDateTime", json!(text())),
        Value::ZonedDateTime(_) => typed("OffsetDateTime", json!(text())),
        Value::Duration(d) => typed("Duration", json!(d.text())),
        Value::Point(p) => {
            let c: Vec<String> = p.coords().iter().map(|c| format!("{c:?}")).collect();
            let z = if c.len() == 3 { " Z" } else { "" };
            typed(
                "Point",
                json!(format!(
                    "SRID={};POINT{z} ({})",
                    p.srid().code(),
                    c.join(" ")
                )),
            )
        }
        Value::List(l) => {
            let l: Option<Vec<Json>> = l.iter().map(encode).collect();
            typed("List", Json::Array(l?))
        }
        Value::Bytes(b) => typed("Base64", json!(base64(b))),
        Value::Record(fields) => {
            let mut map = serde_json::Map::new();
            for (k, v) in fields.iter() {
                map.insert(k.to_string(), encode(v)?);
            }
            typed("Map", Json::Object(map))
        }
        _ => return None,
    })
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// RFC 4648, section 4.
fn base64(b: &[u8]) -> String {
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = c.iter().fold(0, |n, x| n << 8 | u32::from(*x)) << (8 * (3 - c.len()));
        for i in 0..4 {
            out.push(if i <= c.len() {
                BASE64[(n >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    out
}

fn from_base64(s: &str) -> Vec<u8> {
    let (mut out, mut n, mut bits) = (Vec::new(), 0u32, 0);
    for c in s.bytes().take_while(|c| *c != b'=') {
        let digit = BASE64.iter().position(|x| *x == c).unwrap();
        n = n << 6 | digit as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
            n &= (1 << bits) - 1;
        }
    }
    out
}

/// The most bytes of an answer that the client reads.
const MAX_ANSWER: u64 = 64 << 20;

impl Neo4j {
    /// The server of `LPG_ORACLE_NEO4J` (`host:port` of its HTTP
    /// connector), when it is set.
    pub(crate) fn from_env() -> Option<Neo4j> {
        let address = std::env::var("LPG_ORACLE_NEO4J").ok()?;
        Some(Neo4j {
            address,
            ids: HashMap::new(),
        })
    }

    /// The body of the answer to `text`.
    fn post(&self, text: &str, params: &Parameters) -> Result<Json, String> {
        let mut values = serde_json::Map::new();
        for (k, v) in params {
            let v = encode(v).ok_or_else(|| format!("no value {v:?}"))?;
            values.insert(k.clone(), v);
        }
        let body = json!({"statement": format!("CYPHER 25 {text}"), "parameters": values});
        let body = body.to_string();
        let mut stream = TcpStream::connect(&self.address).map_err(|e| e.to_string())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        // HTTP/1.0: the answer ends with the connection, never in chunks.
        write!(
            stream,
            "POST /db/neo4j/query/v2 HTTP/1.0\r\nHost: {}\r\n\
             User-Agent: lpg (https://github.com/FlavioCFOliveira/lpg)\r\n\
             Content-Type: application/vnd.neo4j.query\r\nAccept: application/vnd.neo4j.query\r\n\
             Content-Length: {}\r\n\r\n{body}",
            self.address,
            body.len()
        )
        .map_err(|e| e.to_string())?;
        // Neo4j gives a result of any size: 8 GB of one were read once.
        let mut answer = Vec::new();
        let read = stream.take(MAX_ANSWER).read_to_end(&mut answer);
        if read.map_err(|e| e.to_string())? as u64 == MAX_ANSWER {
            return Err("an answer that is too large".to_owned());
        }
        let at = answer
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or("no HTTP body")?;
        serde_json::from_slice(&answer[at + 4..]).map_err(|e| e.to_string())
    }

    /// The value of `v`. A temporal value outside lpg's years becomes its
    /// text, which equals no expected value.
    fn decode(&self, v: &Json) -> Value {
        let value = &v["_value"];
        let text = || value.as_str().unwrap_or_default();
        // Neo4j writes a year before 0 with four digits, lpg reads six.
        let dated = || match text().strip_prefix('-') {
            Some(rest) if rest.find('-') == Some(4) => format!("-00{rest}"),
            _ => text().to_owned(),
        };
        let id = |v: &Json| {
            let id = v["_value"]["_element_id"].as_str().unwrap_or_default();
            self.ids.get(id).copied().unwrap_or(u64::MAX)
        };
        match v["$type"].as_str().unwrap_or_default() {
            "Null" => Value::Null,
            "Boolean" => Value::Bool(value.as_bool().unwrap()),
            "Integer" => Value::Int(text().parse().unwrap()),
            "Float" => Value::Float(match text() {
                "Infinity" => f64::INFINITY,
                "-Infinity" => f64::NEG_INFINITY,
                x => x.parse().unwrap(),
            }),
            "String" => Value::string(text()),
            "Base64" => Value::Bytes(from_base64(text()).into()),
            "Node" => Value::Node(id(v)),
            "Relationship" => Value::Edge(id(v)),
            "Path" => Value::Path(
                value
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(id)
                    .collect::<Vec<_>>()
                    .into(),
            ),
            "List" => Value::List(
                value
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| self.decode(x))
                    .collect::<Vec<_>>()
                    .into(),
            ),
            "Map" => {
                let fields = value.as_object().unwrap().iter();
                let fields = fields.map(|(k, v)| (Arc::from(k.as_str()), self.decode(v)));
                Value::Record(fields.collect::<Vec<_>>().into())
            }
            "Date" => match temporal::parse_datetime(&format!("{}T00:00", dated())) {
                Some(Value::LocalDateTime(d)) => Value::Date(d.date()),
                _ => Value::string(text()),
            },
            "LocalTime" | "Time" => temporal::parse_time(text()).unwrap_or_else(|| panic!("{v}")),
            "LocalDateTime" | "OffsetDateTime" | "ZonedDateTime" => {
                temporal::parse_datetime(&dated()).unwrap_or_else(|| Value::string(text()))
            }
            "Duration" => IsoDuration::parse(text())
                .unwrap_or_else(|| panic!("{v}"))
                .into(),
            "Point" => {
                let (srid, rest) = text()[5..].split_once(';').unwrap();
                let c: Vec<f64> = rest[rest.find('(').unwrap() + 1..rest.len() - 1]
                    .split(' ')
                    .map(|c| c.parse().unwrap())
                    .collect();
                crate::test_support::r#gen::values::point(
                    Srid::from_code(srid.parse().unwrap()).unwrap(),
                    &c,
                )
            }
            kind => panic!("a value of type {kind}: {v}"),
        }
    }

    pub(crate) fn run_text(&self, text: &str, params: &Parameters) -> Outcome {
        let answer = self
            .post(text, params)
            .map_err(|e| Failure::new("client", e))?;
        if let Some(e) = answer["errors"].get(0) {
            return Err(Failure::new(
                e["code"].as_str().unwrap_or_default(),
                e["message"].as_str().unwrap_or_default(),
            ));
        }
        Ok(answer["data"]["values"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .map(|r| {
                        r.as_array()
                            .unwrap()
                            .iter()
                            .map(|v| self.decode(v))
                            .collect()
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// `None` when `q` has a construct that Cypher lacks.
    /// `options` are Cypher's query options.
    pub(crate) fn run(&self, q: &Query, options: &str) -> Result<Outcome, &'static str> {
        let (text, params) = print(q, Dialect::Cypher)?;
        Ok(self.run_text(&format!("{options} {text}"), &params))
    }

    /// The graph as Neo4j stores it now, by identifiers of this read alone.
    pub(crate) fn graph(&self) -> Graph {
        let mut g = Graph::default();
        let mut ids: HashMap<String, u64> = HashMap::new();
        let props = |v: &Json| {
            v["_properties"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), self.decode(v)))
                .collect()
        };
        let read = |text| {
            let answer = self.post(text, &Parameters::new()).unwrap();
            answer["data"]["values"].as_array().unwrap().clone()
        };
        for (id, row) in (0..).zip(read("MATCH (n) RETURN n")) {
            let n = &row[0]["_value"];
            ids.insert(n["_element_id"].as_str().unwrap().to_owned(), id);
            let labels = n["_labels"].as_array().unwrap();
            g.nodes.insert(
                id,
                Node {
                    labels: labels
                        .iter()
                        .map(|l| l.as_str().unwrap().to_owned())
                        .collect(),
                    props: props(n),
                },
            );
        }
        for (id, row) in (0..).zip(read("MATCH ()-[e]->() RETURN e")) {
            let e = &row[0]["_value"];
            let end = |k: &str| ids[e[k].as_str().unwrap()];
            g.edges.insert(
                id,
                Edge {
                    label: e["_type"].as_str().unwrap().to_owned(),
                    from: end("_start_node_element_id"),
                    to: end("_end_node_element_id"),
                    directed: true,
                    props: props(e),
                },
            );
        }
        g
    }

    /// Replaces the graph.
    pub(crate) fn load(&mut self, g: &Graph) {
        self.run_text("MATCH (n) DETACH DELETE n", &Parameters::new())
            .unwrap();
        self.ids.clear();
        if g.nodes.is_empty() {
            return;
        }
        let (text, params) = insert(g);
        self.run_text(&text, &params).unwrap();
        for text in [
            "MATCH (n) RETURN elementId(n), n.uid",
            "MATCH ()-[e]->() RETURN elementId(e), e.uid",
        ] {
            for row in self.run_text(text, &Parameters::new()).unwrap() {
                if let [Value::String(id), Value::Int(uid)] = row.as_slice() {
                    self.ids.insert(id.to_string(), *uid as u64);
                }
            }
        }
    }
}
