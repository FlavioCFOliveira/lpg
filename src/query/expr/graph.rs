//! The operators over graph elements (rmp #546): `ELEMENT_ID` (G100),
//! `IS SOURCE OF` and `IS DESTINATION OF` (G112), `ALL_DIFFERENT` (G113),
//! `SAME` (G114) and `PROPERTY_EXISTS` (G115).
//!
//! A NULL operand gives NULL; an element that the transaction deleted
//! fails with 22G11, as a read of its properties does.
//
// Ported from selene-db @ 19b39d1
// crates/selene-gql/src/runtime/evaluator/predicates.rs (MIT OR
// Apache-2.0). Adapted: a NULL operand of ALL_DIFFERENT and SAME gives NULL
// and does not fail; a node and an edge are different elements, not
// incomparable ones.

use super::{Env, Tok, invalid_type, type_name};
use crate::error::Error;
use crate::types::Value;

/// An operator over graph elements; its operands are the elements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GraphOp {
    /// `ELEMENT_ID(x)`: the string Bolt sends as the `element_id`.
    ElementId,
    /// `n IS SOURCE OF e`, or with `false` `n IS DESTINATION OF e`.
    Endpoint(bool),
    /// `e IS DIRECTED`.
    Directed,
    /// `ALL_DIFFERENT(x, y, …)`.
    AllDifferent,
    /// `SAME(x, y, …)`.
    Same,
    /// `PROPERTY_EXISTS(x, key)`.
    PropertyExists(Tok),
    /// The operand where it is a node, or with `node` false an edge, of the
    /// graph with that index, and NULL where it is not of that graph: the
    /// variable that a graph pattern joins with (rmp #605). The binder writes
    /// it.
    Element { node: bool, graph: usize },
    /// `GRAPH <name>`, without an operand, of a graph that an earlier
    /// statement of the program creates: the graph at the path when it is
    /// evaluated.
    Named(Vec<Box<str>>),
}

impl GraphOp {
    /// Whether the operator reads the content of its operands, and not only
    /// their identity.
    pub(crate) fn reads_content(&self) -> bool {
        matches!(
            self,
            GraphOp::Endpoint(_) | GraphOp::Directed | GraphOp::PropertyExists(_)
        )
    }

    /// The operator as messages name it.
    fn text(&self) -> &'static str {
        match self {
            GraphOp::ElementId => "ELEMENT_ID",
            GraphOp::Endpoint(true) => "IS SOURCE OF",
            GraphOp::Endpoint(false) => "IS DESTINATION OF",
            GraphOp::Directed => "IS DIRECTED",
            GraphOp::AllDifferent => "ALL_DIFFERENT",
            GraphOp::Same => "SAME",
            GraphOp::PropertyExists(_) => "PROPERTY_EXISTS",
            GraphOp::Element { node: true, .. } => "a node pattern",
            GraphOp::Element { node: false, .. } => "an edge pattern",
            GraphOp::Named(_) => "GRAPH",
        }
    }
}

/// `op` of the values `args`.
///
/// # Errors
///
/// 22G03 for an operand of the wrong kind; 22G11 for a deleted element;
/// 42002 for a graph that is not in the catalog; errors of `env`.
pub(crate) fn eval(op: &GraphOp, args: &[Value], env: &mut dyn Env) -> Result<Value, Error> {
    if let GraphOp::Named(path) = op {
        return env.named_graph(path).map(Value::Graph);
    }
    let mut null = false;
    for (i, v) in args.iter().enumerate() {
        let ok = match (op, v) {
            (_, Value::Null) => {
                null = true;
                continue;
            }
            (GraphOp::Endpoint(_), v) if i == 0 => matches!(v, Value::Node(_)),
            (GraphOp::Endpoint(_) | GraphOp::Directed, v) => matches!(v, Value::Edge(_)),
            (GraphOp::Element { node: true, .. }, v) => matches!(v, Value::Node(_)),
            (GraphOp::Element { node: false, .. }, v) => matches!(v, Value::Edge(_)),
            (_, v) => matches!(v, Value::Node(_) | Value::Edge(_)),
        };
        if !ok {
            return Err(invalid_type(&format!("{} of {}", op.text(), type_name(v))));
        }
        env.live(v)?;
    }
    if null {
        return Ok(Value::Null);
    }
    let same = |a: &Value, b: &Value| match (a, b) {
        (Value::Node(a), Value::Node(b)) | (Value::Edge(a), Value::Edge(b)) => a == b,
        _ => false,
    };
    Ok(match (op, args) {
        (GraphOp::ElementId, [Value::Node(id) | Value::Edge(id)]) => Value::string(&id.to_string()),
        (GraphOp::Endpoint(source), [Value::Node(n), e]) => {
            let ends = env.endpoints(e)?;
            let is = ends.is_some_and(|(s, d)| *n == if *source { s } else { d });
            // An undirected edge has neither a source nor a destination.
            Value::Bool(is && env.is_directed(e)?)
        }
        (GraphOp::Directed, [e]) => Value::Bool(env.is_directed(e)?),
        (GraphOp::AllDifferent, xs) => Value::Bool(
            xs.iter()
                .enumerate()
                .all(|(i, a)| !xs[i + 1..].iter().any(|b| same(a, b))),
        ),
        (GraphOp::Same, xs) => Value::Bool(xs.windows(2).all(|w| same(&w[0], &w[1]))),
        (GraphOp::PropertyExists(key), [x]) => {
            // As for the property itself.
            let k = key.resolve(env).unwrap_or(crate::catalog::NO_TOKEN);
            Value::Bool(!env.property(x, k)?.is_null())
        }
        (GraphOp::Element { graph, .. }, [x]) => {
            if env.is_in(x, *graph)? {
                x.clone()
            } else {
                Value::Null
            }
        }
        _ => return Err(super::internal("a graph operator with wrong operands")),
    })
}
