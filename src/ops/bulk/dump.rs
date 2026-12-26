//! The native dump (TS-26 Export layouts, native dump; rmp #57).
//!
//! **Layout.** All integers little-endian.
//!
//! | Part | Bytes |
//! |---|---|
//! | header | magic `LPGDUMP\0` (8), dump format version (4), scope (1: 0 database, 1 graph), crate format version (4, TS-28), CRC-32C of the 17 bytes before it (4) |
//! | block | kind (1), payload length (4), payload, CRC-32C of kind, length and payload (4) |
//! | trailer | a block of kind 0xFF: blocks of each kind (4 × 8), nodes (8), edges (8) |
//!
//! Blocks come in this order: one catalog block (tokens, and for the
//! database scope the catalog objects), node blocks, edge blocks, one
//! definitions block (index and constraint definitions), then the
//! trailer; nothing follows it. A node or edge block starts with the
//! dump's identifier of its graph (varint; 0 in a graph-scope dump) and
//! holds records of one graph, each the element's identifier and, for an
//! edge, its source, target and type token, whose bit 63 is set for an
//! undirected edge ([`UNDIRECTED`], crate format version 5), then the TS-21 record
//! encoding of its labels and properties (`src/types/record.rs`), with the
//! dump's own token identifiers, which the catalog block names.
//!
//! A dump that fails a length, order or CRC-32C check fails the import
//! whatever the invalid-record option ([`verify`] runs before any write;
//! rmp #55 DECISION 412). The checks follow the backup `MANIFEST` (own
//! code, `src/ops/backup.rs:132-160`); the order follows Turso's `.dump`,
//! which writes each table's definition and rows, then the indexes and the
//! other schema objects (R-TURSO @ `be5bab8` `cli/app.rs:1847-1874`, MIT,
//! studied only).

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};

use super::files::{ITEM, RecordMemory};
use super::model::{EdgeIn, Invalid, NodeIn, Pos, Sink, Source, give};
use super::{SkippedDefinition, invalid_input, type_specs};
use crate::api::{ConstraintKind, IndexKind};
use crate::catalog::{Kind, MAX_NAME, ROOT, TokenKind, parent_allowed};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::index::{Entity, SchemaDef, SchemaKind, schema_key};
use crate::query::graph_type::GraphType;
use crate::storage::StorageFile;
use crate::storage::btree::node::put_varint;
use crate::storage::engine::FORMAT_VERSION;
use crate::storage::graph::UNDIRECTED;
use crate::storage::memory::Reservation;
use crate::storage::pool::Pool;
use crate::sync::Arc;
use crate::types::value_type::ValueType;

/// The magic number of a dump.
pub(crate) const MAGIC: [u8; 8] = *b"LPGDUMP\0";
/// The dump format version.
pub(crate) const VERSION: u32 = 1;
/// Bytes of the header.
pub(crate) const HEADER: usize = 21;

const CATALOG: u8 = 1;
const NODES: u8 = 2;
const EDGES: u8 = 3;
const DEFINITIONS: u8 = 4;
const TRAILER: u8 = 0xFF;

/// The payload size at which a node or edge block is closed.
const BLOCK_TARGET: usize = 64 << 10;

/// Memory of a token of the catalog block besides its name: its entries in
/// the token list, in the maps by identifier and by name, and in the list
/// of the names to create.
const TOKEN_MEMORY: u64 = 256;

/// Memory of a catalog object besides its name and definition: its entry
/// in the object list, in the maps of [`Dump::check_catalog`] and in those
/// of the import.
const OBJECT_MEMORY: u64 = 512;

/// Memory of an index or constraint definition besides its property keys:
/// its entries in the definition list and in the maps by identifier.
const DEFINITION_MEMORY: u64 = 256;

/// The least bytes a definition takes in its block: its identifiers, its
/// length and the fields every definition has ([`SchemaDef::encode`]).
const DEFINITION_BYTES: usize = 47;

/// Memory of a graph type while it is checked ([`is_graph_type`]), for each
/// byte of its definition: a member of a union takes 1 byte there and,
/// here, an entry of a vector that doubles as it grows and its copy in the
/// union's normal form.
const GRAPH_TYPE_MEMORY: u64 = 256;

/// Memory of an authorisation request besides its path.
const REQUEST_MEMORY: u64 = 320;

/// Copies of a record's bytes that exist at once besides its block, at
/// most: its decoded strings, and the record encoded again in a buffer that
/// doubles as it grows.
const RECORD_COPIES: u64 = 4;

/// Memory of a label or property of a record besides its name and value:
/// its entries in the vectors and sets it passes through.
const TOKEN_USE: u64 = 512;

/// The longest record whose memory stays below
/// [`super::files::RECORD_FREE`] whatever it holds: each byte can name a
/// label with a name of [`SMALL_NAME`] bytes, or be an item. A longer one, or one
/// of a dump with a longer name, is walked first ([`Dump::record_memory`]).
const SMALL_RECORD: usize = 512;
const SMALL_NAME: usize = 1014;

/// What a dump covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Database,
    Graph,
}

/// A catalog object of a database dump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DumpObject {
    pub(crate) id: u64,
    pub(crate) parent: u64,
    pub(crate) kind: Kind,
    pub(crate) name: String,
    /// A graph's graph type (0 for none).
    pub(crate) graph_type: u64,
    /// A graph type's definition bytes.
    pub(crate) definition: Vec<u8>,
}

/// The catalog block: tokens and objects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DumpCatalog {
    pub(crate) tokens: Vec<(u64, TokenKind, String)>,
    pub(crate) objects: Vec<DumpObject>,
}

fn kind_byte(k: Kind) -> u8 {
    k as u8
}

fn kind_of(b: u8) -> Option<Kind> {
    Some(match b {
        1 => Kind::Directory,
        2 => Kind::Schema,
        3 => Kind::GraphType,
        4 => Kind::Graph,
        _ => return None,
    })
}

fn token_kind_of(b: u8) -> Option<TokenKind> {
    Some(match b {
        0 => TokenKind::Label,
        1 => TokenKind::EdgeType,
        2 => TokenKind::PropertyKey,
        _ => return None,
    })
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

impl DumpCatalog {
    fn encode(&self) -> Vec<u8> {
        let mut b = Vec::new();
        put_varint(&mut b, self.tokens.len() as u64);
        for (id, kind, name) in &self.tokens {
            put_varint(&mut b, *id);
            b.push(*kind as u8);
            put_bytes(&mut b, name.as_bytes());
        }
        put_varint(&mut b, self.objects.len() as u64);
        for o in &self.objects {
            put_varint(&mut b, o.id);
            put_varint(&mut b, o.parent);
            b.push(kind_byte(o.kind));
            put_bytes(&mut b, o.name.as_bytes());
            put_varint(&mut b, o.graph_type);
            put_bytes(&mut b, &o.definition);
        }
        b
    }

    /// The memory a catalog block takes, read without building it: decoded,
    /// with the maps built from it. `None` if it is malformed.
    fn memory(b: &[u8]) -> Option<u64> {
        let mut r = Cursor { b, at: 0 };
        let mut m = 0;
        for _ in 0..r.varint()? {
            r.varint()?;
            r.byte()?;
            // The name in the token list and among the names to create.
            m += TOKEN_MEMORY + 2 * r.bytes()?.len() as u64;
        }
        // Graph types are checked one at a time.
        let mut checked = 0;
        for _ in 0..r.varint()? {
            r.varint()?;
            r.varint()?;
            r.byte()?;
            m += OBJECT_MEMORY + r.bytes()?.len() as u64;
            r.varint()?;
            let definition = r.bytes()?.len() as u64;
            m += definition;
            checked = checked.max(GRAPH_TYPE_MEMORY * definition);
        }
        Some(m + checked)
    }

    /// Decodes a block that [`DumpCatalog::memory`] accepted, so that its
    /// counts are those of its entries.
    fn decode(b: &[u8]) -> Option<DumpCatalog> {
        let mut r = Cursor { b, at: 0 };
        let mut c = DumpCatalog::default();
        let n = r.varint()?;
        c.tokens.reserve_exact(usize::try_from(n).ok()?);
        for _ in 0..n {
            let id = r.varint()?;
            let kind = token_kind_of(r.byte()?)?;
            c.tokens.push((id, kind, r.string()?));
        }
        let n = r.varint()?;
        c.objects.reserve_exact(usize::try_from(n).ok()?);
        for _ in 0..n {
            c.objects.push(DumpObject {
                id: r.varint()?,
                parent: r.varint()?,
                kind: kind_of(r.byte()?)?,
                name: r.string()?,
                graph_type: r.varint()?,
                definition: r.bytes()?.to_vec(),
            });
        }
        r.done().then_some(c)
    }
}

/// A reader of the varint fields of a payload.
struct Cursor<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn byte(&mut self) -> Option<u8> {
        let v = *self.b.get(self.at)?;
        self.at += 1;
        Some(v)
    }

    fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..63).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7F) << shift;
            if b < 0x80 {
                return Some(v);
            }
        }
        // The tenth byte holds the highest bit alone: any other bit would be
        // lost, and the identifier would be that of another element (rmp
        // #459).
        let b = self.byte()?;
        (b <= 1).then(|| v | u64::from(b) << 63)
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.varint()?).ok()?;
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }

    fn string(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }

    fn done(&self) -> bool {
        self.at == self.b.len()
    }
}

/// Writes a dump in the layout of the module documentation.
pub(crate) struct DumpWriter<'w> {
    out: &'w mut dyn Write,
    /// Blocks of each kind: catalog, nodes, edges, definitions.
    blocks: [u64; 4],
    nodes: u64,
    edges: u64,
    /// The open node or edge block: its kind, graph and payload.
    open: Option<(u8, u64)>,
    payload: Vec<u8>,
}

impl<'w> DumpWriter<'w> {
    /// Writes the header and the catalog block.
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub(crate) fn new(
        out: &'w mut dyn Write,
        scope: Scope,
        catalog: &DumpCatalog,
    ) -> io::Result<DumpWriter<'w>> {
        let mut h = Vec::with_capacity(HEADER);
        h.extend_from_slice(&MAGIC);
        h.extend_from_slice(&VERSION.to_le_bytes());
        h.push(match scope {
            Scope::Database => 0,
            Scope::Graph => 1,
        });
        h.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        let crc = crc32c::crc32c(&h);
        h.extend_from_slice(&crc.to_le_bytes());
        out.write_all(&h)?;
        let mut w = DumpWriter {
            out,
            blocks: [0; 4],
            nodes: 0,
            edges: 0,
            open: None,
            payload: Vec::new(),
        };
        w.block(CATALOG, &catalog.encode())?;
        Ok(w)
    }

    fn block(&mut self, kind: u8, payload: &[u8]) -> io::Result<()> {
        let len = u32::try_from(payload.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a dump block over 4 GiB"))?;
        let mut head = [0u8; 5];
        head[0] = kind;
        head[1..].copy_from_slice(&len.to_le_bytes());
        let crc = crc32c::crc32c_append(crc32c::crc32c(&head), payload);
        self.out.write_all(&head)?;
        self.out.write_all(payload)?;
        self.out.write_all(&crc.to_le_bytes())?;
        if (1..=4).contains(&kind) {
            self.blocks[usize::from(kind - 1)] += 1;
        }
        Ok(())
    }

    /// Closes the open node or edge block.
    fn close(&mut self) -> io::Result<()> {
        if let Some((kind, _)) = self.open.take() {
            let p = std::mem::take(&mut self.payload);
            self.block(kind, &p)?;
        }
        Ok(())
    }

    /// Opens a block of `kind` for `graph` unless one is open with room.
    fn room(&mut self, kind: u8, graph: u64) -> io::Result<()> {
        if self.open != Some((kind, graph)) || self.payload.len() >= BLOCK_TARGET {
            self.close()?;
            self.open = Some((kind, graph));
            put_varint(&mut self.payload, graph);
        }
        Ok(())
    }

    /// Adds node `id` of `graph` with its TS-21 record bytes. Every node
    /// comes before every edge.
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub(crate) fn node(&mut self, graph: u64, id: u64, record: &[u8]) -> io::Result<()> {
        self.room(NODES, graph)?;
        put_varint(&mut self.payload, id);
        put_bytes(&mut self.payload, record);
        self.nodes += 1;
        Ok(())
    }

    /// Adds edge `id` of `graph` from `src` to `dst` of type token `ty`,
    /// with the TS-21 record bytes of its properties.
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub(crate) fn edge(
        &mut self,
        graph: u64,
        id: u64,
        (src, dst, ty): (u64, u64, u64),
        record: &[u8],
    ) -> io::Result<()> {
        self.room(EDGES, graph)?;
        for v in [id, src, dst, ty] {
            put_varint(&mut self.payload, v);
        }
        put_bytes(&mut self.payload, record);
        self.edges += 1;
        Ok(())
    }

    /// Writes the definitions block and the trailer.
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub(crate) fn finish(mut self, defs: &[SchemaDef]) -> io::Result<()> {
        self.close()?;
        let mut p = Vec::new();
        put_varint(&mut p, defs.len() as u64);
        for d in defs {
            put_varint(&mut p, d.graph);
            put_varint(&mut p, d.id);
            put_bytes(&mut p, &d.encode());
        }
        self.block(DEFINITIONS, &p)?;
        let mut t = Vec::with_capacity(48);
        for n in self.blocks {
            t.extend_from_slice(&n.to_le_bytes());
        }
        t.extend_from_slice(&self.nodes.to_le_bytes());
        t.extend_from_slice(&self.edges.to_le_bytes());
        self.block(TRAILER, &t)
    }
}

/// A damaged dump: 22N05, whatever the invalid-record option (TS-26).
fn damaged(what: &str) -> Error {
    invalid_input(&format!("a damaged native dump: {what}"))
}

/// One block of a dump, read and checked.
pub(crate) struct Block {
    pub(crate) kind: u8,
    pub(crate) payload: Vec<u8>,
    /// Its ordinal in the dump, from 1.
    pub(crate) ordinal: u64,
    /// The payload's charge to the memory cap, released with the block.
    _charge: Option<Reservation>,
}

/// Node or edge blocks of one graph that follow each other in the file.
/// An export writes one run of each kind for each graph.
#[derive(Debug, Clone, Copy)]
struct Run {
    kind: u8,
    graph: u64,
    /// The offset and the ordinal of the first block.
    at: u64,
    ordinal: u64,
    blocks: u64,
}

/// A dump being read: its scope, catalog and definitions, read and
/// checked by [`verify`].
pub(crate) struct Dump<'f> {
    file: &'f dyn StorageFile,
    len: u64,
    pub(crate) scope: Scope,
    pub(crate) catalog: DumpCatalog,
    pub(crate) definitions: Vec<SchemaDef>,
    /// The ordinal of their block.
    definitions_at: u64,
    /// The places of the tokens in the catalog, by the dump's identifiers.
    tokens: HashMap<u64, usize>,
    /// Whether a token has a name longer than [`SMALL_NAME`].
    long_names: bool,
    /// Where the node and edge blocks are, sorted by kind, graph and offset:
    /// a graph is read without the blocks of the others (rmp #391).
    runs: Vec<Run>,
    /// Fails once the work that reads the dump is stopped; asked before each
    /// block.
    check: &'f dyn Fn() -> Result<(), Error>,
    /// The file name, for the report.
    name: Arc<str>,
    /// The pool the payloads are charged to; `None` for the fuzz target.
    pool: Option<&'f Pool>,
    /// The charge of the catalog, the definitions, the maps built from
    /// them, and the runs.
    _charge: Vec<Reservation>,
}

fn read_exact(file: &dyn StorageFile, buf: &mut [u8], at: u64) -> Result<(), Error> {
    let n = file.read_at(buf, at).map_err(super::files::io_error)?;
    if n < buf.len() {
        return Err(damaged("truncated"));
    }
    Ok(())
}

/// Reads the block at `*at` of a dump of `len` bytes and advances `*at`.
fn read_block(
    file: &dyn StorageFile,
    len: u64,
    at: &mut u64,
    ordinal: u64,
    pool: Option<&Pool>,
) -> Result<Block, Error> {
    let mut head = [0u8; 5];
    if len.saturating_sub(*at) < 9 {
        return Err(damaged("truncated before a block"));
    }
    read_exact(file, &mut head, *at)?;
    let n = u64::from(u32::from_le_bytes(head[1..].try_into().expect("4 bytes")));
    // The length is checked against the file before any buffer is made,
    // so a damaged length cannot ask for more memory than the file holds.
    if n > len - *at - 9 {
        return Err(damaged("a block longer than the file"));
    }
    // The payload is charged to the memory cap before it is made (rmp #57
    // FINDING 458): a block holds a whole record, which can be large, so
    // no small fixed maximum serves; the cap bounds it instead (51N72).
    let charge = match pool {
        Some(p) => Some(p.reserve(n)?),
        None => None,
    };
    let mut payload = vec![0u8; n as usize];
    read_exact(file, &mut payload, *at + 5)?;
    let mut crc = [0u8; 4];
    read_exact(file, &mut crc, *at + 5 + n)?;
    let want = crc32c::crc32c_append(crc32c::crc32c(&head), &payload);
    if u32::from_le_bytes(crc) != want {
        return Err(damaged("a block fails its CRC-32C"));
    }
    *at += 9 + n;
    Ok(Block {
        kind: head[0],
        payload,
        ordinal,
        _charge: charge,
    })
}

/// Reads and checks the whole dump in `file` (`name` for the report):
/// header, every block's length and CRC-32C, the block order, the trailer
/// and its counts, that nothing follows it, and that the catalog names each
/// token once and fits the scope. Returns the dump with its
/// catalog and definitions. Nothing is written before this succeeds, so a
/// damaged dump adds nothing (rmp #57 acceptance). `check` runs before each
/// block, here and when the dump's graphs are read, and ends the read when
/// it fails.
///
/// # Errors
///
/// 22N05 for a damaged dump or one of another dump or crate format
/// version; 51N72 when the memory cap cannot hold a block, or what the
/// catalog and the definitions are decoded into; 50N00 for an I/O failure.
pub(crate) fn verify<'f>(
    file: &'f dyn StorageFile,
    name: &str,
    pool: Option<&'f Pool>,
    check: &'f dyn Fn() -> Result<(), Error>,
) -> Result<Dump<'f>, Error> {
    let len = file.len().map_err(super::files::io_error)?;
    if len < HEADER as u64 {
        return Err(damaged("truncated header"));
    }
    let mut h = [0u8; HEADER];
    read_exact(file, &mut h, 0)?;
    let crc = u32::from_le_bytes(h[17..21].try_into().expect("4 bytes"));
    if h[..8] != MAGIC || crc != crc32c::crc32c(&h[..17]) {
        return Err(damaged("not a native dump, or a damaged header"));
    }
    let version = u32::from_le_bytes(h[8..12].try_into().expect("4 bytes"));
    let format = u32::from_le_bytes(h[13..17].try_into().expect("4 bytes"));
    // The records of format version 2 are readable: version 3 added a form
    // of a duration and kept the two before it (rmp #451), version 4
    // changed no record (rmp #489), and version 5 only added forms (rmp
    // #556).
    if version != VERSION || !(2..=FORMAT_VERSION).contains(&format) {
        return Err(damaged("another dump or crate format version"));
    }
    let scope = match h[12] {
        0 => Scope::Database,
        1 => Scope::Graph,
        _ => return Err(damaged("an unknown scope")),
    };
    let mut at = HEADER as u64;
    let mut ordinal = 0u64;
    let mut counts = [0u64; 4];
    let (mut nodes, mut edges) = (0u64, 0u64);
    let mut stage = 0u8; // the highest block kind read so far
    let mut catalog = None;
    // What stays while the dump is read, charged before it is decoded.
    let mut charge: Vec<Reservation> = Vec::new();
    let mut keep = |bytes: u64| -> Result<(), Error> {
        if let Some(p) = pool {
            charge.push(p.reserve(bytes)?);
        }
        Ok(())
    };
    let mut graphs: HashSet<u64> = HashSet::new();
    let mut definitions = None;
    let mut definitions_at = 0;
    let mut runs: Vec<Run> = Vec::new();
    loop {
        check()?;
        ordinal += 1;
        let start = at;
        let b = read_block(file, len, &mut at, ordinal, pool)?;
        match b.kind {
            CATALOG if stage == 0 => {
                keep(DumpCatalog::memory(&b.payload).ok_or_else(|| damaged("catalog"))?)?;
                let c: DumpCatalog =
                    DumpCatalog::decode(&b.payload).ok_or_else(|| damaged("catalog"))?;
                // Of two tokens of one identifier or name, the elements would
                // keep one (rmp #459).
                let ids: HashSet<u64> = c.tokens.iter().map(|t| t.0).collect();
                let names: HashSet<(TokenKind, &str)> =
                    c.tokens.iter().map(|(_, k, n)| (*k, n.as_str())).collect();
                if ids.len() != c.tokens.len() || names.len() != c.tokens.len() {
                    return Err(damaged("a token defined twice"));
                }
                drop(names);
                if scope == Scope::Graph && !c.objects.is_empty() {
                    return Err(damaged("a catalog object in the dump of a graph"));
                }
                graphs = match scope {
                    Scope::Graph => HashSet::from([0]),
                    Scope::Database => c
                        .objects
                        .iter()
                        .filter(|o| o.kind == Kind::Graph)
                        .map(|o| o.id)
                        .collect(),
                };
                catalog = Some(c);
            }
            NODES | EDGES if stage >= CATALOG && stage <= b.kind => {
                let mut c = Cursor {
                    b: &b.payload,
                    at: 0,
                };
                // A block of a graph outside the scope would never be read
                // (rmp #57 FINDING 459).
                let g = c.varint().ok_or_else(|| damaged("block graph"))?;
                if !graphs.contains(&g) {
                    return Err(damaged("a block of a graph outside the dump's scope"));
                }
                let n = count_records(&mut c, b.kind).ok_or_else(|| damaged("block records"))?;
                match runs.last_mut() {
                    Some(r) if (r.kind, r.graph) == (b.kind, g) => r.blocks += 1,
                    _ => {
                        if runs.len() == runs.capacity() {
                            // The charge of the shorter list stays, for the
                            // copy into the longer one.
                            let n = (2 * runs.len()).max(16);
                            keep((n * size_of::<Run>()) as u64)?;
                            runs.reserve_exact(n - runs.len());
                        }
                        runs.push(Run {
                            kind: b.kind,
                            graph: g,
                            at: start,
                            ordinal,
                            blocks: 1,
                        });
                    }
                }
                if b.kind == NODES {
                    nodes += n;
                } else {
                    edges += n;
                }
            }
            DEFINITIONS if (CATALOG..=EDGES).contains(&stage) => {
                // A property key takes 8 bytes there, at most 48 here: in
                // its vector and in the set of the tokens to create.
                let len = b.payload.len() as u64;
                keep(DEFINITION_MEMORY * (len / DEFINITION_BYTES as u64) + 6 * len)?;
                definitions_at = ordinal;
                definitions =
                    Some(decode_definitions(&b.payload).ok_or_else(|| damaged("definitions"))?);
            }
            TRAILER if stage == DEFINITIONS => {
                let t = &b.payload;
                if t.len() != 48 {
                    return Err(damaged("trailer"));
                }
                let u = |i: usize| u64::from_le_bytes(t[i * 8..i * 8 + 8].try_into().expect("8"));
                if (0..4).any(|i| u(i) != counts[i]) || u(4) != nodes || u(5) != edges {
                    return Err(damaged("the trailer's counts differ from the blocks"));
                }
                if at != len {
                    return Err(damaged("bytes after the trailer"));
                }
                break;
            }
            _ => return Err(damaged("a block out of order")),
        }
        counts[usize::from(b.kind - 1)] += 1;
        stage = b.kind;
    }
    runs.sort_unstable_by_key(|r| (r.kind, r.graph, r.at));
    let catalog = catalog.expect("checked by the order");
    let tokens = catalog
        .tokens
        .iter()
        .enumerate()
        .map(|(i, t)| (t.0, i))
        .collect();
    let long_names = catalog.tokens.iter().any(|t| t.2.len() > SMALL_NAME);
    Ok(Dump {
        file,
        len,
        scope,
        catalog,
        definitions: definitions.expect("checked by the order"),
        definitions_at,
        tokens,
        long_names,
        runs,
        check,
        name: Arc::from(name),
        pool,
        _charge: charge,
    })
}

/// Counts the records of a node or edge payload after its graph field;
/// `None` if one is malformed.
fn count_records(c: &mut Cursor<'_>, kind: u8) -> Option<u64> {
    let mut n = 0;
    while !c.done() {
        let fields = if kind == NODES { 1 } else { 4 };
        for _ in 0..fields {
            c.varint()?;
        }
        c.bytes()?;
        n += 1;
    }
    Some(n)
}

fn decode_definitions(b: &[u8]) -> Option<Vec<SchemaDef>> {
    let mut c = Cursor { b, at: 0 };
    let mut out = Vec::new();
    for _ in 0..c.varint()? {
        let graph = c.varint()?;
        let id = c.varint()?;
        out.push(SchemaDef::decode(&schema_key(graph, id), c.bytes()?)?);
    }
    c.done().then_some(out)
}

/// Why the definitions of a dump are refused.
const UNFIT: &str = "an index or constraint that does not fit the catalog";

/// Whether `b` is a graph type definition as the catalog holds it: it
/// decodes, is written as [`GraphType::encode`] writes it, and keeps the
/// rules of a graph type (`crate::query::graph_type`), which the binder
/// applies to a type written in GQL.
fn is_graph_type(b: &[u8]) -> bool {
    let Some(g) = GraphType::decode(b) else {
        return false;
    };
    let props_ok = |ps: &[(String, ValueType)]| {
        ps.is_sorted_by(|a, b| a.0 < b.0) && ps.iter().all(|(_, t)| t.is_property_type())
    };
    let mut labels = HashSet::new();
    let mut types = HashSet::new();
    g.encode() == b
        && g.nodes
            .iter()
            .all(|n| !n.labels.is_empty() && labels.insert(&n.labels) && props_ok(&n.props))
        && g.edges
            .iter()
            .all(|e| types.insert(&e.label) && props_ok(&e.props))
}

/// Whether the definitions `defs` fit the graphs of their dump, which
/// `is_graph` tells, and its tokens, whose kinds `token` gives: each has an
/// identifier of its own, lies on a graph of the dump and has the token and properties its kind takes, and
/// a constraint and the index it owns name each other.
fn definitions_fit(
    is_graph: impl Fn(u64) -> bool,
    token: impl Fn(u64) -> Option<TokenKind>,
    defs: &[SchemaDef],
) -> bool {
    let by_id: HashMap<u64, &SchemaDef> = defs.iter().map(|d| (d.id, d)).collect();
    let linked = |d: &SchemaDef| match by_id.get(&d.link) {
        None => d.link == 0 && !d.kind.owns_index(),
        Some(o) => {
            let kinds_ok = if d.kind.is_index() {
                d.kind == SchemaKind::Range && o.kind.owns_index()
            } else {
                d.kind.owns_index() && o.kind == SchemaKind::Range
            };
            kinds_ok
                && o.link == d.id
                && (d.graph, d.entity, d.token) == (o.graph, o.entity, o.token)
                && d.props == o.props
        }
    };
    by_id.len() == defs.len()
        && defs.iter().all(|d| {
            d.id != 0
                && linked(d)
                && is_graph(d.graph)
                && crate::index::fits(&d.kind, d.entity, d.token, &d.props, &token)
        })
}

/// The definitions of a graph-scope dump ([`Dump::skipped_definitions`]).
pub(crate) struct Skipped {
    pub(crate) all: Vec<(Pos, SkippedDefinition)>,
    _charge: Option<Reservation>,
}

/// An object of a checked catalog.
pub(crate) struct Placed<'d> {
    pub(crate) object: &'d DumpObject,
    /// Its absolute path (TS-17 catalog paths).
    pub(crate) path: String,
    /// The objects above it.
    depth: u64,
}

/// The objects of a checked catalog ([`Dump::check_catalog`]) with their
/// paths, each after its parent and, for a graph, its graph type; the
/// memory of the paths and of their copies in the authorisation requests
/// stays charged.
pub(crate) struct Placement<'d> {
    pub(crate) objects: Vec<Placed<'d>>,
    _charge: Option<Reservation>,
}

/// The depth of each object of `objects` and the bytes of its path, from
/// its parent's; `None` if a chain of parents never reaches the root. The
/// parents exist.
fn places(objects: &HashMap<u64, &DumpObject>) -> Option<HashMap<u64, (u64, u64)>> {
    let mut placed: HashMap<u64, (u64, u64)> = HashMap::with_capacity(objects.len());
    let mut above = Vec::new();
    for o in objects.values() {
        // Up to the root or an object placed before, then down again.
        let mut at = *o;
        let (mut depth, mut len) = loop {
            if let Some(p) = placed.get(&at.id) {
                break *p;
            }
            above.push(at);
            if above.len() > objects.len() {
                return None;
            }
            if at.parent == ROOT {
                break (0, 0);
            }
            at = objects[&at.parent];
        };
        while let Some(o) = above.pop() {
            depth += 1;
            len += 1 + o.name.len() as u64;
            placed.insert(o.id, (depth, len));
        }
    }
    Some(placed)
}

impl Dump<'_> {
    /// Checks the catalog and the definitions of a database-scope dump
    /// before anything is created from them, or anything asked about them
    /// (rmp #398): a CRC-32C says that a block is as it was written, not
    /// that its content is a catalog. Returns its objects with their paths.
    /// A chain of directories has paths whose length grows with the square
    /// of its depth, so their memory is charged before they are built.
    ///
    /// # Errors
    ///
    /// 22N05; 51N72 when the memory cap cannot hold the paths.
    pub(crate) fn check_catalog(&self) -> Result<Placement<'_>, Error> {
        let c = &self.catalog;
        let objects: HashMap<u64, &DumpObject> = c.objects.iter().map(|o| (o.id, o)).collect();
        if objects.len() != c.objects.len() || objects.contains_key(&ROOT) {
            return Err(damaged("an object identifier used twice"));
        }
        let kind = |id: u64| objects.get(&id).map(|o| o.kind);
        let mut names: HashSet<(u64, &str)> = HashSet::with_capacity(objects.len());
        for o in &c.objects {
            if o.name.is_empty() || o.name.len() > MAX_NAME {
                return Err(damaged("an object name empty or too long"));
            }
            // As the catalog refuses them (TS-17; rmp #445).
            if o.name.contains(['/', '\0']) {
                return Err(damaged("an object name that holds a `/` or U+0000"));
            }
            let parent = kind(o.parent);
            if (o.parent != ROOT && parent.is_none()) || !parent_allowed(o.kind, parent) {
                return Err(damaged("an object in a parent that cannot hold it"));
            }
            if !names.insert((o.parent, &o.name)) {
                return Err(damaged("two objects of one name in one parent"));
            }
            let fits = match o.kind {
                Kind::GraphType => o.graph_type == 0 && is_graph_type(&o.definition),
                Kind::Graph => {
                    o.definition.is_empty()
                        && (o.graph_type == 0 || kind(o.graph_type) == Some(Kind::GraphType))
                }
                Kind::Directory | Kind::Schema => o.graph_type == 0 && o.definition.is_empty(),
            };
            if !fits {
                return Err(damaged("an object whose definition does not fit its kind"));
            }
        }
        drop(names);
        let token = |id: u64| self.tokens.get(&id).map(|i| c.tokens[*i].1);
        let is_graph = |id: u64| kind(id) == Some(Kind::Graph);
        if !definitions_fit(is_graph, token, &self.definitions) {
            return Err(damaged(UNFIT));
        }
        let places = places(&objects).ok_or_else(|| damaged("a cycle of directories"))?;
        let memory = objects.values().fold(0u64, |sum, o| {
            // Its path here and in its requests: for a graph, its drop and
            // creation, three data actions, and those of its indexes and
            // constraints; for any other object, its creation.
            let copies = if o.kind == Kind::Graph { 8 } else { 2 };
            sum.saturating_add(copies * (REQUEST_MEMORY + places[&o.id].1))
        });
        let charge = self.pool.map(|p| p.reserve(memory)).transpose()?;
        let mut placed: Vec<Placed<'_>> = c
            .objects
            .iter()
            .map(|object| Placed {
                object,
                path: String::new(),
                depth: places[&object.id].0,
            })
            .collect();
        placed.sort_by_key(|p| (p.object.kind as u8, p.depth, p.object.id));
        let mut at: HashMap<u64, usize> = HashMap::with_capacity(placed.len());
        for i in 0..placed.len() {
            let o = placed[i].object;
            // Its parent, a directory or a schema, comes before it.
            let above = at.get(&o.parent).map_or("", |p| &*placed[*p].path);
            placed[i].path = [above, "/", &o.name].concat();
            at.insert(o.id, i);
        }
        Ok(Placement {
            objects: placed,
            _charge: charge,
        })
    }

    /// The definitions of a graph-scope dump, by name, each with its place:
    /// the import creates none of them (rmp #460). A constraint stands for
    /// the index it owns. The reservation is the memory of the names, which
    /// each definition copies.
    ///
    /// # Errors
    ///
    /// 22N05 for a definition that does not fit the dump; 51N72 when the cap
    /// cannot hold the names.
    pub(crate) fn skipped_definitions(&self) -> Result<Skipped, Error> {
        let token = |id: u64| self.tokens.get(&id).map(|i| &self.catalog.tokens[*i]);
        if !definitions_fit(|g| g == 0, |id| token(id).map(|t| t.1), &self.definitions) {
            return Err(damaged(UNFIT));
        }
        let name = |id: u64| token(id).map_or("", |t| &*t.2);
        let own = |d: &&SchemaDef| d.kind.owns_index() || d.link == 0;
        let memory = self
            .definitions
            .iter()
            .filter(own)
            .flat_map(|d| d.props.iter().chain([&d.token]))
            .fold(0u64, |sum, id| {
                sum + DEFINITION_MEMORY + name(*id).len() as u64
            });
        let charge = self.pool.map(|p| p.reserve(memory)).transpose()?;
        let all = self.definitions.iter().zip(1..);
        let all = all.filter(|(d, _)| own(d)).map(|(d, n)| {
            let entity = match d.entity {
                Entity::Node => crate::api::Entity::Node,
                Entity::Edge => crate::api::Entity::Relationship,
            };
            // A lookup index has no token, and 0 is the identifier of one.
            let label = match d.kind {
                SchemaKind::Lookup => String::new(),
                _ => name(d.token).to_owned(),
            };
            let properties: Vec<String> = d.props.iter().map(|p| name(*p).to_owned()).collect();
            let kind = match &d.kind {
                SchemaKind::Lookup => Ok(IndexKind::Lookup),
                SchemaKind::Range => Ok(IndexKind::Range),
                SchemaKind::Point => Ok(IndexKind::Point),
                SchemaKind::Unique => Err(ConstraintKind::Unique),
                SchemaKind::Exists => Err(ConstraintKind::Exists),
                SchemaKind::NodeKey => Err(ConstraintKind::NodeKey),
                SchemaKind::Type(t) => Err(ConstraintKind::PropertyType(type_specs(t))),
            };
            let skipped = match kind {
                Ok(kind) => SkippedDefinition::Index {
                    kind,
                    entity,
                    label,
                    properties,
                },
                Err(kind) => SkippedDefinition::Constraint {
                    kind,
                    entity,
                    label,
                    properties,
                },
            };
            (Pos::Dump(self.definitions_at, n), skipped)
        });
        Ok(Skipped {
            all: all.collect(),
            _charge: charge,
        })
    }

    /// Calls `f` with every node or edge block of `graph`, in order, and
    /// reads no other block.
    ///
    /// # Errors
    ///
    /// That of the dump's check for a stop, asked before each block; 22N05
    /// for a file that changed since [`verify`]; 51N72; 50N00; those of `f`.
    fn blocks(
        &self,
        kind: u8,
        graph: u64,
        f: &mut dyn FnMut(&Block) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let from = self
            .runs
            .partition_point(|r| (r.kind, r.graph) < (kind, graph));
        let runs = self.runs[from..]
            .iter()
            .take_while(|r| (r.kind, r.graph) == (kind, graph));
        for r in runs {
            let mut at = r.at;
            for i in 0..r.blocks {
                (self.check)()?;
                let b = read_block(self.file, self.len, &mut at, r.ordinal + i, self.pool)?;
                let mut c = Cursor {
                    b: &b.payload,
                    at: 0,
                };
                if b.kind != kind || c.varint() != Some(graph) {
                    return Err(damaged("a block changed since it was checked"));
                }
                f(&b)?;
            }
        }
        Ok(())
    }

    /// The name of token `id` of `kind`; `None` if the catalog block has
    /// no such token.
    pub(crate) fn token(&self, id: u64, kind: TokenKind) -> Option<&str> {
        match self.tokens.get(&id).map(|i| &self.catalog.tokens[*i]) {
            Some((_, k, n)) if *k == kind => Some(n),
            _ => None,
        }
    }

    /// The memory that record `rec` takes besides its bytes in its block,
    /// at most: an item of a list takes one byte or two there and a value
    /// here. 0 for a record that cannot pass the allowance; `None` for a
    /// malformed one.
    fn record_memory(&self, rec: &[u8]) -> Option<u64> {
        if rec.len() <= SMALL_RECORD && !self.long_names {
            return Some(0);
        }
        let mut tokens = 0;
        let items = crate::types::record::count_items(rec, |t| {
            let name = self.tokens.get(&t).map(|i| &self.catalog.tokens[*i].2);
            tokens += TOKEN_USE + name.map_or(0, |n| n.len() as u64);
        })?;
        Some(RECORD_COPIES * rec.len() as u64 + ITEM * items + tokens)
    }

    /// Labels (or nothing for an edge) and properties of record `bytes`,
    /// by name, their memory charged to `mem` before they are decoded;
    /// `None` for a malformed record or an unknown token.
    ///
    /// # Errors
    ///
    /// 51N72 when the memory cap cannot hold them.
    fn decode_record(
        &self,
        bytes: &[u8],
        labels_kind: TokenKind,
        mem: &mut RecordMemory<'_>,
    ) -> Result<Option<super::model::Labelled>, Error> {
        let Some(need) = self.record_memory(bytes) else {
            return Ok(None);
        };
        mem.need(need)?;
        Ok(self.labelled(bytes, labels_kind))
    }

    /// [`Dump::decode_record`], charged.
    fn labelled(&self, bytes: &[u8], labels_kind: TokenKind) -> Option<super::model::Labelled> {
        let (labels, props) = crate::types::record::decode(bytes)?;
        let labels = labels
            .iter()
            .map(|&t| self.token(t, labels_kind).map(str::to_owned))
            .collect::<Option<Vec<_>>>()?;
        let props = props
            .into_iter()
            .map(|(k, v)| Some((self.token(k, TokenKind::PropertyKey)?.to_owned(), v)))
            .collect::<Option<Vec<_>>>()?;
        Some((labels, props))
    }

    /// The records of graph `graph` of the dump, as an import [`Source`].
    pub(crate) fn graph(&self, graph: u64) -> GraphSource<'_, '_> {
        GraphSource { dump: self, graph }
    }
}

/// The node and edge records of one graph of a dump (TS-26: a record's
/// input identifier is its identifier in the dumped database).
pub(crate) struct GraphSource<'d, 'f> {
    dump: &'d Dump<'f>,
    graph: u64,
}

fn malformed(file: &Arc<str>, pos: Pos, id: Option<&str>) -> Invalid {
    Invalid::new(
        file,
        pos,
        id,
        codes::C22N05,
        "input failed validation: a malformed record or an unknown token in a native dump",
    )
}

impl Source for GraphSource<'_, '_> {
    fn stored(&self) -> bool {
        true
    }

    fn nodes(&mut self, f: &mut Sink<'_, NodeIn>) -> Result<(), Error> {
        let d = self.dump;
        let mut mem = RecordMemory::new(d.pool);
        d.blocks(NODES, self.graph, &mut |b| {
            let mut c = Cursor {
                b: &b.payload,
                at: 0,
            };
            c.varint();
            let mut i = 0;
            while !c.done() {
                i += 1;
                let pos = Pos::Dump(b.ordinal, i);
                // Checked by `verify`, but the file is read again: a block
                // changed since then is damaged, never a panic (rmp #57
                // FINDING 459).
                let (Some(id), Some(rec)) = (c.varint(), c.bytes()) else {
                    return Err(damaged("a block changed since it was checked"));
                };
                let id = id.to_string();
                let item = match d.decode_record(rec, TokenKind::Label, &mut mem)? {
                    Some((labels, props)) => Ok(NodeIn {
                        file: d.name.clone(),
                        pos,
                        id: Some(id),
                        space: String::new(),
                        labels,
                        props,
                    }),
                    None => Err(malformed(&d.name, pos, Some(&id))),
                };
                give(f, item)?;
                mem.end();
            }
            Ok(())
        })
    }

    fn edges(&mut self, f: &mut Sink<'_, EdgeIn>) -> Result<(), Error> {
        let d = self.dump;
        let mut mem = RecordMemory::new(d.pool);
        d.blocks(EDGES, self.graph, &mut |b| {
            let mut c = Cursor {
                b: &b.payload,
                at: 0,
            };
            c.varint();
            let mut i = 0;
            while !c.done() {
                i += 1;
                let pos = Pos::Dump(b.ordinal, i);
                let v: Option<Vec<u64>> = (0..4).map(|_| c.varint()).collect();
                let (Some(v), Some(rec)) = (v, c.bytes()) else {
                    return Err(damaged("a block changed since it was checked"));
                };
                let id = v[0].to_string();
                let directed = v[3] & UNDIRECTED == 0;
                let ty = d.token(v[3] & !UNDIRECTED, TokenKind::EdgeType);
                let ty = ty.map(str::to_owned);
                let item = match (ty, d.decode_record(rec, TokenKind::EdgeType, &mut mem)?) {
                    (Some(ty), Some((labels, props))) if labels.is_empty() => Ok(EdgeIn {
                        file: d.name.clone(),
                        pos,
                        id: Some(id),
                        start: (String::new(), v[1].to_string()),
                        end: (String::new(), v[2].to_string()),
                        directed,
                        ty,
                        props,
                    }),
                    _ => Err(malformed(&d.name, pos, Some(&id))),
                };
                give(f, item)?;
                mem.end();
            }
            Ok(())
        })
    }
}

/// Reads and checks `data` as a dump, then reads every record of every
/// graph it names: never panics, and a damaged dump fails with an error
/// (the `dump_read` fuzz target, rmp #57).
#[cfg(any(test, fuzzing))]
pub(crate) fn read_all(data: &[u8]) -> Result<u64, Error> {
    let file = Memory(data.to_vec());
    let d = verify(&file, "fuzz", None, &|| Ok(()))?;
    let mut graphs: Vec<u64> = d
        .catalog
        .objects
        .iter()
        .filter(|o| o.kind == Kind::Graph)
        .map(|o| o.id)
        .collect();
    graphs.push(0);
    let mut n = 0u64;
    for g in graphs {
        let mut s = d.graph(g);
        s.nodes(&mut |_| {
            n += 1;
            Ok(())
        })?;
        s.edges(&mut |_| {
            n += 1;
            Ok(())
        })?;
    }
    Ok(n)
}

/// A read-only file in memory, for [`read_all`].
#[cfg(any(test, fuzzing))]
pub(crate) struct Memory(pub(crate) Vec<u8>);

#[cfg(any(test, fuzzing))]
impl StorageFile for Memory {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let at = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.0.len());
        let n = buf.len().min(self.0.len() - at);
        buf[..n].copy_from_slice(&self.0[at..at + n]);
        Ok(n)
    }

    fn write_at(&self, _: &[u8], _: u64) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn sync_data(&self) -> io::Result<()> {
        Ok(())
    }

    fn set_len(&self, _: u64) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn len(&self) -> io::Result<u64> {
        Ok(self.0.len() as u64)
    }

    fn reserve(&self, _: u64, _: u64) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
