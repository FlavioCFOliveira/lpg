//! Whole graphs of a database: a generated one written into it, and one read
//! back by value, for the tests that compare two graphs whose elements have
//! other identifiers (rmp #587).

use crate::catalog::TokenKind;
use crate::error::Error;
use crate::ops::bulk::export::{each_edge, each_node};
use crate::storage::engine::Engine;
use crate::storage::graph::EdgeEnds;
use crate::test_support::r#gen::graph::Graph;
use crate::tx::Isolation;
use crate::types::Value;

/// The elements of a graph by value, sorted: a line for each node, and one
/// for each edge with its ends' `uid`. Equal for two graphs that differ only
/// in the identifiers of their elements, when each node has its own `uid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ByValue {
    pub(crate) nodes: Vec<String>,
    pub(crate) edges: Vec<String>,
}

/// The object at `path`, such as `/public/lpg`, in `tx`.
fn id_at(tx: &mut crate::tx::Transaction, path: &str) -> Result<Option<u64>, Error> {
    let names: Vec<&str> = path.split('/').skip(1).collect();
    Ok(tx.resolve(&names)?.map(|o| o.id))
}

/// Writes `g` into the graph at `path` in one transaction; `directed` says of
/// each edge whether it is.
pub(crate) fn write(
    e: &Engine,
    path: &str,
    g: &Graph,
    mut directed: impl FnMut() -> bool,
) -> Result<(), Error> {
    let mut tx = e.begin(Isolation::Serializable)?;
    let id = id_at(&mut tx, path)?.expect("the graph is there");
    let to = tx.graph(id)?;
    let props = |all: &[(String, Value)]| -> Result<Vec<(u64, Value)>, Error> {
        all.iter()
            .map(|(k, v)| Ok((e.token(TokenKind::PropertyKey, k)?, v.clone())))
            .collect()
    };
    let mut ids = Vec::with_capacity(g.0.len());
    for n in &g.0 {
        let labels = n.labels.iter().map(|l| e.token(TokenKind::Label, l));
        let labels = labels.collect::<Result<Vec<_>, _>>()?;
        ids.push(tx.create_node(&to, &labels, &props(&n.props)?)?);
    }
    for d in &g.1 {
        let ty = e.token(TokenKind::EdgeType, &d.ty)?;
        let ends = EdgeEnds::new(ids[d.src], ids[d.dst], ty, directed());
        tx.insert_edge(&to, ends, &props(&d.props)?)?;
    }
    tx.commit()?;
    Ok(())
}

/// The graph at `path` by value; `None` if there is none.
pub(crate) fn read(e: &Engine, path: &str) -> Result<Option<ByValue>, Error> {
    let mut tx = e.begin(Isolation::Snapshot)?;
    let Some(id) = id_at(&mut tx, path)? else {
        return Ok(None);
    };
    let g = tx.graph(id)?;
    let sorted = |mut props: Vec<(String, Value)>| {
        props.sort_by(|a, b| a.0.cmp(&b.0));
        props
    };
    let mut uids = std::collections::BTreeMap::new();
    let mut nodes = Vec::new();
    each_node(e, &mut tx, &g, &mut |mut n| {
        n.labels.sort();
        let uid = n.props.iter().find(|p| p.0 == "uid").map(|p| p.1.clone());
        uids.insert(n.id, format!("{uid:?}"));
        nodes.push(format!("{:?} {:?}", n.labels, sorted(n.props)));
        Ok(())
    })?;
    let mut edges = Vec::new();
    each_edge(e, &mut tx, &g, &mut |d| {
        let mut ends = [uids[&d.src].clone(), uids[&d.dst].clone()];
        if !d.directed {
            ends.sort();
        }
        let line = (d.directed, ends, d.ty, sorted(d.props));
        edges.push(format!("{line:?}"));
        Ok(())
    })?;
    nodes.sort();
    edges.sort();
    Ok(Some(ByValue { nodes, edges }))
}
