//! The persistent catalog (TS-17, FR-DB-001, FR-CAT-001, FR-CAT-002,
//! FR-CAT-004): one catalog tree per database, whose entries join the
//! transaction's write set, so catalog and data changes commit and roll
//! back together.
//!
//! **Catalog tree** (tree [`CATALOG_TREE`], [`Keys::Prefix`] leaves). Keys
//! start with a kind byte:
//!
//! | Key | Value | Stamps |
//! |---|---|---|
//! | `0x01`, parent id (8, big-endian), escaped name | kind (1), object id (8, LE), owner length (varint), owner, definition | stamped |
//! | `0x02`, object id (8, big-endian) | parent id (8, LE), name | stamped |
//! | `0x03`, token kind (1), name | token id (8, LE) | none |
//! | `0x04`, token id (8, big-endian) | token kind (1), name | none |
//! | `0x05`, graph id (8, big-endian), object id (8, big-endian) | index or constraint definition ([`crate::index::SchemaDef`]) | stamped |
//!
//! The name entry is `(parent_id, name) → (object_id, kind, owner,
//! definition)` and the reverse entry `object_id → (parent_id, name)`
//! (TS-17). The parent of a top-level directory or schema is the root
//! directory, [`ROOT`], which has no entry. A directory or schema lies in
//! the root or in a directory; a graph or graph type lies in a schema
//! (FR-CAT-001). Directory nesting is bounded only by the key size: each
//! name entry holds one name, at most [`MAX_NAME`] bytes (BR-GQL-002 item
//! IL020, user decision 2026-10-07).
//!
//! **Long names** (GB01, rmp #545; format version 5). A name whose key would
//! pass the key limit has a *cut* key: its first [`CUT`] bytes and a 128-bit
//! hash of the whole name ([`name_hash`]). In a name key the two are parted by
//! 0x00 0x01, which no escaped name holds, so the keys stay prefix-free; the
//! value then starts with the length (4 bytes, little-endian) and the bytes of
//! the name. In a token key they are parted by 0x00, and the name is in the
//! identifier entry. Two names with one cut key are told apart by the name in
//! the value: the second one is refused.
//!
//! **Escaped names** (format version 2; TS-17, design D1). The name in a
//! name key is the UTF-8 bytes with 0x00 written as 0x00 0xFF and ended by
//! 0x00 0x00, the string escape of the index key encoding
//! ([`crate::types::key`]). Name keys are then prefix-free ("ab" is no
//! longer a prefix of "abc"), so a version entry, its base key and 8 more
//! bytes, sorts before every other name key (TS-06 Version entries). The
//! escape keeps the order of names: a proper prefix still sorts first.
//!
//! **Definitions.** A graph's: its node, edge and adjacency tree
//! identifiers and its graph type's object identifier (0 for none), each 8
//! bytes little-endian. A graph type's: the bytes it was created with,
//! never changed (its check is Sprint 3's). A directory's and a schema's:
//! none.
//!
//! **Creation** (TS-17 Creation). [`bootstrap`] gives the entries that
//! `create` writes into `data-1`, frozen: the default schema ([`DEFAULT_SCHEMA_ID`])
//! and the default graph ([`DEFAULT_GRAPH_ID`]) with the owner `create`
//! receives (FR-DB-005, FR-AUTH-002).
//!
//! **Names** (TS-17 Catalog names, TS-15). Creating or dropping an object
//! takes the X lock on its name key, then applies the write-write rule:
//! of two transactions that create the same name, the second waits, then
//! fails with 25N11 if the first committed, under snapshot isolation too.
//! Creating an object in a directory or schema also takes the S lock on the
//! parent's name key, and dropping a directory or schema takes X there and
//! then checks the latest committed children: a child created after the
//! dropper's snapshot fails it with 25N11 unless the child's drop has
//! committed, which the dropper learns by taking the S lock on the child's
//! name, so waiting for its dropper to end, and reading it again (a drop
//! the check sees may still be undone, TS-16 step 6; as PostgreSQL's
//! referential check reads the latest committed rows and fails a transaction-snapshot
//! transaction that finds one its snapshot does not see, R-PG @ `1f22453`
//! `src/backend/utils/adt/ri_triggers.c:2683-2699`). Without the parent
//! locks, under snapshot isolation a schema could be dropped while a graph
//! is created in it (TS-17 Parents).
//!
//! **Graph types in use** (FR-CAT-001). A graph names its graph type, so
//! the graph type cannot be dropped while a graph uses it, as PostgreSQL
//! refuses to drop an object other objects depend on unless the drop
//! cascades (RESTRICT, R-PG @ `1f22453`
//! `src/backend/catalog/dependency.c:1160-1168`, SQLSTATE 2BP01). Creating
//! a graph takes the S lock on its graph type's name, which the dropper
//! takes X, so one of the two waits for the other, as PostgreSQL's
//! foreign-key creation locks the referenced table against concurrent
//! changes (R-PG `src/backend/commands/tablecmds.c:10188-10190`). The
//! dropper then checks the latest committed graphs as for children above:
//! one that uses the type and was created after its snapshot fails it
//! with 25N11 unless its drop has committed; the creator that waited finds the type's name entry
//! delete-stamped after its snapshot and fails with 25N11 (the write-write
//! rule of [`Transaction::lock_key`]).
//!
//! **Tokens** ([`Tokens`], TS-17 Tokens). Unstamped and never deleted. A
//! missing token is created at once in an inner commit of its own, under a
//! per-database latch, after a second lookup (Neo4j `CreatingTokenHolder`,
//! R-NEO `community/token-api/.../CreatingTokenHolder.java:62-71`). The
//! committed tokens are kept in memory, loaded at open (Neo4j `TokenHolder`,
//! Memgraph `NameIdMapper`).
//!
//! **Cache** ([`Catalog::objects`]). The latest committed objects, loaded at
//! open and changed by each commit when it is applied, under the commit
//! latch ([`Effects`]), and the latest committed index and constraint
//! definitions ([`Catalog::schema`]), which committers read under the
//! commit latch (TS-18 step 2, [`crate::index`]).

pub(crate) mod stats;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::index::{SCHEMA, SchemaDef};
use crate::storage::btree::node::put_varint;
use crate::storage::btree::{Keys, Store, Tree, Write};
use crate::storage::datafile::Bootstrap;
use crate::storage::engine::{Core, Engine};
use crate::storage::error::{Error, Missing, Result};
use crate::storage::graph::Graph;
use crate::storage::memory::Reservation;
use crate::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use crate::tx::Transaction;
use crate::tx::commit::Ids;
use crate::tx::lock::{Mode, Resource};

/// The catalog tree's identifier, created by `create`.
pub(crate) const CATALOG_TREE: u64 = 1;
/// The statistics tree's identifier, created by `create` (TS-11).
pub(crate) const STATS_TREE: u64 = 2;
/// The node, edge and adjacency trees of the default graph.
pub(crate) const DEFAULT_GRAPH_TREES: [u64; 3] = [3, 4, 5];
/// The garbage tree's identifier, reserved by `create` in format version 2
/// (TS-05 Create; TS-14 Garbage collection; its use is rmp #80).
pub(crate) const GARBAGE_TREE: u64 = 6;
/// The default graph's degree tree, created by `create` in format
/// version 2 and named by the default graph's definition (TS-17 Degree
/// tree).
pub(crate) const DEFAULT_DEGREE_TREE: u64 = 7;
/// The trees of the default graph's node-label and edge-type lookup
/// indexes, created by `create` in format version 2 (TS-18 Default lookup
/// indexes, rmp #82).
pub(crate) const DEFAULT_LOOKUP_TREES: [u64; 2] = [8, 9];
/// The catalog object identifiers of the default graph's node-label and
/// edge-type lookup indexes (TS-17 Creation, TS-18 Default lookup
/// indexes).
pub(crate) const DEFAULT_LOOKUP_IDS: [u64; 2] = [3, 4];
/// The trees `create` writes: catalog, statistics, the default graph's,
/// and the four reserved above.
#[cfg(test)]
pub(crate) const CREATED_TREES: u64 = 9;
/// The root directory: the parent of top-level objects. It has no entry.
pub(crate) const ROOT: u64 = 0;
/// The default schema's object identifier (FR-DB-005).
pub(crate) const DEFAULT_SCHEMA_ID: u64 = 1;
/// The default graph's object identifier (FR-DB-005).
pub(crate) const DEFAULT_GRAPH_ID: u64 = 2;
/// The next catalog-object identifier after create: above the default
/// schema, the default graph and its two lookup indexes.
pub(crate) const FIRST_OBJECT_ID: u64 = 5;
/// The default schema's name (user decision 2026-10-08, rmp #31): GQL
/// fixes no name; PostgreSQL names its default schema `public`.
pub(crate) const DEFAULT_SCHEMA: &str = "public";
/// The default graph's name, in the default schema, so its catalog path is
/// `/public/lpg` (user decision 2026-10-08, rmp #31): named after the
/// product, as Neo4j and Memgraph name their default database.
pub(crate) const DEFAULT_GRAPH: &str = "lpg";
/// The token of no name: what reads by a name that has none reads by this one.
pub(crate) const NO_TOKEN: u64 = u64::MAX;
/// The longest name of a catalog object, a label, an edge type or a property,
/// in bytes: 16 383 characters, the longest identifier of GB01, of 4 bytes
/// each.
pub(crate) const MAX_NAME: usize = 4 * 16_383;
/// What the name of the graph type object of an inline type begins with; the
/// name of its graph follows.
pub(crate) const INLINE_TYPE: &str = "$graph type of ";
/// The longest name that a name key holds whole, in bytes, each 0x00 byte
/// counted twice: the key is the kind byte, the parent identifier and the
/// escaped name with its 2-byte terminator, at most 1 000 bytes, the
/// stamped-key limit (TS-05 Key size, format version 2).
const WHOLE_NAME: usize = crate::storage::btree::MAX_STAMPED_KEY - 9 - 2;
/// The longest name that a token key holds whole, in bytes: a token key is the
/// kind byte, the token kind and the name; token entries are unstamped (TS-17
/// Tokens), so the 1 024-byte limit applies. The value is that of format
/// version 1.
const WHOLE_TOKEN: usize = 1014;
/// The first bytes of a longer name that its key holds (module documentation,
/// "Long names"): escaped, they are at most twice as many.
const CUT: usize = 480;
/// Names of one commit of [`Engine::create_tokens`], at most.
pub(crate) const TOKEN_BATCH: usize = 1024;
/// Bytes of the names of one commit of [`Engine::create_tokens`], at most:
/// the commit's pages stay in the pool until it is durable, so a small cap
/// must hold them.
const TOKEN_BATCH_BYTES: usize = 64 << 10;
/// The longest owner principal, in bytes: it lies in the name entry's
/// value, which `create` writes into one leaf.
pub(crate) const MAX_OWNER: usize = 1024;

const NAME: u8 = 1;
const REVERSE: u8 = 2;
const TOKEN: u8 = 3;
const TOKEN_ID: u8 = 4;

/// The kind of a catalog object (FR-CAT-001).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    /// A directory: holds directories and schemas.
    Directory = 1,
    /// A schema: holds graphs and graph types.
    Schema = 2,
    /// A graph type.
    GraphType = 3,
    /// A graph.
    Graph = 4,
}

impl Kind {
    fn from_byte(b: u8) -> Option<Kind> {
        Some(match b {
            1 => Kind::Directory,
            2 => Kind::Schema,
            3 => Kind::GraphType,
            4 => Kind::Graph,
            _ => return None,
        })
    }
}

/// The trees and graph type of a graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GraphDef {
    /// The node tree's identifier.
    pub(crate) nodes: u64,
    /// The edge tree's identifier.
    pub(crate) edges: u64,
    /// The adjacency tree's identifier.
    pub(crate) adj: u64,
    /// The graph type's object identifier, 0 for none.
    pub(crate) graph_type: u64,
    /// The degree tree's identifier (TS-17 Degree tree).
    pub(crate) degree: u64,
}

/// What an object's entry defines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Definition {
    /// A directory or a schema.
    None,
    /// A graph type: the bytes it was created with, never changed.
    GraphType(Vec<u8>),
    /// A graph.
    Graph(GraphDef),
}

/// A catalog object as its entries record it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Object {
    /// Its identifier: monotonic, never reused (TS-17).
    pub(crate) id: u64,
    /// Its parent's identifier, [`ROOT`] for a top-level object.
    pub(crate) parent: u64,
    /// Its name in its parent.
    pub(crate) name: String,
    /// Its kind.
    pub(crate) kind: Kind,
    /// The principal that created it (FR-AUTH-002).
    pub(crate) owner: String,
    /// Its definition.
    pub(crate) definition: Definition,
}

/// The name key of `name` in `parent`, with the name escaped (module
/// documentation, "Escaped names").
pub(crate) fn name_key(parent: u64, name: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(9 + name_len(name).min(WHOLE_NAME) + 2);
    k.push(NAME);
    k.extend_from_slice(&parent.to_be_bytes());
    if name_len(name) <= WHOLE_NAME {
        crate::types::key::put_bytes(&mut k, name.as_bytes());
    } else {
        crate::types::key::put_bytes(&mut k, &name.as_bytes()[..CUT]);
        // The end of an escaped name, 0x00 0x00, made that of a cut one.
        let end = k.len() - 1;
        k[end] = CUT_NAME;
        k.extend_from_slice(&name_hash(name));
    }
    k
}

/// The byte after 0x00 that ends the first bytes of a cut name.
const CUT_NAME: u8 = 1;

/// The hash of a name in its cut key: FNV-1a of 128 bits
/// (<https://datatracker.ietf.org/doc/html/rfc9923>), big-endian. It is part
/// of the storage format.
fn name_hash(name: &str) -> [u8; 16] {
    name.bytes()
        .fold(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d_u128, |h, b| {
            (h ^ u128::from(b)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013B)
        })
        .to_be_bytes()
}

/// Whether a statement or a new token may use `name`: it is not empty and
/// holds no U+0000, as in Neo4j (42I11; rmp #445).
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('\0')
}

/// Whether an object of `kind` may be called `name`, as far as its length
/// goes: 1 to [`MAX_NAME`] bytes, and as many after [`INLINE_TYPE`], so that a
/// graph with the longest name can have an inline type (rmp #604).
pub(crate) fn name_fits(kind: Kind, name: &str) -> bool {
    let name = match name.strip_prefix(INLINE_TYPE) {
        Some(graph) if kind == Kind::GraphType && !graph.is_empty() => graph,
        _ => name,
    };
    (1..=MAX_NAME).contains(&name.len())
}

/// Refuses U+0000 in the name of a new catalog object: no statement can
/// write such a name (rmp #445). `create_object` does not, so that a test
/// can make the names that an older version accepted.
fn no_nul(name: &str) -> Result<()> {
    if name.contains('\0') {
        return Err(Error::InvalidArgument("a catalog name holds U+0000"));
    }
    Ok(())
}

/// The length of `name` as [`WHOLE_NAME`] counts it: its bytes, each 0x00
/// counted twice, as the escape writes it.
fn name_len(name: &str) -> usize {
    name.len() + name.bytes().filter(|&b| b == 0).count()
}

/// What the name part of a name key holds.
enum KeyName {
    /// A whole name.
    Whole(String),
    /// A cut one: the name is in the value.
    Cut,
}

/// The name that the escaped name `b` holds, or `None` unless `b` is exactly
/// one escaped name and its terminator, or a cut one and its hash.
fn unescape_name(b: &[u8]) -> Option<KeyName> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != 0 {
            out.push(b[i]);
            i += 1;
            continue;
        }
        match *b.get(i + 1)? {
            0xFF => out.push(0),
            0 if i + 2 == b.len() => return String::from_utf8(out).ok().map(KeyName::Whole),
            CUT_NAME if i + 18 == b.len() => return Some(KeyName::Cut),
            _ => return None,
        }
        i += 2;
    }
    // No terminator.
    None
}

/// The prefix of the name keys of `parent`'s children.
fn children_prefix(parent: u64) -> [u8; 9] {
    let mut k = [0u8; 9];
    k[0] = NAME;
    k[1..].copy_from_slice(&parent.to_be_bytes());
    k
}

/// The reverse key of object `id`.
pub(crate) fn reverse_key(id: u64) -> [u8; 9] {
    let mut k = [0u8; 9];
    k[0] = REVERSE;
    k[1..].copy_from_slice(&id.to_be_bytes());
    k
}

fn encode_object(o: &Object) -> Vec<u8> {
    let mut v = Vec::with_capacity(32 + o.owner.len());
    if name_len(&o.name) > WHOLE_NAME {
        // At most `MAX_NAME` bytes.
        v.extend_from_slice(&(o.name.len() as u32).to_le_bytes());
        v.extend_from_slice(o.name.as_bytes());
    }
    v.push(o.kind as u8);
    v.extend_from_slice(&o.id.to_le_bytes());
    put_varint(&mut v, o.owner.len() as u64);
    v.extend_from_slice(o.owner.as_bytes());
    match &o.definition {
        Definition::None => {}
        Definition::GraphType(d) => v.extend_from_slice(d),
        Definition::Graph(g) => {
            for x in [g.nodes, g.edges, g.adj, g.graph_type, g.degree] {
                v.extend_from_slice(&x.to_le_bytes());
            }
        }
    }
    v
}

fn le(b: &[u8]) -> Option<u64> {
    Some(u64::from_le_bytes(b.try_into().ok()?))
}

/// Decodes the name entry `key` → `value`; `None` if malformed.
fn decode_object(key: &[u8], value: &[u8]) -> Option<Object> {
    if key.len() < 9 || key[0] != NAME {
        return None;
    }
    let parent = u64::from_be_bytes(key[1..9].try_into().ok()?);
    let (name, value) = match unescape_name(&key[9..])? {
        KeyName::Whole(name) => (name, value),
        KeyName::Cut => {
            let (n, rest) = value.split_first_chunk::<4>()?;
            let (name, rest) = rest.split_at_checked(u32::from_le_bytes(*n) as usize)?;
            let name = String::from_utf8(name.to_vec()).ok()?;
            (name_key(parent, &name) == key).then_some((name, rest))?
        }
    };
    let kind = Kind::from_byte(*value.first()?)?;
    let id = le(value.get(1..9)?)?;
    let mut at = 9;
    let mut n = 0u64;
    let mut shift = 0;
    loop {
        let b = *value.get(at)?;
        at += 1;
        // The tenth byte holds the highest bit alone: any other bit would
        // be lost (rmp #462).
        if shift == 63 && b > 1 {
            return None;
        }
        n |= u64::from(b & 0x7F) << shift;
        if b < 0x80 {
            break;
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
    let n = usize::try_from(n).ok()?;
    let owner = String::from_utf8(value.get(at..at.checked_add(n)?)?.to_vec()).ok()?;
    let rest = &value[at + n..];
    let definition = match kind {
        Kind::Directory | Kind::Schema if rest.is_empty() => Definition::None,
        Kind::GraphType => Definition::GraphType(rest.to_vec()),
        Kind::Graph if rest.len() == 40 => Definition::Graph(GraphDef {
            nodes: le(&rest[0..8])?,
            edges: le(&rest[8..16])?,
            adj: le(&rest[16..24])?,
            graph_type: le(&rest[24..32])?,
            degree: le(&rest[32..40])?,
        }),
        _ => return None,
    };
    Some(Object {
        id,
        parent,
        name,
        kind,
        owner,
        definition,
    })
}

fn reverse_value(parent: u64, name: &str) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + name.len());
    v.extend_from_slice(&parent.to_le_bytes());
    v.extend_from_slice(name.as_bytes());
    v
}

fn decode_reverse(v: &[u8]) -> Option<(u64, String)> {
    Some((le(v.get(..8)?)?, String::from_utf8(v[8..].to_vec()).ok()?))
}

/// The entries of a tree that `create` writes, in key order.
pub(crate) type TreeEntries = Vec<(Vec<u8>, Vec<u8>)>;

/// The catalog entries and the trees that `create` writes into `data-1`
/// (TS-17 Creation): the catalog tree with the default schema and default
/// graph, owned by `owner`, and the default graph's two lookup-index
/// definitions, ONLINE ([`DEFAULT_LOOKUP_IDS`]); the empty statistics
/// tree; the default graph's empty node, edge and adjacency trees; and the
/// empty trees whose identifiers format version 2 fixes: the garbage tree,
/// the default graph's degree tree and its two lookup-index trees
/// ([`GARBAGE_TREE`], [`DEFAULT_DEGREE_TREE`], [`DEFAULT_LOOKUP_TREES`]).
/// Tree `i` of the result is tree `i + 1`.
///
/// # Errors
///
/// [`Error::InvalidArgument`] for an empty owner or one longer than
/// [`MAX_OWNER`] bytes.
pub(crate) fn bootstrap(owner: &str) -> Result<Vec<(Keys, TreeEntries)>> {
    if owner.is_empty() || owner.len() > MAX_OWNER {
        return Err(Error::InvalidArgument(
            "the owner principal is empty or longer than 1 024 bytes",
        ));
    }
    let [nodes, edges, adj] = DEFAULT_GRAPH_TREES;
    let objects = [
        Object {
            id: DEFAULT_SCHEMA_ID,
            parent: ROOT,
            name: DEFAULT_SCHEMA.into(),
            kind: Kind::Schema,
            owner: owner.into(),
            definition: Definition::None,
        },
        Object {
            id: DEFAULT_GRAPH_ID,
            parent: DEFAULT_SCHEMA_ID,
            name: DEFAULT_GRAPH.into(),
            kind: Kind::Graph,
            owner: owner.into(),
            definition: Definition::Graph(GraphDef {
                nodes,
                edges,
                adj,
                graph_type: 0,
                degree: DEFAULT_DEGREE_TREE,
            }),
        },
    ];
    let mut entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    for o in &objects {
        entries.push((name_key(o.parent, &o.name), encode_object(o)));
        entries.push((reverse_key(o.id).to_vec(), reverse_value(o.parent, &o.name)));
    }
    for d in
        crate::index::default_lookups(DEFAULT_GRAPH_ID, DEFAULT_LOOKUP_IDS, DEFAULT_LOOKUP_TREES)
    {
        entries.push((crate::index::schema_key(d.graph, d.id).to_vec(), d.encode()));
    }
    entries.sort();
    Ok(vec![
        (Keys::Prefix, entries),
        (Keys::Prefix, Vec::new()),
        (Keys::Prefix, Vec::new()),
        (Keys::Prefix, Vec::new()),
        (Keys::Fields, Vec::new()),
        // Format version 2: trees 6 to 9.
        (Keys::Prefix, Vec::new()),
        (Keys::Prefix, Vec::new()),
        (Keys::Prefix, Vec::new()),
        (Keys::Prefix, Vec::new()),
    ])
}

/// [`bootstrap`] as the trees [`crate::storage::datafile::Datafile::create`]
/// takes.
pub(crate) fn bootstrap_trees(trees: &[(Keys, TreeEntries)]) -> Vec<Bootstrap<'_>> {
    trees
        .iter()
        .map(|(keys, entries)| Bootstrap {
            keys: *keys,
            entries,
        })
        .collect()
}

/// The ids `create` writes to `CONTROL`: the next catalog-object
/// identifier above the default schema and graph (TS-05 Create).
pub(crate) fn created_ids() -> Ids {
    Ids {
        next_element_id: 0,
        next_catalog_id: FIRST_OBJECT_ID,
        next_token_id: 0,
    }
}

// ---------------------------------------------------------------------------
// Tokens.

/// The kind of a token (TS-17 Token tables).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum TokenKind {
    /// A node label.
    Label = 0,
    /// An edge type.
    EdgeType = 1,
    /// A property key.
    PropertyKey = 2,
}

impl TokenKind {
    fn from_byte(b: u8) -> Option<TokenKind> {
        Some(match b {
            0 => TokenKind::Label,
            1 => TokenKind::EdgeType,
            2 => TokenKind::PropertyKey,
            _ => return None,
        })
    }
}

/// The key of the name entry of the token `(kind, name)`.
fn token_key(kind: TokenKind, name: &str) -> Vec<u8> {
    let mut k = vec![TOKEN, kind as u8];
    if name.len() <= WHOLE_TOKEN {
        k.extend_from_slice(name.as_bytes());
    } else {
        k.extend_from_slice(&name.as_bytes()[..CUT]);
        k.push(0);
        k.extend_from_slice(&name_hash(name));
    }
    k
}

/// The token entries of `(kind, name)` with identifier `id`: the name
/// entry and the identifier entry.
fn token_entries(kind: TokenKind, name: &str, id: u64) -> [(Vec<u8>, Vec<u8>); 2] {
    let k = token_key(kind, name);
    let mut r = vec![TOKEN_ID];
    r.extend_from_slice(&id.to_be_bytes());
    let mut v = vec![kind as u8];
    v.extend_from_slice(name.as_bytes());
    [(k, id.to_le_bytes().to_vec()), (r, v)]
}

#[derive(Debug, Default)]
struct TokenMaps {
    ids: HashMap<(TokenKind, String), u64>,
    names: HashMap<u64, (TokenKind, Arc<str>)>,
}

/// The committed tokens of a database and the latch that creates them
/// (TS-17 Tokens). The map is filled at open and by each creation, after
/// its commit is durable.
#[derive(Debug, Default)]
pub(crate) struct Tokens {
    maps: RwLock<TokenMaps>,
    latch: Mutex<()>,
}

impl Tokens {
    /// The identifier of `(kind, name)`, if the token exists.
    pub(crate) fn get(&self, kind: TokenKind, name: &str) -> Option<u64> {
        self.maps
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .ids
            .get(&(kind, name.to_owned()))
            .copied()
    }

    /// The kind of token `id`, if it exists.
    pub(crate) fn kind(&self, id: u64) -> Option<TokenKind> {
        self.maps
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .names
            .get(&id)
            .map(|(k, _)| *k)
    }

    /// The kind and name of token `id`, if it exists.
    pub(crate) fn name(&self, id: u64) -> Option<(TokenKind, String)> {
        self.maps
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .names
            .get(&id)
            .map(|(k, n)| (*k, n.to_string()))
    }

    /// The name of token `id`, if it exists, without a copy: what reads one
    /// name per property of each row shares it (rmp #518).
    pub(crate) fn shared(&self, id: u64) -> Option<Arc<str>> {
        self.maps
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .names
            .get(&id)
            .map(|(_, n)| n.clone())
    }

    fn insert(&self, kind: TokenKind, name: &str, id: u64) {
        let mut m = self.maps.write().unwrap_or_else(PoisonError::into_inner);
        m.ids.insert((kind, name.to_owned()), id);
        m.names.insert(id, (kind, Arc::from(name)));
    }

    /// The identifier of `(kind, name)`, created if missing: under the
    /// latch, the name is looked up again, then `create` draws an
    /// identifier and makes its entries durable, then the map takes it.
    /// Two callers that need the same name get the same identifier
    /// (TS-17).
    ///
    /// # Errors
    ///
    /// Errors of `create`, with the map unchanged.
    pub(crate) fn get_or_create(
        &self,
        kind: TokenKind,
        name: &str,
        create: impl FnOnce() -> Result<u64>,
    ) -> Result<u64> {
        if let Some(id) = self.get(kind, name) {
            return Ok(id);
        }
        // A panic in `create` leaves no half-made token: the map changes
        // only after it returns.
        let _latch = self.latch.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(id) = self.get(kind, name) {
            return Ok(id);
        }
        let id = create()?;
        self.insert(kind, name, id);
        Ok(id)
    }

    /// Creates the missing names of `names` together, under the latch as
    /// [`Tokens::get_or_create`] does: `create` gets them, each once and in
    /// the order given, makes their entries durable and returns their
    /// identifiers, then the maps take them. It is not called when none is
    /// missing.
    ///
    /// # Errors
    ///
    /// Errors of `create`, with the maps unchanged.
    pub(crate) fn create_missing(
        &self,
        names: &[(TokenKind, String)],
        create: impl FnOnce(&[&(TokenKind, String)]) -> Result<Vec<u64>>,
    ) -> Result<()> {
        let _latch = self.latch.lock().unwrap_or_else(PoisonError::into_inner);
        let mut seen = HashSet::new();
        let missing: Vec<&(TokenKind, String)> = names
            .iter()
            .filter(|n| self.get(n.0, &n.1).is_none() && seen.insert(*n))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let ids = create(&missing)?;
        for ((kind, name), id) in missing.into_iter().zip(ids) {
            self.insert(*kind, name, id);
        }
        Ok(())
    }

    /// Every token, sorted by identifier.
    /// The number of committed tokens: tokens are only added, so an
    /// unchanged count is an unchanged set (the plan cache, rmp #220).
    pub(crate) fn len(&self) -> usize {
        self.maps
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .names
            .len()
    }

    pub(crate) fn all(&self) -> Vec<(u64, TokenKind, String)> {
        let m = self.maps.read().unwrap_or_else(PoisonError::into_inner);
        let mut v: Vec<_> = m
            .names
            .iter()
            .map(|(id, (k, n))| (*id, *k, n.to_string()))
            .collect();
        v.sort();
        v
    }
}

// ---------------------------------------------------------------------------
// Memory charges (TS-08 Caches, design D13).

/// Bytes charged for one token besides its name, which both maps hold:
/// the two `HashMap` buckets of 40 bytes each with their control bytes, at
/// the lowest load after a table doubles (7/16), and the old and the new
/// table of one map while it grows. `catalog::tests` measures the heap of
/// [`Tokens`] against this charge.
pub(crate) const TOKEN_ENTRY: u64 = 256;
/// Bytes charged for one catalog object besides its name, owner and graph
/// type bytes: an `Object` and its key (128 bytes) in a `BTreeMap` leaf of
/// 11 slots at its lowest fill of 5 entries, with the inner nodes.
pub(crate) const OBJECT_ENTRY: u64 = 384;
/// Bytes charged for one index or constraint definition besides its
/// property list, on the same rule as [`OBJECT_ENTRY`].
pub(crate) const DEF_ENTRY: u64 = 256;
/// Bytes charged once for the maps themselves: the first node of each
/// `BTreeMap` (objects, definitions, the statistics counts and their saved
/// copy) and the empty token tables.
pub(crate) const CHARGE_BASE: u64 = 4096;

/// The bytes charged for token `name` (both maps hold the name).
pub(crate) fn token_bytes(name: &str) -> u64 {
    TOKEN_ENTRY + 2 * name.len() as u64
}

/// The bytes charged for object `o`.
pub(crate) fn object_bytes(o: &Object) -> u64 {
    let def = match &o.definition {
        Definition::GraphType(b) => b.len() as u64,
        Definition::None | Definition::Graph(_) => 0,
    };
    OBJECT_ENTRY + o.name.len() as u64 + o.owner.len() as u64 + def
}

/// The bytes charged for definition `d`.
pub(crate) fn def_bytes(d: &SchemaDef) -> u64 {
    DEF_ENTRY + 8 * d.props.len() as u64
}

/// The memory the resident catalog structures are charged: the catalog
/// cache, the definitions, the token maps and the statistics map (TS-08
/// Caches, design D13).
///
/// Every change that can grow them first reserves an upper bound of its
/// growth from the pool ([`crate::storage::pool::Pool::reserve`], which
/// evicts pages first), where a refusal can still fail the operation with
/// nothing changed: a token's creation before its commit, a commit's
/// effects before its pages change ([`Effects::of`]), a statistics save
/// before its batch and a distinct-key recount before it is recorded.
/// After the change, [`Charged::settle`] adds that grant to the held
/// reservation, adds the change's exact bytes to the footprint and gives
/// back what the reservation holds beyond it. Open charges the loaded
/// structures once ([`open`]). DataFusion resizes a consumer's reservation
/// the same way, growing it fallibly before the memory is used and
/// shrinking it after (`MemoryReservation::try_grow`, `shrink`, R-DF @
/// `7a36ea4` `datafusion/execution/src/memory_pool/mod.rs:404, 471`);
/// DuckDB reserves non-buffer memory from its buffer pool, evicting first
/// (R-DUCK @ `7d751a9` `src/storage/standard_buffer_manager.cpp:136-147`).
/// PostgreSQL keeps its catalog caches in their own memory context
/// (`CacheMemoryContext`, R-PG @ `71e406c`
/// `src/backend/utils/cache/catcache.c:726-737`), which counts them
/// (`MemoryContextMemAllocated`, `src/backend/utils/mmgr/mcxt.c:815`) but
/// caps nothing.
#[derive(Debug, Default)]
pub(crate) struct Charged {
    state: Mutex<ChargeState>,
}

#[derive(Debug, Default)]
struct ChargeState {
    /// The reservation held for the structures.
    held: Option<Reservation>,
    /// The bytes the structures are charged now.
    footprint: u64,
}

impl Charged {
    /// Replaces the charge with `held`, which covers the whole footprint
    /// (open, after loading).
    fn set(&self, held: Reservation) {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        s.footprint = held.bytes();
        s.held = Some(held);
    }

    /// Records a change of `delta` bytes, for which `grant`, an upper bound
    /// of its growth, was reserved before the change; gives back what the
    /// held reservation then exceeds the footprint by.
    pub(crate) fn settle(&self, grant: Option<Reservation>, delta: i64) {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match (&mut s.held, grant) {
            (Some(h), Some(g)) => h.absorb(g),
            (held @ None, g) => *held = g,
            (Some(_), None) => {}
        }
        s.footprint = s.footprint.saturating_add_signed(delta);
        let held = s.held.as_ref().map_or(0, Reservation::bytes);
        debug_assert!(
            held >= s.footprint,
            "catalog footprint {} above its charge {held}",
            s.footprint
        );
        let footprint = s.footprint;
        if let Some(h) = &mut s.held
            && h.bytes() > footprint
        {
            h.shrink(h.bytes() - footprint);
        }
    }

    /// The bytes charged now (tests).
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> u64 {
        let s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        debug_assert_eq!(s.held.as_ref().map_or(0, Reservation::bytes), s.footprint);
        s.footprint
    }
}

// ---------------------------------------------------------------------------
// The catalog state of an open database.

/// The catalog state of one open database, in [`Core`].
#[derive(Debug, Default)]
pub(crate) struct Catalog {
    /// The committed tokens.
    pub(crate) tokens: Tokens,
    /// The latest committed objects by identifier (the catalog cache),
    /// changed under the commit latch.
    objects: Mutex<BTreeMap<u64, Object>>,
    /// The statistics (TS-17), changed under the commit latch.
    pub(crate) stats: Mutex<stats::Stats>,
    /// The latest committed index and constraint definitions by
    /// identifier (TS-18 step 2 reads them under the commit latch).
    schema: Mutex<BTreeMap<u64, SchemaDef>>,
    /// The trees fast initial loads installed in this open.
    pub(crate) loaded: Loaded,
    /// The memory charged for the tokens, the cache, the definitions and
    /// the statistics.
    pub(crate) charge: Charged,
    /// The commit timestamp of the latest commit that wrote the catalog
    /// tree, set before the commit's batch is applied
    /// ([`Catalog::note_change`]; the plan cache, rmp #220).
    changed: crate::sync::atomic::AtomicU64,
}

/// The trees fast initial loads installed in this open, each with the
/// commit timestamp of its install (TS-26 step 6, Catalog version).
///
/// Built entries carry stamp 0, which every snapshot sees, so a snapshot
/// older than the install would read the loaded graph. The install commit
/// writes a new version of the graph's catalog entry; a snapshot that reads
/// the older version reads the graph as empty, its exact state at that
/// snapshot: the graph was empty and had no writer since the load began.
/// That older version is the one every snapshot below the install
/// timestamp reads, so the rule is kept here by tree, in memory: after a
/// reopen no snapshot is older than any install. PostgreSQL documents the
/// defect this avoids: `COPY FREEZE` "violates the normal rules of MVCC
/// visibility" (R-PG @ `1b5dd3a` `doc/src/sgml/ref/copy.sgml:275-278`).
#[derive(Debug, Default)]
pub(crate) struct Loaded {
    /// The highest install timestamp: a snapshot at or above it hides
    /// nothing, without taking the lock.
    max: crate::sync::atomic::AtomicU64,
    trees: Mutex<HashMap<u64, u64>>,
}

impl Loaded {
    /// Records `trees` as installed at `ts`, under the commit latch and
    /// before the install's batch changes any page, so that no snapshot
    /// older than `ts` can read a page the batch changes (rmp #58 FINDING
    /// 450). PostgreSQL likewise makes the hiding rule of a new index part
    /// of the same catalog change that makes it usable: `indcheckxmin` is
    /// set in the tuple that marks the index valid (R-PG @ `1b5dd3a`
    /// `src/backend/catalog/index.c:3237-3268`), and the planner skips the
    /// index for older snapshots (`src/backend/optimizer/util/plancat.c:260-267`).
    /// Returns the previous marks, for [`Loaded::restore`] if the batch is
    /// undone.
    pub(crate) fn mark(&self, trees: &[u64], ts: u64) -> Vec<(u64, Option<u64>)> {
        if trees.is_empty() {
            return Vec::new();
        }
        let mut t = self.trees.lock().unwrap_or_else(PoisonError::into_inner);
        let prev = trees.iter().map(|&id| (id, t.insert(id, ts))).collect();
        self.max
            .fetch_max(ts, crate::sync::atomic::Ordering::SeqCst);
        prev
    }

    /// Puts back the marks [`Loaded::mark`] replaced: the install's batch
    /// was undone. The highest timestamp stays: it only selects the slow
    /// path of [`Loaded::hides`].
    pub(crate) fn restore(&self, prev: Vec<(u64, Option<u64>)>) {
        let mut t = self.trees.lock().unwrap_or_else(PoisonError::into_inner);
        for (id, old) in prev {
            match old {
                Some(ts) => t.insert(id, ts),
                None => t.remove(&id),
            };
        }
    }

    /// Whether a snapshot `snapshot` reads tree `id` empty: a load
    /// installed it at a later timestamp.
    pub(crate) fn hides(&self, id: u64, snapshot: u64) -> bool {
        // SeqCst pairs with `mark`: a snapshot drawn after an install's
        // publication is at or above its timestamp anyway.
        if snapshot >= self.max.load(crate::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        self.trees
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .is_some_and(|&ts| snapshot < ts)
    }
}

impl Catalog {
    /// The catalog cache: the latest committed objects (TS-18 step 2 reads
    /// it under the commit latch).
    pub(crate) fn objects(&self) -> MutexGuard<'_, BTreeMap<u64, Object>> {
        self.objects.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The latest committed index and constraint definitions, locked.
    pub(crate) fn schema(&self) -> MutexGuard<'_, BTreeMap<u64, SchemaDef>> {
        self.schema.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The statistics, locked.
    /// The commit timestamp of the latest commit that wrote the catalog
    /// tree in this open, 0 for none.
    pub(crate) fn changed(&self) -> u64 {
        // SeqCst: ordered with the publication of commit timestamps, so a
        // transaction whose snapshot sees a catalog commit reads its
        // timestamp here (`Catalog::note_change`).
        self.changed.load(crate::sync::atomic::Ordering::SeqCst)
    }

    /// Notes a commit at `ts` that writes the catalog tree, before its
    /// batch is applied and its timestamp published: a transaction whose
    /// snapshot will see it reads `ts` or a later value from
    /// [`Catalog::changed`]. A commit that then fails leaves the value
    /// raised, which only makes cached plans unusable.
    pub(crate) fn note_change(&self, ts: u64) {
        self.changed
            .fetch_max(ts, crate::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn stats(&self) -> MutexGuard<'_, stats::Stats> {
        self.stats.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The bytes the resident structures are charged, computed from all of
    /// them ([`Charged`]).
    pub(crate) fn footprint(&self) -> u64 {
        let tokens: u64 = {
            let m = self
                .tokens
                .maps
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            m.names.values().map(|(_, n)| token_bytes(n)).sum()
        };
        let objects: u64 = self.objects().values().map(object_bytes).sum();
        let defs: u64 = self.schema().values().map(def_bytes).sum();
        let stats = self.stats().entries() as u64 * stats::STAT_ENTRY;
        CHARGE_BASE + tokens + objects + defs + stats
    }
}

/// The catalog tree's handle.
///
/// # Errors
///
/// [`Error::Corruption`] if the directory does not list it.
pub(crate) fn catalog_tree(store: &Store<'_>) -> Result<Tree> {
    store
        .tree(CATALOG_TREE)?
        .ok_or_else(|| Error::Corruption("the catalog tree is missing".into()))
}

/// The latest committed objects and the latest committed index and
/// constraint definitions in catalog tree `tree`, by identifier; `None` if
/// an entry is malformed.
///
/// # Errors
///
/// Storage errors.
fn definitions(store: &Store<'_>, tree: Tree) -> Result<Option<(Objects, SchemaDefs)>> {
    let (mut objects, mut schema) = (BTreeMap::new(), BTreeMap::new());
    let mut bad = false;
    store.scan_prefix_stamped(tree, &[NAME], |k, v, st| {
        if st.deleted == 0 {
            match decode_object(k, v) {
                // Two live names never have one identifier.
                Some(o) => bad |= objects.insert(o.id, o).is_some(),
                None => bad = true,
            }
        }
        true
    })?;
    store.scan_prefix_stamped(tree, &[SCHEMA], |k, v, st| {
        if st.deleted == 0 {
            match SchemaDef::decode(k, v) {
                Some(d) => {
                    schema.insert(d.id, d);
                }
                None => bad = true,
            }
        }
        true
    })?;
    Ok((!bad).then_some((objects, schema)))
}

/// Checks the live objects of the catalog tree `tree` against each other
/// (rmp #490): each has one reverse entry, which holds its parent and name,
/// and each reverse entry is that of an object; its identifier is below
/// `next`, the identifier counter; its parent exists and may hold it
/// ([`parent_allowed`]); and a graph's type is a graph type.
///
/// # Errors
///
/// Storage errors.
fn check_objects(
    store: &Store<'_>,
    tree: Tree,
    objects: &Objects,
    next: u64,
    push: &mut dyn FnMut(String),
) -> Result<()> {
    let mut found = 0;
    store.scan_prefix_stamped(tree, &[REVERSE], |k, v, st| {
        if st.deleted != 0 {
            return true;
        }
        let id = k[1..].try_into().ok().map(u64::from_be_bytes);
        match (id.and_then(|id| objects.get(&id)), decode_reverse(v)) {
            (Some(o), Some((parent, name))) => {
                found += 1;
                if (o.parent, &o.name) != (parent, &name) {
                    push(format!(
                        "catalog object {}: its name entry says {:?} in {}, its reverse entry {name:?} in {parent}",
                        o.id, o.name, o.parent
                    ));
                }
            }
            (o, _) => {
                found += usize::from(o.is_some());
                push(format!("catalog: the reverse entry {id:?} names no object"));
            }
        }
        true
    })?;
    if found != objects.len() {
        push(format!(
            "catalog: {} objects have {found} reverse entries",
            objects.len()
        ));
    }
    for o in objects.values() {
        if o.id == ROOT || o.id >= next {
            push(format!(
                "catalog object {} is not below the next identifier {next}",
                o.id
            ));
        }
        let parent = objects.get(&o.parent).map(|p| p.kind);
        if (o.parent != ROOT && parent.is_none()) || !parent_allowed(o.kind, parent) {
            push(format!(
                "catalog object {}: a {:?} cannot lie in {} ({parent:?})",
                o.id, o.kind, o.parent
            ));
        }
        if let Definition::Graph(g) = &o.definition
            && g.graph_type != 0
            && objects.get(&g.graph_type).map(|t| t.kind) != Some(Kind::GraphType)
        {
            push(format!(
                "graph {}: its graph type {} is not one",
                o.id, g.graph_type
            ));
        }
    }
    Ok(())
}

/// Checks the index and constraint definitions against the objects, the
/// tokens and each other (rmp #490): the identifier of each is below
/// `next` and that of no object; its graph exists; its label or edge type
/// and its property keys have names of their kind; and a constraint of
/// uniqueness and the index it owns name each other and cover the same
/// properties, while no other definition names one.
fn check_definitions(
    core: &Core,
    objects: &Objects,
    schema: &SchemaDefs,
    next: u64,
    push: &mut dyn FnMut(String),
) {
    use crate::index::{Entity, SchemaKind};
    for d in schema.values() {
        let mut bad = |what: String| push(format!("definition {}: {what}", d.id));
        if d.id == ROOT || d.id >= next || objects.contains_key(&d.id) {
            bad(format!(
                "its identifier is that of an object or not below {next}"
            ));
        }
        if objects.get(&d.graph).map(|g| g.kind) != Some(Kind::Graph) {
            bad(format!("its graph {} is not one", d.graph));
        }
        let token = match d.entity {
            Entity::Node => TokenKind::Label,
            Entity::Edge => TokenKind::EdgeType,
        };
        // A lookup index has no token and no property.
        let own = (d.kind != SchemaKind::Lookup).then_some((d.token, token));
        let props = d.props.iter().map(|&p| (p, TokenKind::PropertyKey));
        for (t, kind) in own.into_iter().chain(props) {
            let found = core.catalog.tokens.kind(t);
            if found != Some(kind) {
                bad(format!("{kind:?} {t} names {found:?}"));
            }
        }
        let pair = schema.get(&d.link);
        let agrees = match pair {
            None => d.link == 0 && !d.kind.owns_index(),
            Some(o) => {
                o.link == d.id
                    && d.kind.owns_index() != o.kind.owns_index()
                    && (d.kind == SchemaKind::Range || o.kind == SchemaKind::Range)
                    && (d.graph, d.entity, d.token, &d.props)
                        == (o.graph, o.entity, o.token, &o.props)
            }
        };
        if !agrees {
            bad(format!(
                "its link {} is not to its constraint or index",
                d.link
            ));
        }
    }
}

/// Checks the two entries of each token against each other (rmp #490) and
/// its identifier against `next`, the identifier counter. The entries are
/// compared in the tree, not with the token map, which a creation fills
/// after its commit ([`Tokens`]).
///
/// # Errors
///
/// Storage errors.
fn check_tokens(
    store: &Store<'_>,
    tree: Tree,
    next: u64,
    push: &mut dyn FnMut(String),
) -> Result<()> {
    let mut err = None;
    let (mut other, mut long) = (Vec::new(), Vec::new());
    for prefix in [TOKEN, TOKEN_ID] {
        store.scan_prefix(tree, &[prefix], |k, v| {
            // The kind and name, and the identifier, of either entry. A cut
            // key has the length below, which a whole name can have too: the
            // name of the identifier entry tells.
            let (mut name, id) = if prefix == TOKEN {
                (&k[1..], le(v))
            } else {
                (v, k[1..].try_into().ok().map(u64::from_be_bytes))
            };
            if prefix == TOKEN
                && k.len() == 2 + CUT + 17
                && let Some(id) = id
            {
                let mut key = vec![TOKEN_ID];
                key.extend_from_slice(&id.to_be_bytes());
                match store.get(tree, &key, &mut long) {
                    Ok(true) if long.len() > 1 + WHOLE_TOKEN => name = &long,
                    Ok(_) => {}
                    Err(e) => {
                        err = Some(e);
                        return false;
                    }
                }
            }
            let entries = id
                .zip(name.first().copied().and_then(TokenKind::from_byte))
                .zip(name.get(1..).and_then(|n| std::str::from_utf8(n).ok()))
                .map(|((id, kind), n)| (id, token_entries(kind, n, id)));
            let Some((id, [by_name, by_id])) = entries else {
                push(format!("catalog: malformed token entry {k:?}"));
                return true;
            };
            if id >= next {
                push(format!(
                    "token {id} is not below the next identifier {next}"
                ));
            }
            let ((key, want), own) = if prefix == TOKEN {
                (by_id, by_name.0)
            } else {
                (by_name, by_id.0)
            };
            if own != k {
                push(format!(
                    "catalog: the key of token {id} is not that of its name"
                ));
            }
            match store.get(tree, &key, &mut other) {
                Ok(true) if other == want => {}
                Ok(_) => push(format!(
                    "token {id}: its name entry and its identifier entry differ"
                )),
                Err(e) => {
                    err = Some(e);
                    return false;
                }
            }
            true
        })?;
    }
    err.map_or(Ok(()), Err)
}

/// Fills the cached objects and definitions from the catalog tree, as an
/// open does, after a test wrote below the transaction layer. Entries that
/// no open accepts leave the cache as it is.
///
/// # Errors
///
/// Storage errors.
#[cfg(test)]
pub(crate) fn reload(core: &Core) -> Result<()> {
    let store = core.store();
    if let Some((objects, schema)) = definitions(&store, catalog_tree(&store)?)? {
        *core.catalog.objects() = objects;
        *core.catalog.schema() = schema;
    }
    Ok(())
}

/// Objects by identifier.
type Objects = BTreeMap<u64, Object>;
/// Index and constraint definitions by identifier.
type SchemaDefs = BTreeMap<u64, SchemaDef>;

/// The catalog part of the integrity check (TS-12), under the commit
/// latch the caller holds, from the latest committed entries of the
/// catalog tree, not from the cache:
/// - the cache ([`Catalog::objects`], [`Catalog::schema`]) equals those
///   entries;
/// - each tree they name (a graph's node, edge, adjacency and degree
///   trees, an index's tree and side tree), the catalog tree, the
///   statistics tree and the garbage tree, which format version 2 fixes
///   without a catalog entry ([`GARBAGE_TREE`]), is a live tree of the
///   directory;
/// - each live tree of the directory is one of those, or one of `raw`,
///   the trees a test created outside the catalog
///   ([`Engine::create_trees`]), and belongs to one definition only;
/// - the entries agree with each other ([`check_objects`],
///   [`check_definitions`], [`check_tokens`]).
///
/// A definition whose tree is lost and a tree whose definition is lost are
/// both reported: the first as Neo4j's consistency checker reports a
/// constraint rule whose index rule is missing (R-NEO @ `54a7dcf`
/// `community/record-storage-engine/.../consistency/checker/SchemaChecker.java:248, 269`),
/// the second as [`crate::storage::check`] reports a page no tree uses.
/// Memory: one copy of the definitions, which the cache holds anyway, and
/// one identifier per live tree.
///
/// # Errors
///
/// Storage errors.
pub(crate) fn check(
    core: &Core,
    store: &Store<'_>,
    raw: &[u64],
    push: &mut dyn FnMut(String),
) -> Result<()> {
    use crate::storage::btree::{DIRECTORY, decode_directory_entry};
    let Some(tree) = store.tree(CATALOG_TREE)? else {
        push("the catalog tree is missing".into());
        return Ok(());
    };
    let Some((objects, schema)) = definitions(store, tree)? else {
        push("the catalog tree holds a malformed entry".into());
        return Ok(());
    };
    {
        let cache = core.catalog.objects();
        for id in cache
            .keys()
            .chain(objects.keys())
            .collect::<std::collections::BTreeSet<_>>()
        {
            if cache.get(id) != objects.get(id) {
                push(format!(
                    "catalog object {id}: the cache holds {:?}, the catalog tree {:?}",
                    cache.get(id),
                    objects.get(id)
                ));
            }
        }
        let cache = core.catalog.schema();
        for id in cache
            .keys()
            .chain(schema.keys())
            .collect::<std::collections::BTreeSet<_>>()
        {
            if cache.get(id) != schema.get(id) {
                push(format!(
                    "definition {id}: the cache holds {:?}, the catalog tree {:?}",
                    cache.get(id),
                    schema.get(id)
                ));
            }
        }
    }
    let ids = core.ids.current();
    check_objects(store, tree, &objects, ids.next_catalog_id, push)?;
    check_definitions(core, &objects, &schema, ids.next_catalog_id, push);
    check_tokens(store, tree, ids.next_token_id, push)?;
    let mut named: BTreeMap<u64, String> = BTreeMap::new();
    named.insert(CATALOG_TREE, "the catalog".into());
    named.insert(STATS_TREE, "the statistics".into());
    // Fixed by format version 2 with no catalog entry. The default graph's
    // degree tree and lookup-index trees are named by its definition and
    // theirs, like every graph's and index's trees, so a dropped one is no
    // longer expected.
    named.insert(GARBAGE_TREE, "the garbage tree".into());
    for o in objects.values() {
        if let Definition::Graph(g) = &o.definition {
            for t in [g.nodes, g.edges, g.adj, g.degree] {
                let owner = format!("graph {}", o.id);
                if let Some(other) = named.insert(t, owner) {
                    push(format!(
                        "graph {}: its tree {t} is also that of {other}",
                        o.id
                    ));
                }
            }
        }
    }
    for d in schema.values() {
        for t in [d.tree, d.side].into_iter().filter(|&t| t != 0) {
            if let Some(other) = named.insert(t, format!("definition {}", d.id)) {
                push(format!(
                    "definition {}: its tree {t} is also that of {other}",
                    d.id
                ));
            }
        }
    }
    let mut live = std::collections::BTreeSet::new();
    store.scan_prefix(DIRECTORY, b"", |k, v| {
        if let (Ok(id), Some((_, 0))) = (<[u8; 8]>::try_from(k), decode_directory_entry(v)) {
            live.insert(u64::from_be_bytes(id));
        }
        true
    })?;
    for (t, owner) in &named {
        if !live.contains(t) {
            push(format!("{owner}: its tree {t} is missing or dropped"));
        }
    }
    for t in live {
        if !named.contains_key(&t) && !raw.contains(&t) {
            push(format!("tree {t}: no catalog definition names it"));
        }
    }
    Ok(())
}

/// TS-13 step 7 for the catalog, at open, before any transaction: loads
/// the tokens and the catalog cache from the latest committed entries, and
/// the statistics from the statistics tree, to which it adds `replay`, the
/// `STATS_DELTA` records recovery collected (TS-17; no recount), having
/// compared it with `checkpoint`, the commit timestamp of `CONTROL`.
///
/// # Errors
///
/// [`Error::Corruption`] for a malformed entry, a missing tree, or a
/// statistics tree that contradicts `replay`; storage errors.
pub(crate) fn open(core: &Core, replay: stats::Replay, checkpoint: u64) -> Result<()> {
    let store = core.store();
    let tree = catalog_tree(&store)?;
    let defs = definitions(&store, tree)?;
    let mut bad = defs.is_none();
    store.scan_prefix(tree, &[TOKEN_ID], |k, v| {
        let id = k
            .get(1..9)
            .and_then(|b| b.try_into().ok())
            .map(u64::from_be_bytes);
        let kind = v.first().copied().and_then(TokenKind::from_byte);
        let name = v.get(1..).and_then(|n| String::from_utf8(n.to_vec()).ok());
        match (id, kind, name) {
            (Some(id), Some(kind), Some(name)) if k.len() == 9 => {
                core.catalog.tokens.insert(kind, &name, id);
            }
            _ => bad = true,
        }
        true
    })?;
    let (objects, schema) = match defs {
        Some(d) if !bad => d,
        _ => {
            return Err(core
                .health
                .fail(Error::Corruption("malformed catalog entry".into())));
        }
    };
    *core.catalog.objects() = objects;
    *core.catalog.schema() = schema;
    let mut st = stats::load(core)?;
    replay
        .apply(&mut st, checkpoint)
        .map_err(|e| core.health.fail(e))?;
    *core.catalog.stats() = st;
    // The loaded structures are charged once, all together; a refusal
    // fails the open (TS-08 Caches).
    let held = core.pool.reserve(core.catalog.footprint())?;
    core.catalog.charge.set(held);
    Ok(())
}

// ---------------------------------------------------------------------------
// Commit effects.

/// What a commit changes in the catalog cache and the statistics, read
/// under the commit latch from the transaction's write set and the
/// committed state before the commit's pages change (TS-16 step 6), and
/// published once they have changed.
#[derive(Debug, Default)]
pub(crate) struct Effects {
    /// Objects created, by identifier.
    created: Vec<Object>,
    /// Objects dropped, by identifier.
    dropped: Vec<u64>,
    /// The statistics changes.
    stats: stats::Delta,
    /// Graphs dropped: their statistics go.
    dropped_graphs: Vec<u64>,
    /// Index and constraint definitions created or changed.
    schema_put: Vec<SchemaDef>,
    /// Index and constraint definitions dropped: an index's statistics go.
    schema_dropped: Vec<u64>,
    /// The upper bound of the growth of the resident structures, reserved
    /// before any page changes ([`Charged`]).
    grant: Option<Reservation>,
    /// Whether the commit writes the catalog tree.
    catalog: bool,
}

impl Effects {
    /// The effects of `tx`'s commit.
    ///
    /// # Errors
    ///
    /// Storage errors reading the committed state.
    pub(crate) fn of(core: &Core, tx: &Transaction, derived: &stats::Delta) -> Result<Effects> {
        let mut e = Effects::default();
        let mut c = tx.writes.cursor(CATALOG_TREE, &[], &core.pool)?;
        while let Some((_, key, value)) = c.next()? {
            e.catalog = true;
            match (key.first(), value) {
                (Some(&NAME), Some(v)) => {
                    let o = decode_object(key, v).ok_or(Error::InvalidArgument(
                        "a malformed catalog entry in a write set",
                    ))?;
                    e.created.push(o);
                }
                (Some(&REVERSE), None) => {
                    if let Some(id) = key.get(1..9).and_then(|b| b.try_into().ok()) {
                        e.dropped.push(u64::from_be_bytes(id));
                    }
                }
                (Some(&SCHEMA), Some(v)) => {
                    let d = SchemaDef::decode(key, v).ok_or(Error::InvalidArgument(
                        "a malformed index definition in a write set",
                    ))?;
                    e.schema_put.push(d);
                }
                (Some(&SCHEMA), None) => {
                    if let Some(id) = key.get(9..17).and_then(|b| b.try_into().ok()) {
                        e.schema_dropped.push(u64::from_be_bytes(id));
                    }
                }
                _ => {}
            }
        }
        e.stats.merge(derived);
        e.stats.merge(&tx.schema_stats);
        e.dropped_graphs.clone_from(&tx.dropped_graphs);
        // Each created object and definition may be new, and each changed
        // statistic may be a new entry (TS-08 Caches).
        let growth = e.created.iter().map(object_bytes).sum::<u64>()
            + e.schema_put.iter().map(def_bytes).sum::<u64>()
            + e.stats.len() as u64 * stats::STAT_ENTRY;
        e.grant = (growth > 0)
            .then(|| core.pool.reserve(growth))
            .transpose()?;
        Ok(e)
    }

    /// Whether the commit writes the catalog tree
    /// ([`Catalog::note_change`]).
    pub(crate) fn writes_catalog(&self) -> bool {
        self.catalog
    }

    /// The item bodies of the `STATS_DELTA` records that log the
    /// statistics changes of the commit ([`stats::records`]).
    pub(crate) fn stats_records(&self) -> Vec<Vec<u8>> {
        stats::records(&self.stats, &self.dropped_graphs, &self.schema_dropped)
    }

    /// Applies the effects to the catalog cache and the statistics, and
    /// settles their charge ([`Charged`]).
    pub(crate) fn publish(self, core: &Core) {
        let mut delta: i64 = 0;
        let bytes = |b: u64| i64::try_from(b).unwrap_or(i64::MAX);
        {
            let mut objects = core.catalog.objects();
            for id in &self.dropped {
                if let Some(o) = objects.remove(id) {
                    delta -= bytes(object_bytes(&o));
                }
            }
            for o in self.created {
                delta += bytes(object_bytes(&o));
                if let Some(old) = objects.insert(o.id, o) {
                    delta -= bytes(object_bytes(&old));
                }
            }
        }
        {
            let mut schema = core.catalog.schema();
            for id in &self.schema_dropped {
                if let Some(d) = schema.remove(id) {
                    delta -= bytes(def_bytes(&d));
                }
            }
            for d in self.schema_put {
                delta += bytes(def_bytes(&d));
                if let Some(old) = schema.insert(d.id, d) {
                    delta -= bytes(def_bytes(&old));
                }
            }
        }
        let mut st = core.catalog.stats();
        let before = st.entries();
        st.apply(&self.stats);
        for g in &self.dropped_graphs {
            st.remove_graph(*g);
        }
        for i in &self.schema_dropped {
            st.remove_index(*i);
        }
        delta += stats::entries_delta(before, st.entries());
        drop(st);
        core.catalog.charge.settle(self.grant, delta);
    }
}

// ---------------------------------------------------------------------------
// The crate-internal catalog API, for tests until Sprint 3.

impl Engine {
    /// The identifier of the token `(kind, name)`, created at once if
    /// missing, in an inner commit of its own (TS-17 Tokens). The token
    /// stays whatever happens to the transaction that needed it.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a name longer than [`MAX_NAME`] bytes, or
    /// for a new one that is not [`valid_name`]; errors of
    /// [`Engine::commit`].
    pub(crate) fn token(&self, kind: TokenKind, name: &str) -> Result<u64> {
        if !valid_name(name) {
            // A database written before rmp #445 may hold such a token.
            return self.token_id(kind, name).ok_or(Error::InvalidArgument(
                "a label, edge type or property name that is empty or holds U+0000",
            ));
        }
        self.create_token(kind, name)
    }

    /// [`Engine::token`] without the check of the name.
    pub(crate) fn create_token(&self, kind: TokenKind, name: &str) -> Result<u64> {
        if name.len() > MAX_NAME {
            return Err(Error::InvalidArgument(
                "a token name longer than 65 532 bytes",
            ));
        }
        let core = self.core();
        // The token's charge, reserved before it is created (TS-08 Caches).
        let mut grant = None;
        let id = core.catalog.tokens.get_or_create(kind, name, || {
            grant = Some(core.pool.reserve(token_bytes(name))?);
            let id = core.ids.token()?;
            let tree = catalog_tree(&self.store())?;
            let entries = token_entries(kind, name, id);
            if name.len() > WHOLE_TOKEN && self.store().get(tree, &entries[0].0, &mut Vec::new())? {
                return Err(Error::InvalidArgument(
                    "a long token name with the key of another one",
                ));
            }
            let batch: Vec<Write<'_>> = entries
                .iter()
                .map(|(k, v)| Write {
                    tree,
                    key: k,
                    value: Some(v),
                    stamp: 0,
                })
                .collect();
            self.commit(&batch, core.ids.current())?;
            Ok(id)
        })?;
        if grant.is_some() {
            core.catalog
                .charge
                .settle(grant, i64::try_from(token_bytes(name)).unwrap_or(i64::MAX));
        }
        Ok(id)
    }

    /// Creates the tokens of `names` that do not exist, in the order given,
    /// at most [`TOKEN_BATCH`] names and [`TOKEN_BATCH_BYTES`] bytes of
    /// names per inner commit instead of one commit per name (TS-17 Tokens;
    /// rmp #400). A name that no new token can have is left out:
    /// [`Engine::token`] refuses it.
    ///
    /// # Errors
    ///
    /// Errors of [`Engine::commit`]; the tokens of the commits before it
    /// stay.
    pub(crate) fn create_tokens(&self, names: &[(TokenKind, String)]) -> Result<()> {
        let core = self.core();
        let mut rest = names;
        while !rest.is_empty() {
            let mut bytes = 0;
            let n = rest
                .iter()
                .take(TOKEN_BATCH)
                .take_while(|(_, name)| {
                    bytes += name.len();
                    bytes <= TOKEN_BATCH_BYTES
                })
                .count()
                .max(1);
            let (now, later) = rest.split_at(n);
            rest = later;
            let mut now = now.to_vec();
            // A longer name is created by itself, which looks at its key.
            for (kind, name) in now.extract_if(.., |(_, name)| name.len() > WHOLE_TOKEN) {
                if name.len() <= MAX_NAME && valid_name(&name) {
                    self.create_token(kind, &name)?;
                }
            }
            now.retain(|(_, name)| valid_name(name));
            // The tokens' charge, reserved before they are created (TS-08
            // Caches).
            let mut grant = None;
            let mut charge = 0;
            core.catalog.tokens.create_missing(&now, |missing| {
                charge = missing.iter().map(|(_, name)| token_bytes(name)).sum();
                grant = Some(core.pool.reserve(charge)?);
                let tree = catalog_tree(&self.store())?;
                let mut ids = Vec::with_capacity(missing.len());
                let mut entries = Vec::with_capacity(2 * missing.len());
                for (kind, name) in missing {
                    let id = core.ids.token()?;
                    ids.push(id);
                    entries.extend(token_entries(*kind, name, id));
                }
                let batch: Vec<Write<'_>> = entries
                    .iter()
                    .map(|(k, v)| Write {
                        tree,
                        key: k,
                        value: Some(v),
                        stamp: 0,
                    })
                    .collect();
                self.commit(&batch, core.ids.current())?;
                Ok(ids)
            })?;
            if grant.is_some() {
                core.catalog
                    .charge
                    .settle(grant, i64::try_from(charge).unwrap_or(i64::MAX));
            }
        }
        Ok(())
    }

    /// The identifier of the token `(kind, name)`, if it exists.
    pub(crate) fn token_id(&self, kind: TokenKind, name: &str) -> Option<u64> {
        self.core().catalog.tokens.get(kind, name)
    }

    /// The kind and name of token `id`, if it exists.
    pub(crate) fn token_name(&self, id: u64) -> Option<(TokenKind, String)> {
        self.core().catalog.tokens.name(id)
    }

    /// The name of token `id`, if it exists, shared with the catalog.
    pub(crate) fn shared_name(&self, id: u64) -> Option<Arc<str>> {
        self.core().catalog.tokens.shared(id)
    }
}

/// The parent kinds an object of `kind` may lie in (FR-CAT-001): the root
/// or a directory for directories and schemas, a schema for graphs and
/// graph types.
pub(crate) fn parent_allowed(kind: Kind, parent: Option<Kind>) -> bool {
    match kind {
        Kind::Directory | Kind::Schema => matches!(parent, None | Some(Kind::Directory)),
        Kind::Graph | Kind::GraphType => parent == Some(Kind::Schema),
    }
}

impl Transaction {
    fn catalog_tree(&mut self) -> Result<Tree> {
        self.tree(CATALOG_TREE)
    }

    /// The object named `name` in `parent`, as the snapshot sees it with
    /// this transaction's changes.
    ///
    /// # Errors
    ///
    /// Errors of [`Transaction::get`]; [`Error::Corruption`] for a
    /// malformed entry.
    pub(crate) fn lookup(&mut self, parent: u64, name: &str) -> Result<Option<Object>> {
        let t = self.catalog_tree()?;
        let key = name_key(parent, name);
        match self.get(t, &key)? {
            None => Ok(None),
            // A cut key can be that of another name.
            Some(v) => decode_object(&key, &v)
                .map(|o| (o.name == name).then_some(o))
                .ok_or_else(|| Error::Corruption("malformed catalog name entry".into())),
        }
    }

    /// Object `id`, as the snapshot sees it with this transaction's
    /// changes.
    ///
    /// # Errors
    ///
    /// As [`Transaction::lookup`].
    pub(crate) fn object(&mut self, id: u64) -> Result<Option<Object>> {
        let t = self.catalog_tree()?;
        let Some(v) = self.get(t, &reverse_key(id))? else {
            return Ok(None);
        };
        let (parent, name) = decode_reverse(&v)
            .ok_or_else(|| Error::Corruption("malformed catalog reverse entry".into()))?;
        self.lookup(parent, &name)
    }

    /// The children of `parent`, in name order.
    ///
    /// # Errors
    ///
    /// As [`Transaction::lookup`].
    pub(crate) fn children(&mut self, parent: u64) -> Result<Vec<Object>> {
        let t = self.catalog_tree()?;
        let mut out = Vec::new();
        let mut bad = false;
        self.scan_prefix(t, &children_prefix(parent), |k, v| {
            match decode_object(k, v) {
                Some(o) => out.push(o),
                None => bad = true,
            }
            true
        })?;
        if bad {
            return Err(Error::Corruption("malformed catalog name entry".into()));
        }
        // Their keys have this order, except those of cut names.
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// The path of object `id`: the names from the root down, resolved
    /// through the reverse entries.
    ///
    /// # Errors
    ///
    /// As [`Transaction::lookup`].
    pub(crate) fn path(&mut self, id: u64) -> Result<Option<Vec<String>>> {
        let t = self.catalog_tree()?;
        let mut names = Vec::new();
        let mut at = id;
        while at != ROOT {
            let Some(v) = self.get(t, &reverse_key(at))? else {
                return Ok(None);
            };
            let (parent, name) = decode_reverse(&v)
                .ok_or_else(|| Error::Corruption("malformed catalog reverse entry".into()))?;
            names.push(name);
            if names.len() > 1 << 20 {
                return Err(Error::Corruption("a cycle of catalog parents".into()));
            }
            at = parent;
        }
        names.reverse();
        Ok(Some(names))
    }

    /// The identifiers of every graph the snapshot sees, ascending.
    ///
    /// # Errors
    ///
    /// As [`Transaction::lookup`].
    pub(crate) fn graph_ids(&mut self) -> Result<Vec<u64>> {
        let t = self.catalog_tree()?;
        let mut ids = Vec::new();
        self.scan_prefix(t, &[REVERSE], |k, _| {
            if let Some(id) = k.get(1..9).and_then(|b| b.try_into().ok()) {
                ids.push(u64::from_be_bytes(id));
            }
            true
        })?;
        let mut graphs = Vec::new();
        for id in ids {
            if self.object(id)?.is_some_and(|o| o.kind == Kind::Graph) {
                graphs.push(id);
            }
        }
        Ok(graphs)
    }

    /// The object at `path`, names from the root down.
    ///
    /// # Errors
    ///
    /// As [`Transaction::lookup`].
    pub(crate) fn resolve(&mut self, path: &[&str]) -> Result<Option<Object>> {
        let mut parent = ROOT;
        let mut found = None;
        for name in path {
            let Some(o) = self.lookup(parent, name)? else {
                return Ok(None);
            };
            parent = o.id;
            found = Some(o);
        }
        Ok(found)
    }

    /// Creates the object `name` of `kind` in `parent`, owned by `owner`.
    fn create_object(
        &mut self,
        parent: u64,
        name: &str,
        kind: Kind,
        owner: &str,
        definition: impl FnOnce(&mut Self) -> Result<Definition>,
    ) -> Result<u64> {
        self.check_active()?;
        if !name_fits(kind, name) {
            return Err(Error::InvalidArgument(
                "a catalog name is empty or longer than 65 532 bytes",
            ));
        }
        // Objects are addressed, and named to the authoriser, by their
        // paths: with a `/` in a name, two objects could have one path.
        if name.contains('/') {
            return Err(Error::InvalidArgument(
                "a catalog name holds a `/`, which separates the names of a path",
            ));
        }
        if owner.is_empty() || owner.len() > MAX_OWNER {
            return Err(Error::InvalidArgument(
                "the owner principal is empty or longer than 1 024 bytes",
            ));
        }
        let t = self.catalog_tree()?;
        // The parent: it exists, may hold this kind, and stays until this
        // transaction ends (its name's S lock).
        let parent_kind = if parent == ROOT {
            None
        } else {
            let Some(p) = self.object(parent)? else {
                return Err(Error::NotFound(Missing::ParentObject));
            };
            self.lock_key(t, &name_key(p.parent, &p.name), Mode::S)?;
            Some(p.kind)
        };
        if !parent_allowed(kind, parent_kind) {
            return Err(Error::InvalidArgument(
                "a catalog object of this kind cannot lie in that parent",
            ));
        }
        let key = name_key(parent, name);
        self.lock_key(t, &key, Mode::X)?;
        if self.get(t, &key)?.is_some() {
            return Err(Error::CatalogObjectExists);
        }
        let definition = definition(self)?;
        let id = match self.engine().core().ids.catalog() {
            Ok(id) => id,
            Err(e) => return Err(self.abort_with(e)),
        };
        let o = Object {
            id,
            parent,
            name: name.into(),
            kind,
            owner: owner.into(),
            definition,
        };
        self.put(t, &key, &encode_object(&o))?;
        self.put(t, &reverse_key(id), &reverse_value(parent, name))?;
        Ok(id)
    }

    /// Creates the directory `name` in the root or directory `parent`
    /// (FR-CAT-005: through the Rust API only), owned by `owner`.
    ///
    /// # Errors
    ///
    /// [`Error::CatalogObjectExists`]; [`Error::NotFound`] for a missing
    /// parent; [`Error::InvalidArgument`] for a parent of the wrong kind,
    /// an empty name, one with U+0000 or over [`MAX_NAME`] bytes, or an owner as
    /// [`bootstrap`] refuses; [`Error::Serialization`] when a concurrent
    /// transaction committed the name, or dropped the parent, after the
    /// snapshot; the errors of [`Transaction::put`].
    pub(crate) fn create_directory(&mut self, parent: u64, name: &str, owner: &str) -> Result<u64> {
        no_nul(name)?;
        self.create_object(parent, name, Kind::Directory, owner, |_| {
            Ok(Definition::None)
        })
    }

    /// Creates the schema `name` in the root or directory `parent`, owned
    /// by `owner`.
    ///
    /// # Errors
    ///
    /// As [`Transaction::create_directory`].
    pub(crate) fn create_schema(&mut self, parent: u64, name: &str, owner: &str) -> Result<u64> {
        no_nul(name)?;
        self.create_object(parent, name, Kind::Schema, owner, |_| Ok(Definition::None))
    }

    /// Creates the graph type `name` in schema `schema`, owned by `owner`,
    /// defined by `definition`, which is stored unchanged and never
    /// changed.
    ///
    /// # Errors
    ///
    /// As [`Transaction::create_directory`].
    pub(crate) fn create_graph_type(
        &mut self,
        schema: u64,
        name: &str,
        owner: &str,
        definition: &[u8],
    ) -> Result<u64> {
        no_nul(name)?;
        self.create_object(schema, name, Kind::GraphType, owner, |_| {
            Ok(Definition::GraphType(definition.to_vec()))
        })
    }

    /// Creates the graph `name` in schema `schema`, owned by `owner`, of
    /// graph type `graph_type` (none: an open graph), with its node, edge
    /// and adjacency trees and its node-label and edge-type lookup
    /// indexes, ONLINE with empty trees, created by the same commit (TS-17
    /// Graphs, TS-18 Default lookup indexes).
    ///
    /// # Errors
    ///
    /// As [`Transaction::create_directory`]; [`Error::NotFound`] for a
    /// graph type that the snapshot does not see;
    /// [`Error::Serialization`] when a concurrent transaction dropped the
    /// graph type after the snapshot.
    pub(crate) fn create_graph(
        &mut self,
        schema: u64,
        name: &str,
        owner: &str,
        graph_type: Option<u64>,
    ) -> Result<u64> {
        no_nul(name)?;
        self.create_object(schema, name, Kind::Graph, owner, |tx| {
            if let Some(gt) = graph_type {
                tx.lock_graph_type(gt)?;
            }
            tx.create_graph_trees(graph_type.unwrap_or(0))
        })
        .and_then(|id| {
            self.create_default_lookups(id)?;
            Ok(id)
        })
    }

    /// Takes the S lock on graph type `id`, which then stays until this
    /// transaction ends (module documentation, Graph types in use).
    fn lock_graph_type(&mut self, id: u64) -> Result<()> {
        match self.object(id)? {
            Some(o) if o.kind == Kind::GraphType => {
                let t = self.catalog_tree()?;
                self.lock_key(t, &name_key(o.parent, &o.name), Mode::S)
            }
            _ => Err(Error::NotFound(Missing::GraphType)),
        }
    }

    /// The definition of a graph of graph type `graph_type` (0 for none)
    /// with new, empty node, edge, adjacency and degree trees.
    fn create_graph_trees(&mut self, graph_type: u64) -> Result<Definition> {
        let nodes = self.create_tree(Keys::Prefix)?.id();
        let edges = self.create_tree(Keys::Prefix)?.id();
        let adj = self.create_tree(Keys::Fields)?.id();
        let degree = self.create_tree(Keys::Prefix)?.id();
        Ok(Definition::Graph(GraphDef {
            nodes,
            edges,
            adj,
            graph_type,
            degree,
        }))
    }

    /// Gives the empty graph `graph` the graph type `graph_type` and new
    /// trees; its identifier, name, owner and definitions stay. A graph's
    /// type otherwise never changes: this is the drop and creation of the
    /// graph in one step, for a database import, whose target keeps the
    /// identifier of the default graph that sessions take as their home
    /// (TS-26 Database-scope import). The old trees are dropped, so that a
    /// concurrent writer that read the graph without its type fails, as it
    /// does when the graph is dropped ([`Transaction::drop_tree`]).
    ///
    /// The caller has checked that the graph is empty.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] for a graph or graph type that the snapshot does
    /// not see; the errors of [`Transaction::put`] and
    /// [`Transaction::drop_tree`].
    pub(crate) fn retype_empty_graph(&mut self, graph: u64, graph_type: u64) -> Result<()> {
        self.check_active()?;
        let Some(mut o) = self.object(graph)? else {
            return Err(Error::NotFound(Missing::Graph));
        };
        let Definition::Graph(old) = o.definition else {
            return Err(Error::NotFound(Missing::Graph));
        };
        let t = self.catalog_tree()?;
        let key = name_key(o.parent, &o.name);
        self.lock_key(t, &key, Mode::X)?;
        self.lock_graph_type(graph_type)?;
        for id in [old.nodes, old.edges, old.adj, old.degree] {
            let tree = self.tree(id)?;
            self.drop_tree(tree)?;
        }
        self.graphs.retain(|g: &Graph| g.id != graph);
        o.definition = self.create_graph_trees(graph_type)?;
        self.put(t, &key, &encode_object(&o))
    }

    /// Writes the node-label and edge-type lookup index definitions of
    /// graph `graph`, which this transaction creates, ONLINE with trees it
    /// creates (TS-18 Default lookup indexes).
    fn create_default_lookups(&mut self, graph: u64) -> Result<()> {
        let mut ids = [0u64; 2];
        let mut trees = [0u64; 2];
        for i in 0..2 {
            ids[i] = match self.engine().core().ids.catalog() {
                Ok(id) => id,
                Err(e) => return Err(self.abort_with(e)),
            };
            trees[i] = self.create_tree(Keys::Prefix)?.id();
        }
        let t = self.catalog_tree()?;
        for d in crate::index::default_lookups(graph, ids, trees) {
            self.put(t, &crate::index::schema_key(graph, d.id), &d.encode())?;
        }
        Ok(())
    }

    /// Drops the object `name` of `parent`: its entries get a delete stamp,
    /// and a graph's trees are dropped with it, so garbage collection frees
    /// them once no older snapshot remains (TS-17 Dropping a graph). A
    /// directory or schema must have no child, and a graph type no graph
    /// that uses it. Returns whether the object existed.
    ///
    /// # Errors
    ///
    /// [`Error::NotEmpty`] for a directory or schema with a child;
    /// [`Error::GraphTypeInUse`] for a graph type that a graph uses;
    /// [`Error::Serialization`] when a concurrent transaction committed a
    /// change of the name, or a child of the object or a graph of the
    /// graph type that is not dropped, after the snapshot;
    /// the errors of [`Transaction::lock_resource`],
    /// [`Transaction::delete`] and
    /// [`Transaction::drop_tree`].
    pub(crate) fn drop_object(&mut self, parent: u64, name: &str) -> Result<bool> {
        self.check_active()?;
        let t = self.catalog_tree()?;
        let key = name_key(parent, name);
        self.lock_key(t, &key, Mode::X)?;
        let Some(o) = self.lookup(parent, name)? else {
            return Ok(false);
        };
        match o.kind {
            Kind::Directory | Kind::Schema => {
                if !self.children(o.id)?.is_empty() {
                    return Err(Error::NotEmpty);
                }
                // Creators of children hold the S lock on this name until
                // they end, so the children created are final; a child
                // created after the snapshot fails this transaction unless
                // its drop committed (`none_created_later`).
                self.none_created_later(t, &children_prefix(o.id), |_, _| true)?;
            }
            Kind::Graph => {
                // Its indexes and constraints go with it (FR-IDX-003).
                self.drop_graph_schema(o.id)?;
                if let Definition::Graph(g) = o.definition {
                    for id in [g.nodes, g.edges, g.adj, g.degree] {
                        let tree = self.tree(id)?;
                        self.drop_tree(tree)?;
                    }
                    self.graphs.retain(|gr: &Graph| gr.id != o.id);
                    self.dropped_graphs.push(o.id);
                }
            }
            Kind::GraphType => self.graph_type_unused(t, o.id)?,
        }
        self.delete(t, &key)?;
        self.delete(t, &reverse_key(o.id))?;
        Ok(true)
    }

    /// Gives the object `name` of `parent` the name `new`, which must be free;
    /// its identifier and its definition stay. For an object that this
    /// transaction created, such as a graph that replaces the one it was
    /// copied from.
    ///
    /// # Errors
    ///
    /// [`Error::CatalogObjectExists`]; [`Error::NotFound`] without the
    /// object; the errors of [`Transaction::put`].
    pub(crate) fn rename_object(&mut self, parent: u64, name: &str, new: &str) -> Result<()> {
        self.check_active()?;
        let t = self.catalog_tree()?;
        let (from, to) = (name_key(parent, name), name_key(parent, new));
        self.lock_key(t, &from, Mode::X)?;
        self.lock_key(t, &to, Mode::X)?;
        if self.get(t, &to)?.is_some() {
            return Err(Error::CatalogObjectExists);
        }
        let Some(mut o) = self.lookup(parent, name)? else {
            return Err(Error::NotFound(Missing::ParentObject));
        };
        o.name = new.into();
        self.delete(t, &from)?;
        self.put(t, &to, &encode_object(&o))?;
        self.put(t, &reverse_key(o.id), &reverse_value(parent, new))
    }

    /// Fails unless no graph uses graph type `id`: none the snapshot sees
    /// with this transaction's changes ([`Error::GraphTypeInUse`]), and,
    /// with the X lock on the graph type's name held, none in the latest
    /// committed state committed after the snapshot
    /// ([`Error::Serialization`]; module documentation).
    fn graph_type_unused(&mut self, t: Tree, id: u64) -> Result<()> {
        let uses = |k: &[u8], v: &[u8]| {
            matches!(decode_object(k, v), Some(Object {
                definition: Definition::Graph(GraphDef { graph_type, .. }),
                ..
            }) if graph_type == id)
        };
        let mut used = false;
        self.scan_prefix(t, &[NAME], |k, v| {
            used = uses(k, v);
            !used
        })?;
        if used {
            return Err(Error::GraphTypeInUse);
        }
        self.none_created_later(t, &[NAME], uses)
    }

    /// Fails the transaction with [`Error::Serialization`] if the latest
    /// committed state holds an entry under `prefix` that `matches`
    /// selects and that was created after the snapshot, unless its drop
    /// has committed. The scan reads without the commit latch and can see
    /// a drop half applied, which may still be undone (TS-16 step 6). So
    /// for each such entry it takes the S lock on its key, which waits for
    /// any dropper of that name to end, and reads the entry again: still
    /// delete-stamped (or gone), its creation and drop both follow the
    /// snapshot and a serial order exists. The caller holds a lock that
    /// excludes new matching creations (module documentation), so no
    /// matching entry appears meanwhile.
    fn none_created_later(
        &mut self,
        t: Tree,
        prefix: &[u8],
        matches: impl Fn(&[u8], &[u8]) -> bool,
    ) -> Result<()> {
        let snapshot = self.snapshot();
        let mut later = Vec::new();
        let r = self
            .engine()
            .store()
            .scan_prefix_stamped(t, prefix, |k, v, st| {
                if st.created > snapshot && matches(k, v) {
                    later.push(k.to_vec());
                }
                true
            });
        if let Err(e) = r {
            return Err(self.abort_with(e));
        }
        for key in later {
            self.lock_resource(
                Resource::Key {
                    tree: t.id(),
                    key: key.as_slice().into(),
                },
                Mode::S,
            )?;
            let mut v = Vec::new();
            let st = match self.engine().store().get_stamped(t, &key, &mut v) {
                Ok(st) => st,
                Err(e) => return Err(self.abort_with(e)),
            };
            // A name dropped and created again after the snapshot is a new
            // entry: it fails only if it matches too.
            if st.is_some_and(|st| st.deleted == 0) && matches(&key, &v) {
                return Err(self.abort_with(Error::Serialization));
            }
        }
        Ok(())
    }

    /// The identifier of the token `(kind, name)`, created if missing
    /// ([`Engine::token`]): its own commit, which stays whether this
    /// transaction commits or aborts.
    ///
    /// # Errors
    ///
    /// As [`Engine::token`].
    pub(crate) fn token(&mut self, kind: TokenKind, name: &str) -> Result<u64> {
        self.check_active()?;
        self.engine().token(kind, name)
    }
}
