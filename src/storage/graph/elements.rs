//! The element part of the integrity check (TS-12; rmp #477): what a
//! record says is checked against the identifier counter, the names and
//! the constraints, none of which another tree of the graph repeats.

use std::collections::HashMap;

use super::{Error, Graph, Result, Store, decode_edge, element_key, element_of};
use crate::catalog::TokenKind;
use crate::index::{Element, Entity, SchemaDef, SchemaKind, check_constraint, prefix_of};
use crate::storage::btree::Tree;
use crate::storage::engine::Core;
use crate::types::record;

/// Node identifiers compared with the edge tree at a time.
const CHUNK: usize = 4096;

/// Checks the node and edge records of graph `gid`:
///
/// - each decodes, and its identifier is below `next`, the identifier
///   counter, so that no later element gets it again;
/// - no identifier is that of a node and of an edge;
/// - each label, edge type and property key has a name of its kind;
/// - each live element satisfies the constraints on it, and the index of a
///   constraint of uniqueness holds no value of two live elements. NaN
///   equals nothing and is left out ([`crate::index::exempt_from_unique`]).
///
/// One scan of the node tree, two of the edge tree and one of each
/// constraint's index, holding one record and [`CHUNK`] identifiers.
///
/// # Errors
///
/// Storage errors.
pub(crate) fn check(
    core: &Core,
    store: &Store<'_>,
    g: &Graph,
    next: u64,
    push: &mut dyn FnMut(String),
) -> Result<()> {
    let gid = g.id;
    let constraints: Vec<SchemaDef> = core
        .catalog
        .schema()
        .values()
        .filter(|d| d.graph == gid && !d.kind.is_index())
        .cloned()
        .collect();
    let mut kinds: HashMap<u64, Option<TokenKind>> = HashMap::new();
    let mut record =
        |entity: Entity, k: &[u8], v: &[u8], live: bool, push: &mut dyn FnMut(String)| {
            let what = match entity {
                Entity::Node => "node",
                Entity::Edge => "edge",
            };
            let Some(id) = element_of(k) else {
                push(format!("graph {gid}: malformed {what} key {k:?}"));
                return None;
            };
            if id >= next {
                push(format!(
                    "graph {gid}: {what} {id} is not below the next identifier {next}"
                ));
            }
            let (el, token) = match entity {
                Entity::Node => (
                    record::decode(v).map(|(tokens, props)| Element { tokens, props }),
                    TokenKind::Label,
                ),
                Entity::Edge => (
                    decode_edge(v).map(|e| Element {
                        tokens: vec![e.ty],
                        props: e.props,
                    }),
                    TokenKind::EdgeType,
                ),
            };
            let Some(el) = el else {
                push(format!("graph {gid}: {what} {id} has a malformed record"));
                return Some(id);
            };
            let keys = el.props.iter().map(|p| (p.0, TokenKind::PropertyKey));
            for (t, kind) in el.tokens.iter().map(|&t| (t, token)).chain(keys) {
                let found = *kinds
                    .entry(t)
                    .or_insert_with(|| core.catalog.tokens.kind(t));
                if found != Some(kind) {
                    push(format!(
                        "graph {gid}: {what} {id} has {kind:?} {t}, which names {found:?}"
                    ));
                }
            }
            if live {
                for d in constraints
                    .iter()
                    .filter(|d| d.entity == entity && el.tokens.contains(&d.token))
                {
                    if check_constraint(d, &el).is_err() {
                        push(format!("constraint {}: {what} {id} violates it", d.id));
                    }
                }
            }
            Some(id)
        };
    let mut from = element_key(0);
    let mut ids: Vec<u64> = Vec::with_capacity(CHUNK);
    loop {
        ids.clear();
        store.scan_range_stamped(g.nodes, &from, None, |k, v, st| {
            ids.extend(record(Entity::Node, k, v, st.deleted == 0, push));
            ids.len() < CHUNK
        })?;
        let (Some(&first), Some(&last)) = (ids.first(), ids.last()) else {
            break;
        };
        let end = last.checked_add(1).map(element_key);
        store.scan_range_stamped(
            g.edges,
            &element_key(first),
            end.as_ref().map(|e| &e[..]),
            |k, _, _| {
                if let Some(id) = element_of(k).filter(|id| ids.binary_search(id).is_ok()) {
                    push(format!("graph {gid}: {id} is a node and an edge"));
                }
                true
            },
        )?;
        match end {
            Some(e) if ids.len() == CHUNK => from = e,
            _ => break,
        }
    }
    store.scan_prefix_stamped(g.edges, b"", |k, v, st| {
        record(Entity::Edge, k, v, st.deleted == 0, push);
        true
    })?;
    for d in constraints
        .iter()
        .filter(|d| matches!(d.kind, SchemaKind::Unique | SchemaKind::NodeKey))
    {
        let link = core.catalog.schema().get(&d.link).map(|i| i.tree);
        let index = match link {
            Some(t) => store.tree(t)?,
            None => None,
        };
        let Some(index) = index else {
            push(format!("constraint {}: its index is missing", d.id));
            continue;
        };
        unique(store, d, index, g, push)?;
    }
    Ok(())
}

/// Reports two neighbouring live entries of `index` with one value, unless
/// the element is exempt.
fn unique(
    store: &Store<'_>,
    d: &SchemaDef,
    index: Tree,
    g: &Graph,
    push: &mut dyn FnMut(String),
) -> Result<()> {
    let elements = match d.entity {
        Entity::Node => g.nodes,
        Entity::Edge => g.edges,
    };
    let mut last: Vec<u8> = Vec::new();
    let mut err: Option<Error> = None;
    let mut v = Vec::new();
    store.scan_prefix_stamped(index, b"", |k, _, st| {
        if st.deleted != 0 {
            return true;
        }
        if !last.is_empty() && prefix_of(&last) == prefix_of(k) {
            // Another tree's key, when a definition names the wrong tree.
            let Some(id) = k.last_chunk::<8>() else {
                push(format!("constraint {}: malformed index key {k:?}", d.id));
                return true;
            };
            let el = match store.get_stamped(elements, id, &mut v) {
                Ok(s) => s.and_then(|_| crate::index::decode_element(d.entity, &v)),
                Err(e) => {
                    err = Some(e);
                    return false;
                }
            };
            if !el.is_some_and(|el| crate::index::exempt_from_unique(d, &el)) {
                push(format!(
                    "constraint {}: elements {:?} and {:?} have one value",
                    d.id,
                    crate::index::element_of_key(&last),
                    crate::index::element_of_key(k)
                ));
            }
        }
        last.clear();
        last.extend_from_slice(k);
        true
    })?;
    err.map_or(Ok(()), Err)
}
