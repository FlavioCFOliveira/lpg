//! The closed graph type of an import's target graph (TS-17 "Closed graph
//! types"; TS-26 Invalid records; rmp #430): each record is checked by the
//! rules a statement's elements are checked by ([`GraphType::node_type`],
//! [`GraphType::edge_matches`]), so an import stores exactly the elements
//! that `INSERT` accepts.
//!
//! **Adjusted values.** Before the check, the values of a record are assigned
//! to the declared types as those of `INSERT` are
//! ([`crate::query::graph_type::fit_props`]): a string or byte string is cut
//! of padding or padded, an exact number takes the scale and a float the
//! precision. A value that has them already is not changed. The dump of a
//! database brings its graphs with their types: its values are checked and
//! not changed ([`super::model::Source::stored`]).
//!
//! The type is read once, in the import's transaction, and its names become
//! tokens once, so that a record is compared by its tokens. A graph of an
//! open type costs a test of an `Option` per record.
//!
//! **Final state.** A statement is checked at its end, because it can change
//! an element it wrote. An import only creates elements, each from one
//! record, so a record is the final state of its element and is checked when
//! it is read. The type of the graph cannot change meanwhile: it is
//! immutable, and the drop or the retyping of the graph
//! ([`Transaction::retype_empty_graph`]) conflicts with the import.
//!
//! **Endpoints.** The edges of an input connect nodes of the same input
//! (FR-IMP-005), so the node type of each endpoint is known when its node
//! is checked. The identifier maps keep it beside the node's identifier
//! ([`End`]), and no node is read again. A node type with implied labels
//! (GG21) does not say which of them the node has: the label set of such a
//! node gets a number of its own ([`Sets`]), kept in the place of the type.

use std::collections::{BTreeSet, HashMap};

use super::model::Charge;
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::index::Element;
use crate::query::exec::graph_type_of;
use crate::query::graph_type::{GraphType, adjusts, edge_violation, fit_props, node_violation};
use crate::storage::engine::Engine;
use crate::sync::{Arc, Mutex, PoisonError};
use crate::tx::Transaction;
use crate::types::Value;
use crate::types::cast::Site;
use crate::types::value_type::{Elements, ValueType};

/// Memory of an element type by tokens besides its labels and properties:
/// its entry and the node of its label set.
const TYPE_MEMORY: u64 = 256;

/// Memory of a label of a node type past those of [`TYPE_MEMORY`], at most.
const LABEL_MEMORY: u64 = 48;

/// Memory of a declared property for each byte of its type's binary form,
/// at most: its token and its type, whose nested types take 1 byte or more.
const PROP_MEMORY: u64 = 128;

/// The token of a name too long to be one: no element has it.
const NO_TOKEN: u64 = u64::MAX;

/// A node of the input as an endpoint of its edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct End {
    /// Its element identifier.
    pub(super) id: u64,
    /// The label set of the node: the node type it matched, or, past the last
    /// node type, a set of [`Sets`]; 0 in a graph of an open type.
    pub(super) node_type: u32,
}

impl End {
    /// Reads the bytes [`TypeCheck::put_end`] wrote.
    pub(super) fn read(b: &[u8]) -> End {
        let (id, rest) = b.split_at(8);
        End {
            id: u64::from_be_bytes(id.try_into().expect("8 bytes")),
            node_type: rest.try_into().map_or(0, u32::from_be_bytes),
        }
    }
}

/// The check of an import's records against the type of its graph (module
/// documentation).
pub(super) struct TypeCheck {
    engine: Engine,
    /// The type by tokens; `None` for an open graph.
    closed: Option<GraphType<u64>>,
    /// Whether the values of nodes, and those of edges, are adjusted to it.
    adjusts: (bool, bool),
    /// The label sets that a node type does not name.
    sets: Mutex<Sets>,
}

/// The label sets of the nodes whose node type has implied labels, each once.
struct Sets {
    of: HashMap<Vec<u64>, u32>,
    sets: Vec<Arc<BTreeSet<u64>>>,
    /// The memory of the type and of the sets.
    charge: Charge,
}

/// Where the values of an import's records are assigned to declared types: it
/// holds the memory of the adjusted ones.
struct Record(Charge);

/// The types of properties hold no element.
impl Elements for Record {
    fn has_labels(&mut self, _: &Value, _: &BTreeSet<String>) -> Result<bool, Error> {
        Ok(false)
    }
    fn property_named(&mut self, _: &Value, _: &str) -> Result<Value, Error> {
        Ok(Value::Null)
    }
    fn ends(&mut self, _: &Value) -> Result<Option<(u64, u64, bool)>, Error> {
        Ok(None)
    }
}

impl Site for Record {
    fn charge(&mut self, bytes: u64) -> Result<(), Error> {
        self.0.add(bytes)
    }
    fn truncated(&mut self) {}
    fn now(&self) -> jiff::Timestamp {
        jiff::Timestamp::now()
    }
    fn zone(&self) -> Result<crate::types::temporal::Zone, Error> {
        Err(crate::api::internal("a time zone read by an import"))
    }
}

impl TypeCheck {
    /// The check for graph `graph` as transaction `tx` sees it, which leaves
    /// the values as they are if `stored` holds. The names of
    /// a closed type that are not tokens yet become tokens, as those of the
    /// records do.
    ///
    /// # Errors
    ///
    /// 51N72 when the cap cannot hold the type; storage and commit errors.
    pub(super) fn of(
        tx: &mut Transaction,
        engine: &Engine,
        graph: u64,
        stored: bool,
    ) -> Result<TypeCheck, Error> {
        // Without the request's status: a token's commit is not the
        // import's (`Tokens`).
        let engine = Engine::handle(engine.core_arc());
        let mut charge = Charge::new(&engine);
        let closed = match graph_type_of(tx, graph)? {
            Some(t) => {
                charge.add(memory(&t))?;
                engine.create_tokens(&new_names(&engine, &t))?;
                Some(t.by_token(|kind, name| engine.token_id(kind, name).unwrap_or(NO_TOKEN)))
            }
            None => None,
        };
        let adjusts = closed.as_ref().filter(|_| !stored).map(|t| {
            (
                t.nodes.iter().any(|n| adjusts(&n.props)),
                t.edges.iter().any(|e| adjusts(&e.props)),
            )
        });
        Ok(TypeCheck {
            adjusts: adjusts.unwrap_or_default(),
            engine,
            closed,
            sets: Mutex::new(Sets {
                of: HashMap::new(),
                sets: Vec::new(),
                charge,
            }),
        })
    }

    /// Adjusts the properties of the node `el` to the types declared for it.
    /// Returns the memory of the new values, to be held while they are in
    /// use; `None` if no type can change one.
    ///
    /// # Errors
    ///
    /// Those of [`crate::types::cast::fit`]: one of the record if
    /// [`crate::types::cast::is_data_exception`] holds, else one that ends
    /// the import.
    pub(super) fn fit_node(&self, el: &mut Element) -> Result<Option<Charge>, Error> {
        let Some(t) = self.closed.as_ref().filter(|_| self.adjusts.0) else {
            return Ok(None);
        };
        let of = t.nodes.iter().filter(|n| n.takes(&el.tokens));
        let declared: Vec<&[(u64, ValueType)]> = of.map(|n| n.props.as_slice()).collect();
        self.fit(&declared, el)
    }

    /// As [`TypeCheck::fit_node`], for the edge `el`, `directed` from `src` to
    /// `dst` or between them.
    ///
    /// # Errors
    ///
    /// As [`TypeCheck::fit_node`].
    pub(super) fn fit_edge(
        &self,
        el: &mut Element,
        directed: bool,
        src: End,
        dst: End,
    ) -> Result<Option<Charge>, Error> {
        let Some(t) = self.closed.as_ref().filter(|_| self.adjusts.1) else {
            return Ok(None);
        };
        let (src, dst) = (self.labels_of(t, src), self.labels_of(t, dst));
        let ty = el.tokens[0];
        let declared: Vec<&[(u64, ValueType)]> = t
            .edges_between(&ty, &src, &dst)
            .filter(|e| e.directed == directed)
            .map(|e| e.props.as_slice())
            .collect();
        self.fit(&declared, el)
    }

    fn fit(
        &self,
        declared: &[&[(u64, ValueType)]],
        el: &mut Element,
    ) -> Result<Option<Charge>, Error> {
        let mut site = Record(Charge::new(&self.engine));
        fit_props(declared, &mut el.props, &mut site)?;
        Ok(Some(site.0))
    }

    /// Checks the node `el`; its label set, for [`End::node_type`].
    ///
    /// # Errors
    ///
    /// G2000 if no node type describes it; 51N72 when the cap cannot hold
    /// its label set.
    pub(super) fn node(&self, el: &Element) -> Result<u32, Error> {
        let Some(t) = &self.closed else {
            return Ok(0);
        };
        match t.node_type(&el.tokens, &el.props) {
            // An encoded node type takes 3 bytes or more, and a definition
            // is far shorter than 12 GiB.
            Some(i) if t.nodes[i].key.len() == t.nodes[i].labels.len() => Ok(i as u32),
            Some(_) => self.label_set(t.nodes.len(), &el.tokens),
            None => {
                let props: Vec<String> = el.props.iter().map(|(k, _)| self.name(*k)).collect();
                Err(node_violation(
                    &self.names(&el.tokens),
                    &props.iter().collect::<Vec<_>>(),
                ))
            }
        }
    }

    /// The number of the label set `tokens`, sorted, past the `types` node
    /// types.
    fn label_set(&self, types: usize, tokens: &[u64]) -> Result<u32, Error> {
        let mut s = self.sets.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = s.of.get(tokens) {
            return Ok(*i);
        }
        s.charge
            .add(TYPE_MEMORY + 2 * LABEL_MEMORY * tokens.len() as u64)?;
        let i = u32::try_from(types + s.sets.len())
            .map_err(|_| crate::api::internal("too many label sets"))?;
        s.sets.push(Arc::new(tokens.iter().copied().collect()));
        s.of.insert(tokens.to_vec(), i);
        Ok(i)
    }

    /// The labels of the node of the input `e` in a graph of type `t`.
    fn labels_of(&self, t: &GraphType<u64>, e: End) -> Arc<BTreeSet<u64>> {
        let i = e.node_type as usize;
        match t.nodes.get(i) {
            Some(n) => Arc::new(n.labels.clone()),
            None => {
                let s = self.sets.lock().unwrap_or_else(PoisonError::into_inner);
                s.sets[i - t.nodes.len()].clone()
            }
        }
    }

    /// Checks the edge `el`, `directed` from `src` to `dst` or between them.
    ///
    /// # Errors
    ///
    /// G2000 if no edge type describes it.
    pub(super) fn edge(
        &self,
        el: &Element,
        directed: bool,
        src: End,
        dst: End,
    ) -> Result<(), Error> {
        let Some(t) = &self.closed else {
            return Ok(());
        };
        let (src, dst) = (self.labels_of(t, src), self.labels_of(t, dst));
        let ty = el.tokens[0];
        if t.edge_matches(&ty, &el.props, directed, (&src, &dst)) {
            return Ok(());
        }
        Err(edge_violation(
            &self.name(ty),
            &self.names(&*src),
            &self.names(&*dst),
        ))
    }

    /// Appends `e` to `out`: its identifier in 8 bytes, then, for a closed
    /// type only, its node type in 4.
    pub(super) fn put_end(&self, e: End, out: &mut Vec<u8>) {
        out.extend_from_slice(&e.id.to_be_bytes());
        if self.closed.is_some() {
            out.extend_from_slice(&e.node_type.to_be_bytes());
        }
    }

    /// The bytes [`TypeCheck::put_end`] appends.
    pub(super) fn end_len(&self) -> usize {
        if self.closed.is_some() { 12 } else { 8 }
    }

    fn name(&self, token: u64) -> String {
        self.engine
            .token_name(token)
            .map(|(_, n)| n)
            .unwrap_or_default()
    }

    fn names<'a>(&self, tokens: impl IntoIterator<Item = &'a u64>) -> BTreeSet<String> {
        tokens.into_iter().map(|t| self.name(*t)).collect()
    }
}

/// The memory of `t` by tokens, an estimate.
fn memory(t: &GraphType) -> u64 {
    let size = |ps: &[(String, ValueType)]| {
        let mut b = Vec::new();
        ps.iter().for_each(|(_, t)| t.encode(&mut b));
        b.len()
    };
    let nodes = t.nodes.iter().map(|n| (n.labels.len(), size(&n.props)));
    let edges = t.edges.iter().map(|e| (0, size(&e.props)));
    nodes
        .chain(edges)
        .map(|(l, p)| TYPE_MEMORY + LABEL_MEMORY * l as u64 + PROP_MEMORY * p as u64)
        .sum()
}

/// The names of `t` that are not tokens, each once.
fn new_names(engine: &Engine, t: &GraphType) -> Vec<(TokenKind, String)> {
    let labels = t.nodes.iter().flat_map(|n| &n.labels);
    let types = t.edges.iter().map(|e| &e.label);
    let props = t.nodes.iter().map(|n| &n.props);
    let props = props.chain(t.edges.iter().map(|e| &e.props)).flatten();
    let names: BTreeSet<(TokenKind, &String)> = labels
        .map(|n| (TokenKind::Label, n))
        .chain(types.map(|n| (TokenKind::EdgeType, n)))
        .chain(props.map(|(n, _)| (TokenKind::PropertyKey, n)))
        .filter(|(kind, name)| engine.token_id(*kind, name).is_none())
        .collect();
    names.into_iter().map(|(k, n)| (k, n.clone())).collect()
}
