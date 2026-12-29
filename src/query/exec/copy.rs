//! `CREATE GRAPH … AS COPY OF h` (GG05): the copy of a graph's elements
//! into a graph that the same statement created.
//!
//! The copy reads the source as the transaction sees it, its own changes
//! included, and writes through the transaction's write set, so that it
//! commits or rolls back with the rest of the transaction. Not through the
//! fast load (`src/ops/bulk/fast.rs`), which commits by itself. Every
//! element gets a new identifier; its labels, type and properties stay, and
//! an undirected edge stays undirected. The values of a copy into a graph of a
//! closed type are adjusted to it as `INSERT` adjusts them. The degrees and the statistics of the
//! new graph are derived at commit, as for any other write.
//!
//! Memory: the elements are read in chunks of at most [`CHUNK`] bytes (one
//! element, if it is larger), and the new identifiers of the nodes are in a
//! map that spills ([`SpillMap`]), as the write set does.
//!
//! Indexes and constraints are not part of a graph in GQL and are not
//! copied.
//!
//! Studied: tamnd/zu @ `a821319` `crates/zu/src/catalog_stmt.rs`
//! (`copy_source`, `copy_into`; Apache-2.0), which resolves the source before
//! it creates anything and copies by value.

use super::write::{Owner, check_edge, check_node, fit_to_type};
use super::{Cx, Workspace, graph_type_of};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::storage::error::Error as StorageError;
use crate::storage::graph::{EdgeEnds, Graph, decode_edge, element_key, element_of};
use crate::storage::spill::{OP_KIND, SpillMap};
use crate::tx::cursor::ScanMode;
use crate::types::record;

/// The bytes of records read at once.
const CHUNK: usize = 64 << 10;

/// An element's identifier and its record.
type Raw = (u64, Vec<u8>);

/// Whether the elements read are nodes or edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Nodes,
    Edges,
}

fn malformed(what: &'static str) -> Error {
    StorageError::Corruption(what.into()).into()
}

/// Copies every element of graph `source` into the empty graph `target`.
///
/// # Errors
///
/// G2000 when both graphs are closed and their graph types differ (opengql/tck
/// @ `d5f9e88` `graphs/Create2.feature` [7]), and for an element of an open
/// `source` that no element type of `target` describes; those of
/// [`fit_to_type`]; storage errors; 25N14 once the statement is stopped. The caller's transaction
/// then fails, so no part of the copy stays.
pub(super) fn copy_graph(cx: &mut Cx<'_>, source: u64, target: u64) -> Result<(), Error> {
    let from = cx.tx.graph(source)?;
    let to = cx.tx.graph(target)?;
    // A closed graph holds nothing that its type does not describe.
    let closed = match (graph_type_of(cx.tx, target)?, graph_type_of(cx.tx, source)?) {
        (Some(t), Some(s)) if !t.same(&s) => {
            return Err(Error::new(
                codes::CG2000,
                "graph type violation: the graph type of the copied graph is another one",
            ));
        }
        (Some(_), Some(_)) | (None, _) => None,
        (t, None) => t,
    };
    let mut ws = Workspace::default();
    let mut ids = SpillMap::new(cx.tx.engine().spill_dir(OP_KIND));
    let mut next = Some(0);
    while let Some(lo) = next {
        let mark = cx.mark();
        let (chunk, resume) = read(cx, &from, What::Nodes, lo)?;
        for (id, raw) in chunk {
            cx.st.tick()?;
            let (labels, mut props) =
                record::decode(&raw).ok_or_else(|| malformed("malformed node record"))?;
            if let Some(gt) = &closed {
                fit_to_type(cx, &to, gt, &Owner::Node(&labels), &mut props)?;
            }
            let new = cx.tx.create_node(&to, &labels, &props)?;
            ids.insert(&id.to_be_bytes(), &new.to_be_bytes(), &mut ws.budget(cx))?;
            if let Some(gt) = &closed {
                check_node(cx, &to, gt, new)?;
            }
        }
        cx.forget(mark);
        next = resume;
    }
    let mut next = Some(0);
    while let Some(lo) = next {
        let mark = cx.mark();
        let (chunk, resume) = read(cx, &from, What::Edges, lo)?;
        for (_, raw) in chunk {
            cx.st.tick()?;
            let mut e = decode_edge(&raw).ok_or_else(|| malformed("malformed edge record"))?;
            let (src, dst) = (renamed(&mut ids, e.src)?, renamed(&mut ids, e.dst)?);
            let ends = if e.directed {
                EdgeEnds::directed(src, dst, e.ty)
            } else {
                EdgeEnds::undirected(src, dst, e.ty)
            };
            if let Some(gt) = &closed {
                let owner = Owner::Edge(e.ty, src, dst, e.directed);
                fit_to_type(cx, &to, gt, &owner, &mut e.props)?;
            }
            let new = cx.tx.insert_edge(&to, ends, &e.props)?;
            if let Some(gt) = &closed {
                check_edge(cx, &to, gt, new, None)?;
            }
        }
        cx.forget(mark);
        next = resume;
    }
    Ok(())
}

/// The identifier that the copy gave to node `id` of the source.
fn renamed(ids: &mut SpillMap, id: u64) -> Result<u64, Error> {
    let mut v = Vec::with_capacity(8);
    if ids.get(&id.to_be_bytes(), &mut v)?
        && let Ok(b) = <[u8; 8]>::try_from(v.as_slice())
    {
        return Ok(u64::from_be_bytes(b));
    }
    Err(malformed("an edge whose endpoint does not exist"))
}

/// The records of `what` of `g` from identifier `lo`, up to [`CHUNK`] bytes
/// but at least one, and where to go on, if there may be more. Their memory
/// and that of their decoded values is charged as built.
fn read(cx: &mut Cx<'_>, g: &Graph, what: What, lo: u64) -> Result<(Vec<Raw>, Option<u64>), Error> {
    let tree = match what {
        What::Nodes => g.nodes,
        What::Edges => g.edges,
    };
    let mut out: Vec<Raw> = Vec::new();
    let (mut bytes, mut bad) = (0, false);
    cx.tx.scan_chunk_in(
        ScanMode::Bulk,
        tree,
        &element_key(lo),
        None,
        usize::MAX,
        |k, v| {
            let Some(id) = element_of(k) else {
                bad = true;
                return false;
            };
            bytes += size_of::<Raw>() + v.len();
            out.push((id, v.to_vec()));
            bytes < CHUNK
        },
    )?;
    if bad {
        return Err(malformed("malformed element key"));
    }
    let next = if bytes < CHUNK {
        None
    } else {
        out.last().and_then(|(id, _)| id.checked_add(1))
    };
    // The record, its decoded values and its new encoding.
    cx.build(3 * bytes as u64)?;
    Ok((out, next))
}
