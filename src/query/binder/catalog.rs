//! Binding of catalog references, catalog-modifying statements, graph type
//! specifications and value types (rmp #43 and #46).
//!
//! References resolve against the catalog as the transaction sees it.
//! Catalog-modifying statements keep absolute paths and resolve their
//! parents when they run ([`crate::query::bound::CatalogOp`]), so one list
//! can create a schema and then a graph in it. No statement creates a
//! directory (FR-CAT-005): directories are created through the API.

use std::collections::BTreeSet;

use super::Binder;
use super::statements::rule;
use crate::catalog::Kind;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::ast;
use crate::query::bound::{
    CatalogOp, GraphTypeOf, GraphTypeSource, OnExisting, Path, late_id, late_index,
};
use crate::query::features::gate;
use crate::query::graph_type::{EdgeType, Element, GraphType, MAX_KEY_LABELS, NodeType};
use crate::query::span::Spanned;
use crate::sync::Arc;
use crate::types::value_type::ValueType;

/// The 42002 "invalid reference" error.
pub(crate) fn invalid_reference(what: &str) -> Error {
    Error::new(codes::C42002, format!("invalid reference: {what}"))
}

impl Binder<'_> {
    /// The path of catalog object `id`.
    fn path_of(&mut self, id: u64) -> Result<Path, Error> {
        if let Some(i) = late_index(id) {
            return Ok(self.late[i].clone());
        }
        match self.tx.path(id)? {
            Some(p) => Ok(p.into_iter().map(Into::into).collect()),
            None => Err(invalid_reference("an object the transaction does not see")),
        }
    }

    /// The path of the current schema, such as `/public`.
    pub(super) fn schema_text(&mut self) -> Result<Arc<str>, Error> {
        let path = self.path_of(self.current_schema)?;
        Ok(format!("/{}", path.join("/")).into())
    }

    /// The absolute path of a schema reference.
    fn schema_path(&mut self, r: &ast::SchemaRef) -> Result<Path, Error> {
        Ok(match r {
            ast::SchemaRef::Root => {
                return Err(invalid_reference("the root directory is not a schema"));
            }
            ast::SchemaRef::Absolute(p) => absolute(p),
            ast::SchemaRef::Relative { up, path } => {
                let mut base = self.path_of(self.current_schema)?;
                for _ in 0..*up {
                    if base.pop().is_none() {
                        return Err(invalid_reference("a relative path above the root"));
                    }
                }
                base.extend(absolute(path));
                base
            }
            ast::SchemaRef::Home => self.path_of(self.session.home_schema)?,
            ast::SchemaRef::Current => self.path_of(self.current_schema)?,
            ast::SchemaRef::Parameter(p) => {
                let r = self.named_schema(p)?;
                return self.schema_path(&r);
            }
        })
    }

    /// The object at `path`, which must be of `kind`. A path that an earlier
    /// statement of the program changes gives a late identifier (GP18): the
    /// catalog is asked when the program runs, and may then have no such
    /// object. No text of the inserts of ISO/IEC 39075 says what a later
    /// statement sees; tamnd/zu @ a821319 `docs/07-query-engine.md` §9 and
    /// averdeny/graphglot @ dbdc680 `docs/gql_query_composition.md` let it see
    /// the change.
    fn resolve_path(&mut self, path: &Path, kind: Kind) -> Result<u64, Error> {
        match self.touched.get(path) {
            Some(false) if kind == Kind::Schema => {
                return Err(invalid_reference(&format!(
                    "the program drops the schema /{}",
                    path.join("/")
                )));
            }
            Some(_) => return Ok(self.late_graph(path)),
            None => {}
        }
        let names: Vec<&str> = path.iter().map(|s| &**s).collect();
        match self.tx.resolve(&names)? {
            Some(o) if o.kind == kind => Ok(o.id),
            _ => Err(invalid_reference(&format!(
                "no {} at /{}",
                match kind {
                    Kind::Directory => "directory",
                    Kind::Schema => "schema",
                    Kind::Graph => "graph",
                    Kind::GraphType => "graph type",
                },
                names.join("/")
            ))),
        }
    }

    /// The identifier that stands for the object at `path` when the program
    /// runs.
    pub(super) fn late_graph(&mut self, path: &[Box<str>]) -> u64 {
        late_id(match self.late.iter().position(|p| **p == *path) {
            Some(i) => i,
            None => {
                self.late.push(path.to_vec());
                self.late.len() - 1
            }
        })
    }

    /// The schema a schema reference names.
    pub(super) fn resolve_schema(&mut self, r: &ast::SchemaRef) -> Result<u64, Error> {
        let p = self.schema_path(r)?;
        self.resolve_path(&p, Kind::Schema)
    }

    /// The path of a graph or graph type reference: its parent schema
    /// (the current schema by default) and its name.
    fn object_path(&mut self, r: &ast::CatalogObjectRef) -> Result<Path, Error> {
        let mut p = match &r.parent {
            None => self.path_of(self.current_schema)?,
            Some(Spanned(parent, _)) => {
                if !parent.objects.is_empty() {
                    return Err(invalid_reference(
                        "a graph or graph type lies in a schema, not in another object",
                    ));
                }
                match &parent.schema {
                    Some(Spanned(s, _)) => self.schema_path(s)?,
                    None => self.path_of(self.current_schema)?,
                }
            }
        };
        p.push(r.name.0.clone());
        Ok(p)
    }

    /// The graph a graph expression names.
    pub(super) fn resolve_graph_expr(&mut self, g: &ast::GraphExpr) -> Result<u64, Error> {
        match g {
            ast::GraphExpr::Current => Ok(self.current_graph),
            ast::GraphExpr::Reference(ast::GraphRef::Home) => Ok(self.session.home_graph),
            ast::GraphExpr::Object(_) => {
                let x = self.graph_value(g)?;
                self.static_graph(&x)
            }
            ast::GraphExpr::Name(n) if self.names_value(n) => {
                let x = self.variable(n)?;
                self.static_graph(&x)
            }
            _ => {
                let path = self.graph_path(g)?;
                self.resolve_path(&path, Kind::Graph)
            }
        }
    }

    /// The path of the graph a graph expression names, which need not exist
    /// yet: an earlier catalog statement of the same list may create it.
    fn graph_path(&mut self, g: &ast::GraphExpr) -> Result<Path, Error> {
        Ok(match g {
            ast::GraphExpr::Current => self.path_of(self.current_graph)?,
            ast::GraphExpr::Reference(r) => match r {
                ast::GraphRef::Home => self.path_of(self.session.home_graph)?,
                ast::GraphRef::Parameter(p) => {
                    if let Some(id) = self.given_graph(p)? {
                        return self.path_of(id);
                    }
                    let r = self.named_graph(p)?;
                    return self.graph_path(&ast::GraphExpr::Reference(r));
                }
                ast::GraphRef::Object(o) => self.object_path(o)?,
                ast::GraphRef::Delimited(n) => {
                    let mut p = self.path_of(self.current_schema)?;
                    p.push(n.clone());
                    p
                }
            },
            // A definition hides the graph of its name in the catalog.
            ast::GraphExpr::Name(n) if self.names_value(n) => {
                let id = self.resolve_graph_expr(g)?;
                self.path_of(id)?
            }
            ast::GraphExpr::Name(n) => {
                let mut p = self.path_of(self.current_schema)?;
                p.push(n.clone());
                p
            }
            ast::GraphExpr::Object(_) => {
                let id = self.resolve_graph_expr(g)?;
                self.path_of(id)?
            }
        })
    }

    pub(super) fn bind_catalog(
        &mut self,
        c: &ast::CatalogModifyingStatement,
    ) -> Result<CatalogOp, Error> {
        use ast::CatalogModifyingStatement as C;
        self.writes = true;
        match c {
            C::Call(call) => {
                self.bind_call(call, false)?;
                Err(rule("a procedure call is not a catalog statement"))
            }
            C::CreateSchema(s) => {
                gate("GC01")?;
                let existing = if s.if_not_exists {
                    gate("GC02")?;
                    OnExisting::Keep
                } else {
                    OnExisting::Fail
                };
                Ok(CatalogOp::CreateSchema {
                    path: absolute(&s.path.0),
                    existing,
                })
            }
            C::DropSchema(s) => {
                gate("GC01")?;
                if s.if_exists {
                    gate("GC02")?;
                }
                Ok(CatalogOp::DropSchema {
                    path: absolute(&s.path.0),
                    if_exists: s.if_exists,
                })
            }
            C::CreateGraph(g) => {
                gate("GC04")?;
                let existing = self.at(g.kind.1, |_| on_existing(g.kind.0, "GC05"))?;
                let copy = match &g.source {
                    None => None,
                    Some(Spanned(h, span)) => {
                        gate("GG05")?;
                        Some(self.at(*span, |b| b.graph_path(h))?)
                    }
                };
                let path = self.at(g.path.1, |b| b.object_path(&g.path.0))?;
                let graph_type = match &g.graph_type.0 {
                    ast::OfGraphType::Any => {
                        gate("GG01")?;
                        GraphTypeOf::Open
                    }
                    ast::OfGraphType::Like(Spanned(h, span)) => {
                        gate("GG04")?;
                        GraphTypeOf::Like(self.at(*span, |b| b.graph_path(h))?)
                    }
                    ast::OfGraphType::Ref(Spanned(r, span)) => {
                        gate("GG02")?;
                        match r {
                            ast::GraphTypeRef::Parameter(p) => {
                                let o = self.named_object(p, "graph type")?;
                                GraphTypeOf::Named(self.object_path(&o)?)
                            }
                            ast::GraphTypeRef::Object(o) => {
                                GraphTypeOf::Named(self.at(*span, |b| b.object_path(o))?)
                            }
                        }
                    }
                    ast::OfGraphType::Nested(Spanned(spec, span)) => {
                        gate("GG02")?;
                        gate("GG03")?;
                        GraphTypeOf::Inline(self.at(*span, |b| b.graph_type(spec))?)
                    }
                };
                Ok(CatalogOp::CreateGraph {
                    path,
                    existing,
                    graph_type,
                    copy,
                })
            }
            C::DropGraph(d) => {
                gate("GC04")?;
                if d.if_exists {
                    gate("GC05")?;
                }
                Ok(CatalogOp::DropGraph {
                    path: self.at(d.path.1, |b| b.object_path(&d.path.0))?,
                    if_exists: d.if_exists,
                })
            }
            C::CreateGraphType(t) => {
                gate("GC01")?;
                let existing = self.at(t.kind.1, |_| on_existing(t.kind.0, "GC03"))?;
                let path = self.at(t.path.1, |b| b.object_path(&t.path.0))?;
                let source = match &t.source.0 {
                    ast::GraphTypeSource::Copy(Spanned(r, span)) => match r {
                        ast::GraphTypeRef::Parameter(p) => {
                            let o = self.named_object(p, "graph type")?;
                            GraphTypeSource::Copy(self.object_path(&o)?)
                        }
                        ast::GraphTypeRef::Object(o) => {
                            GraphTypeSource::Copy(self.at(*span, |b| b.object_path(o))?)
                        }
                    },
                    ast::GraphTypeSource::External(Spanned(uri, _)) => {
                        gate("GH01")?;
                        GraphTypeSource::External(uri.value.clone())
                    }
                    ast::GraphTypeSource::Like(Spanned(h, span)) => {
                        gate("GG04")?;
                        GraphTypeSource::Like(self.at(*span, |b| b.graph_path(h))?)
                    }
                    ast::GraphTypeSource::Nested(Spanned(spec, span)) => {
                        gate("GG03")?;
                        GraphTypeSource::Inline(self.at(*span, |b| b.graph_type(spec))?)
                    }
                };
                Ok(CatalogOp::CreateGraphType {
                    path,
                    existing,
                    source,
                })
            }
            C::DropGraphType(d) => {
                gate("GC01")?;
                if d.if_exists {
                    gate("GC03")?;
                }
                Ok(CatalogOp::DropGraphType {
                    path: self.at(d.path.1, |b| b.object_path(&d.path.0))?,
                    if_exists: d.if_exists,
                })
            }
        }
    }

    /// A graph type specification (GG03), with its rules
    /// ([`crate::query::graph_type`]).
    pub(super) fn graph_type(&mut self, spec: &ast::NestedGraphType) -> Result<GraphType, Error> {
        let mut g = GraphType::default();
        let mut names = Names::default();
        for Spanned(el, span) in spec {
            if let ast::ElementTypeSpec::Node(n) = el {
                self.at(*span, |b| {
                    let t = node_type(b, n.name.as_ref(), n.filler.as_ref())?;
                    if g.nodes.iter().any(|o| o.key == t.key) {
                        gate("GG24")?;
                    }
                    for Spanned(a, _) in n.name.iter().chain(&n.alias) {
                        names.add(a, Named::Node(g.nodes.len()))?;
                    }
                    g.nodes.push(t);
                    Ok(())
                })?;
            }
        }
        for Spanned(el, span) in spec {
            if let ast::ElementTypeSpec::Edge(e) = el {
                self.at(*span, |b| {
                    let t = edge_type(b, e, &mut g, &names)?;
                    if g.edges.iter().any(|o| o.label == t.label) {
                        gate("GG25")?;
                    }
                    if let Some(Spanned(n, _)) = &e.name {
                        names.add(n, Named::Edge)?;
                    }
                    g.edges.push(t);
                    Ok(())
                })?;
            }
        }
        let Some((broken, why)) = g.broken_rule() else {
            return Ok(g);
        };
        // The specification of the element type. A node type that an end
        // declares comes after the written ones and repeats none.
        let is_node =
            |s: &&Spanned<ast::ElementTypeSpec>| matches!(s.0, ast::ElementTypeSpec::Node(_));
        let at = match broken {
            Element::Node(i) => spec.iter().filter(is_node).nth(i),
            Element::Edge(i) => spec.iter().filter(|s| !is_node(s)).nth(i),
        };
        let e = rule(&why);
        Err(match at {
            Some(Spanned(_, span)) => self.locate(e, *span),
            None => e,
        })
    }
}

/// What a statement of `kind` does with an existing object; `code` is the
/// feature of its `IF NOT EXISTS`.
fn on_existing(kind: ast::CreateKind, code: &str) -> Result<OnExisting, Error> {
    Ok(match kind {
        ast::CreateKind::Create => OnExisting::Fail,
        ast::CreateKind::CreateOrReplace => OnExisting::Replace,
        ast::CreateKind::CreateIfNotExists => {
            gate(code)?;
            OnExisting::Keep
        }
    })
}

/// The names of an absolute schema path.
fn absolute(p: &ast::SchemaPath) -> Path {
    p.directories
        .iter()
        .map(|Spanned(d, _)| d.clone())
        .chain(std::iter::once(p.name.0.clone()))
        .collect()
}

/// The labels and properties of an element type.
pub(super) type Filler = (BTreeSet<String>, Vec<(String, ValueType)>);

/// The labels and properties that an element reference type requires: with
/// `=>`, the key labels only, since an element may be without the implied
/// ones.
pub(super) fn filler(
    b: &mut Binder<'_>,
    f: Option<&Spanned<ast::TypeFiller>>,
) -> Result<Filler, Error> {
    let k = keyed_filler(b, f)?;
    Ok((k.key.unwrap_or(k.labels), k.props))
}

/// The content of an element type filler.
struct Keyed {
    /// The labels before `=>` (GG21), if it is written.
    key: Option<BTreeSet<String>>,
    /// The other labels.
    labels: BTreeSet<String>,
    /// The properties, sorted by name.
    props: Vec<(String, ValueType)>,
}

fn keyed_filler(b: &mut Binder<'_>, f: Option<&Spanned<ast::TypeFiller>>) -> Result<Keyed, Error> {
    let Some(Spanned(f, _)) = f else {
        return Ok(Keyed {
            key: None,
            labels: BTreeSet::new(),
            props: Vec::new(),
        });
    };
    let set = |ls: Option<&Spanned<ast::LabelSetSpec>>| -> BTreeSet<String> {
        ls.iter()
            .flat_map(|Spanned(ls, _)| ls.iter())
            .map(|Spanned(l, _)| l.to_string())
            .collect()
    };
    let key = match &f.key_labels {
        None => None,
        Some(k) => {
            gate("GG21")?;
            Some(set(k.as_ref()))
        }
    };
    let mut props: Vec<(String, ValueType)> = Vec::new();
    for Spanned(ft, _) in f.properties.iter().flatten() {
        let name = ft.name.0.to_string();
        if props.iter().any(|(n, _)| *n == name) {
            return Err(rule(&format!("the property '{name}' is declared twice")));
        }
        props.push((name, prop_type(b, &ft.value_type)?));
    }
    props.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Keyed {
        key,
        labels: set(f.labels.as_ref()),
        props,
    })
}

/// The node type of a filler, and of a node type name if it is given.
fn node_type(
    b: &mut Binder<'_>,
    name: Option<&Spanned<ast::Ident>>,
    f: Option<&Spanned<ast::TypeFiller>>,
) -> Result<NodeType, Error> {
    if name.is_some() {
        gate("GG20")?;
    }
    let Keyed {
        key,
        mut labels,
        props,
    } = keyed_filler(b, f)?;
    let key = match key {
        Some(k) if k.is_empty() => {
            return Err(Error::new(
                codes::C42012,
                "number of node type key labels below supported minimum: a key label set has at \
                 least one label",
            ));
        }
        Some(k) => {
            labels.extend(k.iter().cloned());
            k
        }
        None => {
            // The key label set is inferred (GG22): the label set, or the
            // name of the type, as in graphglot @ dbdc680
            // `tests/graphglot/analysis/test_scope_rules.py` (`TestGG23`).
            // A type with neither has none (GG23).
            gate("GG22")?;
            match name {
                Some(Spanned(n, _)) if labels.is_empty() => {
                    labels.insert(n.to_string());
                }
                None if labels.is_empty() => gate("GG23")?,
                _ => {}
            }
            labels.clone()
        }
    };
    if key.len() > MAX_KEY_LABELS {
        return Err(Error::new(
            codes::C42013,
            format!(
                "number of node type key labels exceeds supported maximum: a key label set has at \
                 most {MAX_KEY_LABELS} labels"
            ),
        ));
    }
    Ok(NodeType {
        name: name.map(|n| n.0.to_string()),
        key,
        labels,
        props,
    })
}

/// The names of the element types of a graph type (GG20) and the aliases of
/// its node types. All are different: an end of an edge type may use any of
/// a node type.
#[derive(Default)]
struct Names(Vec<(Box<str>, Named)>);

/// What a name of [`Names`] means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    /// The node type of this index.
    Node(usize),
    /// An edge type.
    Edge,
}

impl Names {
    fn add(&mut self, name: &str, what: Named) -> Result<(), Error> {
        match self.0.iter().find(|(n, _)| **n == *name) {
            // A type may have its own name as its alias.
            Some((_, Named::Node(i))) if what == Named::Node(*i) => Ok(()),
            Some(_) => Err(rule(&format!("two element types are named '{name}'"))),
            None => {
                self.0.push((name.into(), what));
                Ok(())
            }
        }
    }

    fn node(&self, name: &str) -> Result<usize, Error> {
        self.0
            .iter()
            .find_map(|(n, w)| match w {
                Named::Node(i) if **n == *name => Some(*i),
                _ => None,
            })
            .ok_or_else(|| invalid_reference(&format!("no node type is named '{name}'")))
    }
}

/// The node type of `g` that the end `r` of an edge type means, by its name
/// or by its labels. An end that describes no node type yet declares one, and
/// so does one with properties that no type with its labels has (GG24), as
/// in tamnd/zu @ a821319 `crates/zu/src/catalog_stmt.rs` `resolve`
/// (provisional, OQ-005).
fn end_type(
    b: &mut Binder<'_>,
    r: &ast::NodeTypeRef,
    g: &mut GraphType,
    names: &Names,
) -> Result<usize, Error> {
    let f = match r {
        ast::NodeTypeRef::Alias(a) => return names.node(a),
        ast::NodeTypeRef::Filler(f) => f.as_ref(),
    };
    let keyed = f.is_some_and(|f| f.0.key_labels.is_some());
    let t = node_type(b, None, f)?;
    let same = |n: &NodeType| n.key == t.key && n.labels == t.labels;
    // Without `=>`, the labels may also be the key of a type.
    let by_key = |n: &NodeType| !keyed && n.key == t.labels;
    let found = |fits: &dyn Fn(&NodeType) -> bool| -> Vec<usize> {
        (0..g.nodes.len()).filter(|i| fits(&g.nodes[*i])).collect()
    };
    let mut all = found(&same);
    if all.is_empty() {
        all = found(&by_key);
    }
    if !t.props.is_empty() {
        all.retain(|i| g.nodes[*i].props == t.props);
    }
    match all.as_slice() {
        [] if t.labels.is_empty() => Err(invalid_reference("an endpoint with no label")),
        [] => {
            g.nodes.push(t);
            Ok(g.nodes.len() - 1)
        }
        [first, rest @ ..] => {
            // Types with the same labels are one end: the properties of an
            // endpoint are not compared.
            let labels = |i: usize| (&g.nodes[i].key, &g.nodes[i].labels);
            if rest.iter().all(|i| labels(*i) == labels(*first)) {
                Ok(*first)
            } else {
                Err(rule(
                    "an endpoint whose labels are the key of several node types",
                ))
            }
        }
    }
}

/// Whether the edges of the type `e` are directed, by its keyword and its arc:
/// the rule of edge types of a graph type and of edge reference types.
///
/// # Errors
///
/// 42000 when the keyword and the arc contradict each other; the gate of
/// undirected edges (GH02).
pub(super) fn edge_direction(e: &ast::EdgeTypeSpec) -> Result<bool, Error> {
    let directed = match (e.direction, e.directed) {
        (ast::EdgeDirection::Undirected, Some(true)) => {
            return Err(rule("a DIRECTED edge type whose ends have no direction"));
        }
        (ast::EdgeDirection::Undirected, _) => false,
        // `UNDIRECTED EDGE … CONNECTING (a TO b)`: `TO` is a connector of
        // both kinds (`GQL.g4` `connectorUndirected`).
        (_, Some(false)) if e.phrase => false,
        (_, Some(false)) => {
            return Err(rule("an UNDIRECTED edge type whose ends have a direction"));
        }
        (ast::EdgeDirection::Right | ast::EdgeDirection::Left, _) => true,
        // The grammar has no other arc in an edge type (`GQL.g4`
        // `edgeTypePattern`).
        _ => return Err(rule("an edge type whose ends have several directions")),
    };
    if !directed {
        gate("GH02")?;
    }
    Ok(directed)
}

fn edge_type(
    b: &mut Binder<'_>,
    e: &ast::EdgeTypeSpec,
    g: &mut GraphType,
    names: &Names,
) -> Result<EdgeType, Error> {
    if e.name.is_some() {
        gate("GG20")?;
    }
    let directed = edge_direction(e)?;
    let Keyed {
        key,
        mut labels,
        props,
    } = keyed_filler(b, e.filler.as_ref())?;
    let mut key = match key {
        Some(k) => k,
        // As for a node type.
        None => match &e.name {
            Some(Spanned(n, _)) if labels.is_empty() => BTreeSet::from([n.to_string()]),
            _ => std::mem::take(&mut labels),
        },
    };
    let label = match (key.pop_first(), key.is_empty()) {
        (Some(l), true) => l,
        (None, _) => {
            return Err(Error::new(
                codes::C42014,
                "number of edge type key labels below supported minimum: an edge type has one label",
            ));
        }
        (Some(_), false) => {
            return Err(Error::new(
                codes::C42015,
                "number of edge type key labels exceeds supported maximum: an edge type has one label",
            ));
        }
    };
    labels.remove(&label);
    // The source comes first, whatever the arrow is (`EdgeTypeSpec`).
    let src = b.at(e.source.1, |b| end_type(b, &e.source.0, g, names))?;
    let dst = b.at(e.destination.1, |b| end_type(b, &e.destination.0, g, names))?;
    Ok(EdgeType {
        name: e.name.as_ref().map(|n| n.0.to_string()),
        label,
        implied: labels,
        directed,
        src,
        dst,
        props,
    })
}

/// The type of a declared property: a type whose values a property can hold
/// (IV011).
fn prop_type(b: &mut Binder<'_>, t: &Spanned<ast::ValueType>) -> Result<ValueType, Error> {
    let v = b.at(t.1, |b| b.value_type(&t.0))?;
    if v.is_property_type() {
        Ok(v)
    } else {
        Err(b.locate(rule(&format!("{v} is not a property value type")), t.1))
    }
}
