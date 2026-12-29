//! The in-memory projection builder of commit `57c9f23` (rmp #63), kept
//! as the test oracle of the disk projection (rmp #93; design Q5 §5.2):
//! every array the disk builder writes must equal the array this builder
//! returns for the same snapshot and [`Spec`]. The `row`/`column`
//! layout follows petgraph 0.8.3 `src/csr.rs` (MIT; notice in
//! [`super`]).

use std::collections::BTreeSet;

use petgraph::graph::IndexType;

use super::{Orientation, Spec, Vectors};
use crate::algo::mem::Mem;
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::storage::graph::{Graph, IN, OUT, UND, decode_adj, decode_edge, element_of};
use crate::types::Value;
use crate::types::record;

/// Entries copied per scan call.
const SCAN_CHUNK: usize = super::SCAN_CHUNK;

/// One compressed sparse row array: the targets of node `v` are
/// `col[row[v]..row[v + 1]]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Csr<I> {
    pub(crate) row: Vec<usize>,
    pub(crate) col: Vec<I>,
}

/// A projection (module documentation).
#[derive(Debug, Clone)]
pub(crate) struct Projection<I> {
    /// The element identifier of each dense index, ascending.
    pub(crate) ids: Vec<u64>,
    pub(crate) fwd: Csr<I>,
    pub(crate) rev: Csr<I>,
    /// The element identifier of the edge at each forward position.
    pub(crate) edge_ids: Vec<u64>,
    /// The forward position of the edge at each reverse position.
    pub(crate) rev_slot: Vec<usize>,
    /// Edge property arrays by forward position ([`Spec::edge_props`]).
    pub(crate) edge_props: Vec<Vec<f64>>,
    /// Node property arrays by dense index ([`Spec::node_props`]).
    pub(crate) node_props: Vec<Vec<f64>>,
    /// The type token of the edge at each forward position, if
    /// [`Spec::edge_types`]; empty otherwise.
    pub(crate) edge_types: Vec<u64>,
    /// The label tokens of node `v`: `labels.1[labels.0[v]..labels.0[v +
    /// 1]]`, if [`Spec::node_labels`]; empty otherwise.
    pub(crate) labels: (Vec<usize>, Vec<u64>),
    pub(crate) orientation: Orientation,
    /// Node vector properties ([`Spec::vector_props`]).
    pub(crate) vectors: Vec<Vectors>,
}

/// A projection of either index type.
#[derive(Debug, Clone)]
#[allow(
    dead_code,
    reason = "the tests compare small projections; the large variant is built only"
)]
pub(crate) enum Any {
    Small(Projection<u32>),
    Large(Projection<usize>),
}

/// A property value as a projection holds it: NaN when absent or not a
/// number.
fn number(v: Option<&Value>) -> f64 {
    v.and_then(Value::number).unwrap_or(f64::NAN)
}

fn corrupt(what: &str) -> Error {
    crate::query::expr::internal(what)
}

/// Every entry of `tree` (`g`'s node, edge or adjacency tree), one chunk
/// at a time, through `f`; the statement's status is checked per chunk.
fn scan(
    mem: &mut Mem<'_>,
    tree: crate::storage::btree::Tree,
    mut f: impl FnMut(&mut Mem<'_>, &[u8], &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut lo: Vec<u8> = Vec::new();
    let mut chunk: Vec<(Vec<u8>, Vec<u8>)> = Vec::with_capacity(SCAN_CHUNK);
    loop {
        mem.check_now()?;
        chunk.clear();
        let next = mem.tx.scan_chunk_in(
            crate::tx::cursor::ScanMode::Bulk,
            tree,
            &lo,
            None,
            SCAN_CHUNK,
            |k, v| {
                chunk.push((k.to_vec(), v.to_vec()));
                true
            },
        )?;
        for (k, v) in &chunk {
            f(mem, k, v)?;
        }
        match next {
            Some(k) => lo = k,
            None => return Ok(()),
        }
    }
}

/// The tokens of `names` of `kind`; `None` for `None`. Names no element
/// has are left out (module documentation).
fn tokens(mem: &Mem<'_>, kind: TokenKind, names: Option<&Vec<String>>) -> Option<BTreeSet<u64>> {
    names.map(|ns| {
        ns.iter()
            .filter_map(|n| mem.tx.engine().token_id(kind, n))
            .collect()
    })
}

/// Builds the projection of graph `g` that `spec` describes (module
/// documentation), reserving every array from `mem` before it grows.
///
/// # Errors
///
/// 51N72 or 51N73 when the memory refuses; 25N14 once the statement is
/// stopped; storage errors.
pub(crate) fn build(
    mem: &mut Mem<'_>,
    g: &Graph,
    spec: &Spec,
    orientation: Orientation,
) -> Result<Any, Error> {
    let labels = tokens(mem, TokenKind::Label, spec.labels.as_ref());
    let types = tokens(mem, TokenKind::EdgeType, spec.types.as_ref());
    let node_keys: Vec<Option<u64>> = spec
        .node_props
        .iter()
        .map(|p| mem.tx.engine().token_id(TokenKind::PropertyKey, p))
        .collect();
    let vector_keys: Vec<Option<u64>> = spec
        .vector_props
        .iter()
        .map(|p| mem.tx.engine().token_id(TokenKind::PropertyKey, p))
        .collect();
    let edge_keys: Vec<Option<u64>> = spec
        .edge_props
        .iter()
        .map(|p| mem.tx.engine().token_id(TokenKind::PropertyKey, p))
        .collect();

    // Nodes, in identifier order.
    let mut ids: Vec<u64> = Vec::new();
    let mut node_props: Vec<Vec<f64>> = vec![Vec::new(); node_keys.len()];
    let mut label_row: Vec<usize> = Vec::new();
    let mut label_col: Vec<u64> = Vec::new();
    let mut vectors: Vec<Vectors> = vector_keys
        .iter()
        .map(|_| Vectors {
            scalar: true,
            ..Vectors::default()
        })
        .collect();
    let decode =
        labels.is_some() || !node_keys.is_empty() || !vector_keys.is_empty() || spec.node_labels;
    scan(mem, g.nodes, |mem, k, v| {
        let id = element_of(k).ok_or_else(|| corrupt("a malformed node key"))?;
        if decode {
            let (ls, ps) = record::decode(v).ok_or_else(|| corrupt("a malformed node record"))?;
            if let Some(want) = &labels
                && !ls.iter().any(|l| want.contains(l))
            {
                return Ok(());
            }
            for (arr, key) in node_props.iter_mut().zip(&node_keys) {
                let x =
                    number(key.and_then(|key| ps.iter().find(|(p, _)| *p == key).map(|(_, x)| x)));
                mem.push(arr, x)?;
            }
            for (vs, key) in vectors.iter_mut().zip(&vector_keys) {
                let at = vs.val.len();
                mem.push(&mut vs.row, at)?;
                match key.and_then(|key| ps.iter().find(|(p, _)| *p == key).map(|(_, x)| x)) {
                    Some(x) if x.number().is_some() => mem.push(&mut vs.val, number(Some(x)))?,
                    Some(Value::List(xs)) => {
                        vs.scalar = false;
                        for x in xs.iter() {
                            mem.push(&mut vs.val, number(Some(x)))?;
                        }
                    }
                    _ => {}
                }
            }
            if spec.node_labels {
                let at = label_col.len();
                mem.push(&mut label_row, at)?;
                for l in ls {
                    mem.push(&mut label_col, l)?;
                }
            }
        }
        mem.push(&mut ids, id)
    })?;
    if spec.node_labels {
        let at = label_col.len();
        mem.push(&mut label_row, at)?;
    }
    for vs in &mut vectors {
        let at = vs.val.len();
        mem.push(&mut vs.row, at)?;
    }

    // Edge properties, by edge identifier.
    let mut edge_values: Vec<(u64, Vec<f64>)> = Vec::new();
    if !edge_keys.is_empty() {
        scan(mem, g.edges, |mem, k, v| {
            let id = element_of(k).ok_or_else(|| corrupt("a malformed edge key"))?;
            let e = decode_edge(v).ok_or_else(|| corrupt("a malformed edge record"))?;
            mem.grow(edge_keys.len() * size_of::<f64>())?;
            let xs = edge_keys
                .iter()
                .map(|key| {
                    number(
                        key.and_then(|key| e.props.iter().find(|(p, _)| *p == key).map(|(_, x)| x)),
                    )
                })
                .collect();
            mem.push(&mut edge_values, (id, xs))
        })?;
    }

    // The adjacency tree: forward rows from OUT entries, reverse rows from
    // IN entries; an UND entry is in both, but in one of them in `UNDIRECTED`
    // unless it is a self-loop's (rmp #580; `super`, "Undirected edges").
    let n = ids.len();
    let dense = |id: u64| ids.binary_search(&id).ok();
    let mut fwd_row: Vec<usize> = Vec::new();
    let mut fwd_col: Vec<usize> = Vec::new();
    let mut edge_ids: Vec<u64> = Vec::new();
    let mut rev_row: Vec<usize> = Vec::new();
    let mut rev_col: Vec<usize> = Vec::new();
    // The edge and the source of each reverse entry.
    let mut rev_edge: Vec<(u64, usize)> = Vec::new();
    let mut edge_types: Vec<u64> = Vec::new();
    scan(mem, g.adj, |mem, k, _| {
        let a = decode_adj(k).ok_or_else(|| corrupt("a malformed adjacency key"))?;
        if types.as_ref().is_some_and(|t| !t.contains(&a.ty)) {
            return Ok(());
        }
        let (Some(u), Some(w)) = (dense(a.node), dense(a.nbr)) else {
            return Ok(());
        };
        let (forward, reverse) = match (a.dir, orientation) {
            (OUT, _) => (true, false),
            (IN, _) => (false, true),
            (UND, Orientation::Undirected) => (u <= w, u >= w),
            (UND, _) => (true, true),
            _ => return Err(corrupt("a malformed adjacency key")),
        };
        for (row, col, holds) in [
            (&mut fwd_row, &mut fwd_col, forward),
            (&mut rev_row, &mut rev_col, reverse),
        ] {
            if holds {
                while row.len() <= u {
                    let at = col.len();
                    mem.push(row, at)?;
                }
                mem.push(col, w)?;
            }
        }
        if forward {
            if spec.edge_types {
                mem.push(&mut edge_types, a.ty)?;
            }
            mem.push(&mut edge_ids, a.edge)?;
        }
        if reverse {
            mem.push(&mut rev_edge, (a.edge, w))?;
        }
        Ok(())
    })?;
    for (row, len) in [(&mut fwd_row, fwd_col.len()), (&mut rev_row, rev_col.len())] {
        while row.len() <= n {
            mem.push(row, len)?;
        }
    }
    if fwd_col.len() != rev_col.len() {
        return Err(corrupt("an edge without both adjacency entries"));
    }

    // The forward position of each reverse entry, through the edge
    // identifiers and the sources, which tell the two entries of an undirected
    // edge apart.
    let m = edge_ids.len();
    mem.grow(m * size_of::<((u64, usize), usize)>())?;
    let mut by_id: Vec<((u64, usize), usize)> = Vec::with_capacity(m);
    for (u, r) in fwd_row.windows(2).enumerate() {
        by_id.extend((r[0]..r[1]).map(|i| ((edge_ids[i], u), i)));
    }
    by_id.sort_unstable();
    let mut rev_slot = mem.vec(m, 0usize)?;
    for (slot, e) in rev_slot.iter_mut().zip(&rev_edge) {
        *slot = by_id
            .binary_search_by_key(e, |(id, _)| *id)
            .map(|i| by_id[i].1)
            .map_err(|_| corrupt("an edge without both adjacency entries"))?;
    }
    drop(by_id);
    drop(rev_edge);
    let mut edge_props = Vec::with_capacity(edge_keys.len());
    for p in 0..edge_keys.len() {
        let mut arr = mem.vec(m, f64::NAN)?;
        for (x, e) in arr.iter_mut().zip(&edge_ids) {
            if let Ok(i) = edge_values.binary_search_by_key(e, |(id, _)| *id) {
                *x = edge_values[i].1[p];
            }
        }
        edge_props.push(arr);
    }
    drop(edge_values);

    let parts = Parts {
        ids,
        fwd_row,
        fwd_col,
        rev_row,
        rev_col,
        edge_ids,
        rev_slot,
        edge_props,
        node_props,
        edge_types,
        labels: (label_row, label_col),
        orientation,
        vectors,
    };
    if u32::try_from(n).is_ok() {
        parts.into_projection(mem).map(Any::Small)
    } else {
        parts.into_projection(mem).map(Any::Large)
    }
}

/// The arrays of a projection before their index type is chosen.
struct Parts {
    ids: Vec<u64>,
    fwd_row: Vec<usize>,
    fwd_col: Vec<usize>,
    rev_row: Vec<usize>,
    rev_col: Vec<usize>,
    edge_ids: Vec<u64>,
    rev_slot: Vec<usize>,
    edge_props: Vec<Vec<f64>>,
    node_props: Vec<Vec<f64>>,
    edge_types: Vec<u64>,
    labels: (Vec<usize>, Vec<u64>),
    orientation: Orientation,
    vectors: Vec<Vectors>,
}

impl Parts {
    /// The projection with index type `I`: the targets are narrowed, the
    /// wider arrays dropped as each is converted.
    fn into_projection<I: IndexType>(self, mem: &mut Mem<'_>) -> Result<Projection<I>, Error> {
        let mut narrow = |col: Vec<usize>| -> Result<Vec<I>, Error> {
            mem.grow(col.len() * size_of::<I>())?;
            Ok(col.into_iter().map(I::new).collect())
        };
        let fwd_col = narrow(self.fwd_col)?;
        let rev_col = narrow(self.rev_col)?;
        Ok(Projection {
            ids: self.ids,
            fwd: Csr {
                row: self.fwd_row,
                col: fwd_col,
            },
            rev: Csr {
                row: self.rev_row,
                col: rev_col,
            },
            edge_ids: self.edge_ids,
            rev_slot: self.rev_slot,
            edge_props: self.edge_props,
            node_props: self.node_props,
            edge_types: self.edge_types,
            labels: self.labels,
            orientation: self.orientation,
            vectors: self.vectors,
        })
    }
}
