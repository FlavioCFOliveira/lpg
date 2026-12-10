//! The degree tree (TS-17 Degree tree, design D7): per graph, unstamped,
//! key `(node, direction, edge type)` (8, 1 and 8 bytes, big-endian), value
//! `(count, last commit_ts)` (8 bytes each, little-endian), with entries
//! only for the nodes whose total degree reached [`DEGREE_THRESHOLD`].
//!
//! - **Commit** ([`derive()`]), under the commit latch, from the write set's
//!   adjacency entries: a node with degree entries gets ±1 per entry its
//!   commit creates or deletes at `(node, direction, type)`, with the
//!   commit's timestamp; a node without them whose commit adds edges is
//!   counted by one scan of its adjacency prefix, which holds fewer than
//!   [`DEGREE_THRESHOLD`] live entries, and gets its entries when its total
//!   reaches the threshold. A node keeps them while it lives, at any count;
//!   the commit that deletes the node deletes them. No snapshot reads the
//!   tree: only committers, under the latch, and the integrity check.
//! - **Label changes** read a dense node's entries instead of its adjacency
//!   ([`super::stats_delta`]).
//! - **Re-apply** ([`reapply`]): a change applies to an entry only if the
//!   entry's last `commit_ts` is below the commit's, so a delta applied
//!   twice counts once.
//!
//! Kùzu keeps a degree per node, direction and relationship type: the
//! `length` column of the CSR header of each relationship table's forward
//! and backward data (R-KUZU @ `89f0263`
//! `src/include/storage/table/rel_table_data.h:23-25`, MIT licence). lpg
//! keeps one only for nodes of degree at least the threshold, so an edge
//! commit at a sparse node writes no degree entry; the threshold is lpg's
//! own, fixed by measurement ([`DEGREE_THRESHOLD`]).

use std::collections::BTreeMap;

use super::{Adj, Graph, IN, corrupt, decode_adj, element_of};
use crate::index::{Derived, DerivedWrite};
use crate::storage::btree::{Store, Tree};
use crate::storage::engine::Core;
use crate::storage::error::{Error, Result};
use crate::tx::Transaction;

#[cfg(test)]
mod tests;

/// The total degree at which a node gets degree entries: 256, kept by
/// measurement (rmp #83 DECISION, `lab_degree_threshold_leaves_per_prefix`):
/// in an adjacency tree of 53 632 edges built by 500-edge commits in random
/// order, the emptiest leaf held 430 entries (median 601), so a prefix
/// of fewer than 256 entries, the most a sparse label change scans, lies
/// in at most two leaves, against one leaf for a dense node's degree
/// entries; prefixes of 832 entries and more spanned three.
pub(crate) const DEGREE_THRESHOLD: u64 = 256;

/// Bytes of a degree key.
pub(crate) const DEGREE_KEY_LEN: usize = 17;

/// The degree entries of one node: `(direction, type)` → `(count, last
/// commit_ts)`.
pub(crate) type Entries = BTreeMap<(u8, u64), (u64, u64)>;

/// A node's live adjacency entries per `(direction, type)`.
pub(crate) type Counts = BTreeMap<(u8, u64), u64>;

/// The degree key of `(node, dir, ty)`.
pub(crate) fn key(node: u64, dir: u8, ty: u64) -> [u8; DEGREE_KEY_LEN] {
    let mut k = [0u8; DEGREE_KEY_LEN];
    k[0..8].copy_from_slice(&node.to_be_bytes());
    k[8] = dir;
    k[9..17].copy_from_slice(&ty.to_be_bytes());
    k
}

/// The `(node, dir, ty)` of degree key `k`; `None` if malformed.
pub(crate) fn decode_key(k: &[u8]) -> Option<(u64, u8, u64)> {
    if k.len() != DEGREE_KEY_LEN || k[8] > IN {
        return None;
    }
    let node = u64::from_be_bytes(k[0..8].try_into().ok()?);
    let ty = u64::from_be_bytes(k[9..17].try_into().ok()?);
    Some((node, k[8], ty))
}

/// The degree value `(count, last_ts)`.
pub(crate) fn value(count: u64, last_ts: u64) -> [u8; 16] {
    let mut v = [0u8; 16];
    v[0..8].copy_from_slice(&count.to_le_bytes());
    v[8..16].copy_from_slice(&last_ts.to_le_bytes());
    v
}

/// The `(count, last_ts)` of degree value `v`; `None` if malformed.
pub(crate) fn decode_value(v: &[u8]) -> Option<(u64, u64)> {
    if v.len() != 16 {
        return None;
    }
    Some((
        u64::from_le_bytes(v[0..8].try_into().ok()?),
        u64::from_le_bytes(v[8..16].try_into().ok()?),
    ))
}

/// Applies `delta` of the commit at `ts` to the entry `(count, last_ts)`:
/// the new entry, or `None` if the entry already includes that commit
/// (`last_ts >= ts`; TS-16 Re-apply). A count never goes below zero.
pub(crate) fn reapply(entry: (u64, u64), delta: i64, ts: u64) -> Option<(u64, u64)> {
    let (count, last) = entry;
    (last < ts).then(|| (count.saturating_add_signed(delta), ts))
}

/// The degree tree of `g` as the committer sees it: the tree `tx` creates,
/// or the directory's.
///
/// # Errors
///
/// [`Error::Corruption`] if the directory lacks it; storage errors.
pub(crate) fn tree(store: &Store<'_>, tx: &Transaction, g: &Graph) -> Result<Tree> {
    if tx.created.iter().any(|t| t.id == g.degree) {
        return Ok(Tree::pending(g.degree));
    }
    store
        .tree(g.degree)?
        .ok_or_else(|| corrupt("a degree tree is missing"))
}

/// The committed degree entries of `node` in `tree` (none for a tree a
/// transaction creates).
///
/// # Errors
///
/// [`Error::Corruption`] for a malformed entry; storage errors.
pub(crate) fn entries(store: &Store<'_>, tree: Tree, node: u64) -> Result<Entries> {
    let mut out = Entries::new();
    if tree.is_pending() {
        return Ok(out);
    }
    let mut bad = false;
    store.scan_prefix(tree, &node.to_be_bytes(), |k, v| {
        match (decode_key(k), decode_value(v)) {
            (Some((_, dir, ty)), Some(e)) => {
                out.insert((dir, ty), e);
            }
            _ => bad = true,
        }
        !bad
    })?;
    if bad {
        return Err(corrupt("malformed degree entry"));
    }
    Ok(out)
}

/// The live adjacency entries of `node` in `adj`'s latest committed state,
/// per `(direction, type)`, and their total.
///
/// # Errors
///
/// [`Error::Corruption`] for a malformed key; storage errors.
pub(crate) fn adjacency_counts(store: &Store<'_>, adj: Tree, node: u64) -> Result<(Counts, u64)> {
    let mut out = BTreeMap::new();
    let mut total = 0;
    if adj.is_pending() {
        return Ok((out, total));
    }
    let mut bad = false;
    store.scan_prefix_stamped(adj, &node.to_be_bytes(), |k, _, st| {
        if st.deleted == 0 {
            match decode_adj(k) {
                Some(a) => {
                    *out.entry((a.dir, a.ty)).or_insert(0) += 1;
                    total += 1;
                }
                None => bad = true,
            }
        }
        !bad
    })?;
    if bad {
        return Err(corrupt("malformed adjacency key"));
    }
    Ok((out, total))
}

/// The degree-tree writes of `tx`'s commit at `ts` (module documentation),
/// appended to `d` with their write keys (TS-15 Write keys), under the
/// commit latch, from the latest committed state before the batch.
///
/// # Errors
///
/// Storage errors; [`Error::Corruption`] for a malformed committed entry;
/// [`Error::InvalidArgument`] for a malformed key in the write set.
pub(crate) fn derive(
    _core: &Core,
    store: &Store<'_>,
    tx: &Transaction,
    ts: u64,
    d: &mut Derived,
) -> Result<()> {
    for g in &tx.graphs {
        let writes = |t: Tree| {
            tx.writes
                .range((t.id(), Vec::new())..)
                .take_while(move |((id, _), _)| *id == t.id())
        };
        // Per node, the change of each `(direction, type)`.
        let mut deltas: BTreeMap<u64, BTreeMap<(u8, u64), i64>> = BTreeMap::new();
        for ((_, key), p) in writes(g.adj) {
            let a: Adj =
                decode_adj(key).ok_or(Error::InvalidArgument("a malformed adjacency key"))?;
            *deltas
                .entry(a.node)
                .or_default()
                .entry((a.dir, a.ty))
                .or_insert(0) += if p.value.is_some() { 1 } else { -1 };
        }
        let mut deleted = Vec::new();
        if !g.nodes.is_pending() {
            for ((_, key), p) in writes(g.nodes) {
                if p.value.is_none() {
                    deleted.push(
                        element_of(key).ok_or(Error::InvalidArgument("a malformed node key"))?,
                    );
                }
            }
        }
        if deltas.is_empty() && deleted.is_empty() {
            continue;
        }
        let tree = tree(store, tx, g)?;
        let mut put = |k: [u8; DEGREE_KEY_LEN], v: Option<[u8; 16]>| {
            d.keys.push((tree.id(), k[..].into()));
            d.writes.push(DerivedWrite {
                tree,
                key: k.to_vec(),
                value: v.map(|v| v.to_vec()),
                stamp: 0,
            });
        };
        // A deleted node's entries go with it; its edges are deleted by the
        // same commit.
        for &node in &deleted {
            for &(dir, ty) in entries(store, tree, node)?.keys() {
                put(key(node, dir, ty), None);
            }
            deltas.remove(&node);
        }
        for (node, per) in deltas {
            let have = entries(store, tree, node)?;
            if !have.is_empty() {
                for ((dir, ty), delta) in per {
                    if delta == 0 {
                        continue;
                    }
                    let old = have.get(&(dir, ty)).copied().unwrap_or((0, 0));
                    if let Some((c, last)) = reapply(old, delta, ts) {
                        put(key(node, dir, ty), Some(value(c, last)));
                    }
                }
                continue;
            }
            // A node without entries has fewer live adjacency entries than
            // the threshold, so only a commit that adds edges can bring it
            // there, and the scan reads fewer than the threshold.
            let net: i64 = per.values().sum();
            if net <= 0 {
                continue;
            }
            let (mut counts, total) = adjacency_counts(store, g.adj, node)?;
            if total.saturating_add_signed(net) < DEGREE_THRESHOLD {
                continue;
            }
            for ((dir, ty), delta) in per {
                let c = counts.entry((dir, ty)).or_insert(0);
                *c = c.saturating_add_signed(delta);
            }
            for ((dir, ty), c) in counts {
                if c > 0 {
                    put(key(node, dir, ty), Some(value(c, ts)));
                }
            }
        }
    }
    Ok(())
}

/// The degree part of the integrity check (TS-12) of graph `gid`, with its
/// node, adjacency and degree trees, under the commit latch the caller
/// holds: the degree entries of every node that has them equal its live
/// adjacency entries per direction and type (an entry may count 0); a node
/// without them has fewer than [`DEGREE_THRESHOLD`] live adjacency
/// entries; every entry belongs to a live node. One scan of the adjacency
/// tree, holding one node's counts, and one of the degree tree, with point
/// reads and prefix scans of the other trees.
///
/// # Errors
///
/// Storage errors.
pub(crate) fn check(
    store: &Store<'_>,
    gid: u64,
    (nodes, adj, tree): (Tree, Tree, Tree),
    push: &mut dyn FnMut(String),
) -> Result<()> {
    let mut compare = |node: u64, counts: &Counts, total: u64| -> Result<()> {
        let have = entries(store, tree, node)?;
        if have.is_empty() {
            if total >= DEGREE_THRESHOLD {
                push(format!(
                    "graph {gid}: node {node} has {total} adjacency entries and no degree entries"
                ));
            }
            return Ok(());
        }
        for (&(dir, ty), &c) in counts {
            let got = have.get(&(dir, ty)).map(|e| e.0);
            if got != Some(c) {
                push(format!(
                    "graph {gid}: node {node} has {c} adjacency entries in direction {dir} \
                     of type {ty}, its degree entry {got:?}"
                ));
            }
        }
        for (&(dir, ty), &(n, _)) in &have {
            if n > 0 && !counts.contains_key(&(dir, ty)) {
                push(format!(
                    "graph {gid}: node {node} has a degree entry of {n} in direction {dir} \
                     of type {ty} and no such adjacency entry"
                ));
            }
        }
        Ok(())
    };
    let mut err: Option<Error> = None;
    let mut cur: Option<(u64, Counts, u64)> = None;
    store.scan_prefix_stamped(adj, b"", |k, _, st| {
        let Some(a) = decode_adj(k) else {
            return true;
        };
        if st.deleted != 0 {
            return true;
        }
        if cur.as_ref().is_some_and(|c| c.0 != a.node)
            && let Some((node, counts, total)) = cur.take()
            && let Err(e) = compare(node, &counts, total)
        {
            err = Some(e);
            return false;
        }
        let c = cur.get_or_insert_with(|| (a.node, Counts::new(), 0));
        *c.1.entry((a.dir, a.ty)).or_insert(0) += 1;
        c.2 += 1;
        true
    })?;
    if let Some(e) = err {
        return Err(e);
    }
    if let Some((node, counts, total)) = cur.take() {
        compare(node, &counts, total)?;
    }
    // Entries of a node that is not live, or that count edges a node no
    // longer has at all.
    let mut last: Option<(u64, bool)> = None;
    let mut v = Vec::new();
    let mut r = Ok(());
    store.scan_prefix(tree, b"", |k, val| {
        let (Some((node, dir, ty)), Some((n, _))) = (decode_key(k), decode_value(val)) else {
            push(format!("graph {gid}: malformed degree entry {k:?}"));
            return true;
        };
        let mut step = || -> Result<()> {
            if last.is_none_or(|(l, _)| l != node) {
                let live = store
                    .get_stamped(nodes, &super::element_key(node), &mut v)?
                    .is_some_and(|st| st.deleted == 0);
                if !live {
                    push(format!(
                        "graph {gid}: degree entries of node {node}, which is not a live node"
                    ));
                }
                let mut any = false;
                store.scan_prefix_stamped(adj, &node.to_be_bytes(), |_, _, st| {
                    any = st.deleted == 0;
                    !any
                })?;
                last = Some((node, any));
            }
            if n > 0 && last.is_some_and(|(_, any)| !any) {
                push(format!(
                    "graph {gid}: node {node} has a degree entry of {n} in direction {dir} \
                     of type {ty} and no adjacency entry"
                ));
            }
            Ok(())
        };
        match step() {
            Ok(()) => true,
            Err(e) => {
                r = Err(e);
                false
            }
        }
    })?;
    r
}
