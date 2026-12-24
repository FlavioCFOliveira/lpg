//! Path values and their functions (rmp #201; GE06, GF04, G004).
//!
//! A path value is [`Value::Path`]: its start node, then each edge and the
//! node after it, as element identifiers (TS-21). `PATH_LENGTH` counts its
//! edges, `ELEMENTS` lists its nodes and edges in order (both GF04),
//! `PATH [n, e, n, …]` builds one from elements (GE06) and `||` joins two
//! that meet at a node (G004). The internal functions build the path of a
//! path variable and check the different-edges rule (ID086) of a
//! quantified step.
//!
//! The representation and the rules follow Neo4j's path values, studied
//! only (Cypher Manual, "Values and types", paths: a start node and
//! alternating relationships and nodes; `length(p)` counts relationships;
//! `nodes(p)`, `relationships(p)`); a path is a walk, so an edge may be
//! traversed against its direction. Malformed paths raise ISO's 22G0Z,
//! "malformed path" (conditions insert).

use jiff::Timestamp;

use super::Func;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::expr::{Env, invalid_type, type_name};
use crate::sync::Arc;
use crate::types::Value;

/// 22G0Z, "malformed path", with what was wrong.
pub(crate) fn malformed(what: &str) -> Error {
    Error::new(
        codes::C22G0Z,
        format!("data exception: malformed path: {what}"),
    )
}

/// The edges a value holds: an edge, the edges of a path, or those of
/// each element of a list (a group variable's edges, or walks).
fn edges_of(v: &Value, out: &mut Vec<u64>) {
    match v {
        Value::Edge(e) => out.push(*e),
        Value::Path(p) => out.extend(p.iter().skip(1).step_by(2)),
        Value::List(l) => l.iter().for_each(|x| edges_of(x, out)),
        _ => {}
    }
}

/// The kernel of the path functions that need no graph.
pub(crate) fn path_kernel(f: Func, args: &[Value], _: Timestamp) -> Result<Value, Error> {
    match f {
        Func::PathLength => match &args[0] {
            Value::Path(p) => Ok(Value::Int((p.len() / 2) as i64)),
            other => Err(invalid_type(&format!(
                "PATH_LENGTH of {}",
                type_name(other)
            ))),
        },
        Func::Elements => match &args[0] {
            Value::Path(p) => Ok(Value::List(
                p.iter()
                    .enumerate()
                    .map(|(i, id)| {
                        if i % 2 == 0 {
                            Value::Node(*id)
                        } else {
                            Value::Edge(*id)
                        }
                    })
                    .collect::<Vec<_>>()
                    .into(),
            )),
            other => Err(invalid_type(&format!("ELEMENTS of {}", type_name(other)))),
        },
        Func::EdgesDisjoint => {
            let (mut a, mut b) = (Vec::new(), Vec::new());
            edges_of(&args[0], &mut a);
            edges_of(&args[1], &mut b);
            if a.len() > b.len() {
                std::mem::swap(&mut a, &mut b);
            }
            let small: std::collections::HashSet<u64> = a.into_iter().collect();
            Ok(Value::Bool(!b.iter().any(|e| small.contains(e))))
        }
        Func::PathJoin => join(args),
        // Without a graph the edges' endpoints are unknown: only the
        // shape is checked. The executor evaluates `PATH` through
        // [`value`].
        Func::PathValue => shape(args).map(|o| o.map_or(Value::Null, path)),
        _ => Err(crate::query::expr::internal(
            "a path kernel of another function",
        )),
    }
}

fn path(ids: Vec<u64>) -> Value {
    Value::Path(Arc::from(ids))
}

/// The path of a path variable: nodes, edges and walks (paths) in path
/// order, each walk starting at the node before it. NULL if a part is
/// NULL (a pattern that did not match under `OPTIONAL`).
fn join(args: &[Value]) -> Result<Value, Error> {
    let mut ids: Vec<u64> = Vec::new();
    for a in args {
        match a {
            Value::Null => return Ok(Value::Null),
            Value::Node(n) if ids.len().is_multiple_of(2) => ids.push(*n),
            Value::Edge(e) if ids.len() % 2 == 1 => ids.push(*e),
            Value::Path(w) if ids.is_empty() => ids.extend(w.iter()),
            Value::Path(w) if ids.len() % 2 == 1 && w.first() == ids.last() => {
                ids.extend(w.iter().skip(1));
            }
            other => {
                return Err(malformed(&format!(
                    "a part of type {} out of place",
                    type_name(other)
                )));
            }
        }
    }
    if ids.len().is_multiple_of(2) {
        return Err(malformed("the path does not end with a node"));
    }
    Ok(path(ids))
}

/// The identifiers of `PATH [n, e, n, …]` when its elements alternate
/// nodes and edges, starting and ending with a node; `None` when one is
/// NULL.
///
/// # Errors
///
/// 22G03 for a value that is not a node or an edge; 22G0Z for a node
/// where an edge belongs or the reverse, or an even number of elements.
fn shape(args: &[Value]) -> Result<Option<Vec<u64>>, Error> {
    if args.iter().any(Value::is_null) {
        return Ok(None);
    }
    let mut ids = Vec::with_capacity(args.len());
    for (i, a) in args.iter().enumerate() {
        match (a, i % 2) {
            (Value::Node(n), 0) => ids.push(*n),
            (Value::Edge(e), 1) => ids.push(*e),
            (Value::Node(_) | Value::Edge(_), _) => {
                return Err(malformed(
                    "nodes and edges must alternate, starting with a node",
                ));
            }
            (other, _) => {
                return Err(invalid_type(&format!(
                    "a path element of {}",
                    type_name(other)
                )));
            }
        }
    }
    if ids.len().is_multiple_of(2) {
        return Err(malformed("a path must end with a node"));
    }
    Ok(Some(ids))
}

/// `PATH [n, e, n, …]` (GE06): NULL if an element is NULL.
///
/// # Errors
///
/// As [`shape`]; 22G0Z when an edge does not join the nodes beside it, in
/// either direction (gql-compat
/// `condition/22g0z/path-whose-edge-joins-other-nodes`), or no graph of
/// the statement holds it.
pub(crate) fn value(args: &[Value], env: &mut dyn Env) -> Result<Value, Error> {
    let Some(ids) = shape(args)? else {
        return Ok(Value::Null);
    };
    for i in (1..ids.len()).step_by(2) {
        let (prev, edge, next) = (ids[i - 1], ids[i], ids[i + 1]);
        match env.endpoints(&Value::Edge(edge))? {
            Some((s, d)) if (s, d) == (prev, next) || (s, d) == (next, prev) => {}
            Some(_) => return Err(malformed("an edge does not join the nodes beside it")),
            None => return Err(malformed("an edge no graph of the statement holds")),
        }
    }
    Ok(path(ids))
}

/// `p || q` of two paths (G004): `q` must start at the node `p` ends
/// with, which appears once in the result.
///
/// # Errors
///
/// 22G0Z when it does not, or a path has no node.
pub(crate) fn concat(p: &[u64], q: &[u64]) -> Result<Value, Error> {
    if p.is_empty() || p.last() != q.first() {
        return Err(malformed(
            "the second path does not start at the node the first one ends with",
        ));
    }
    let mut ids = Vec::with_capacity(p.len() + q.len() - 1);
    ids.extend_from_slice(p);
    ids.extend_from_slice(&q[1..]);
    Ok(path(ids))
}
