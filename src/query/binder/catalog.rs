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
use crate::query::bound::{CatalogOp, GraphTypeOf, GraphTypeSource, OnExisting};
use crate::query::features::{gate, unsupported};
use crate::query::graph_type::{EdgeType, GraphType, NodeType};
use crate::query::span::Spanned;
use crate::types::value_type::ValueType;

/// The 42002 "invalid reference" error.
pub(super) fn invalid_reference(what: &str) -> Error {
    Error::new(codes::C42002, format!("invalid reference: {what}"))
}

type Path = Vec<Box<str>>;

impl Binder<'_> {
    /// The path of catalog object `id`.
    fn path_of(&mut self, id: u64) -> Result<Path, Error> {
        match self.tx.path(id)? {
            Some(p) => Ok(p.into_iter().map(Into::into).collect()),
            None => Err(invalid_reference("an object the transaction does not see")),
        }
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
            ast::SchemaRef::Parameter(_) => return Err(unsupported("GE08")),
        })
    }

    /// The object at `path`, which must be of `kind`.
    fn resolve_path(&mut self, path: &Path, kind: Kind) -> Result<u64, Error> {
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
                ast::GraphRef::Parameter(_) => return Err(unsupported("GE08")),
                ast::GraphRef::Object(o) => self.object_path(o)?,
                ast::GraphRef::Delimited(n) => {
                    let mut p = self.path_of(self.current_schema)?;
                    p.push(n.clone());
                    p
                }
            },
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
                            ast::GraphTypeRef::Parameter(_) => return Err(unsupported("GE08")),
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
                        ast::GraphTypeRef::Parameter(_) => return Err(unsupported("GE08")),
                        ast::GraphTypeRef::Object(o) => {
                            GraphTypeSource::Copy(self.at(*span, |b| b.object_path(o))?)
                        }
                    },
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
        let mut aliases: Vec<(Box<str>, usize)> = Vec::new();
        for Spanned(el, span) in spec {
            if let ast::ElementTypeSpec::Node(n) = el {
                let t = self.at(*span, |b| node_type(b, n))?;
                if g.nodes.iter().any(|o| o.labels == t.labels) {
                    return Err(self.locate(rule("two node types with the same label set"), *span));
                }
                if let Some(Spanned(a, _)) = &n.alias {
                    aliases.push((a.clone(), g.nodes.len()));
                }
                g.nodes.push(t);
            }
        }
        for Spanned(el, span) in spec {
            if let ast::ElementTypeSpec::Edge(e) = el {
                let t = self.at(*span, |b| edge_type(b, e, &mut g, &aliases))?;
                if g.edges.iter().any(|o| o.label == t.label) {
                    return Err(self.locate(rule("two edge types with the same label"), *span));
                }
                g.edges.push(t);
            }
        }
        Ok(g)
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

/// The labels and properties of an element type filler.
pub(super) fn filler(
    b: &mut Binder<'_>,
    f: Option<&Spanned<ast::TypeFiller>>,
) -> Result<Filler, Error> {
    let Some(Spanned(f, _)) = f else {
        return Ok((BTreeSet::new(), Vec::new()));
    };
    if f.key_labels.is_some() {
        return Err(unsupported("GG21"));
    }
    let labels = f
        .labels
        .iter()
        .flat_map(|Spanned(ls, _)| ls.iter())
        .map(|Spanned(l, _)| l.to_string())
        .collect();
    let mut props: Vec<(String, ValueType)> = Vec::new();
    for Spanned(ft, _) in f.properties.iter().flatten() {
        let name = ft.name.0.to_string();
        if props.iter().any(|(n, _)| *n == name) {
            return Err(rule(&format!("the property '{name}' is declared twice")));
        }
        props.push((name, prop_type(b, &ft.value_type)?));
    }
    props.sort_by(|a, b| a.0.cmp(&b.0));
    Ok((labels, props))
}

fn node_type(b: &mut Binder<'_>, n: &ast::NodeTypeSpec) -> Result<NodeType, Error> {
    if n.name.is_some() {
        return Err(unsupported("GG20"));
    }
    let (labels, props) = filler(b, n.filler.as_ref())?;
    if labels.is_empty() {
        return Err(Error::new(
            codes::C42012,
            "number of node type key labels below supported minimum: a node type has at least one label",
        ));
    }
    Ok(NodeType { labels, props })
}

/// An edge type; endpoint fillers that no node type has yet declare one
/// (provisional, OQ-005).
fn edge_type(
    b: &mut Binder<'_>,
    e: &ast::EdgeTypeSpec,
    g: &mut GraphType,
    aliases: &[(Box<str>, usize)],
) -> Result<EdgeType, Error> {
    if e.directed == Some(false) {
        return Err(unsupported("GH02"));
    }
    if e.name.is_some() {
        return Err(unsupported("GG20"));
    }
    let (labels, props) = filler(b, e.filler.as_ref())?;
    let label = match labels.len() {
        1 => labels.into_iter().next().expect("one label"),
        0 => {
            return Err(Error::new(
                codes::C42014,
                "number of edge type key labels below supported minimum: an edge type has one label",
            ));
        }
        _ => {
            return Err(Error::new(
                codes::C42015,
                "number of edge type key labels exceeds supported maximum: an edge type has one label",
            ));
        }
    };
    let mut implied: Vec<NodeType> = Vec::new();
    let mut endpoint = |r: &Spanned<ast::NodeTypeRef>| -> Result<usize, Error> {
        match &r.0 {
            ast::NodeTypeRef::Alias(a) => aliases
                .iter()
                .find(|(n, _)| n == a)
                .map(|(_, i)| *i)
                .ok_or_else(|| invalid_reference(&format!("no node type is named '{a}'"))),
            ast::NodeTypeRef::Filler(f) => {
                let (labels, props) = filler(b, f.as_ref())?;
                if labels.is_empty() {
                    return Err(invalid_reference("an endpoint with no label"));
                }
                let all = g.nodes.iter().chain(implied.iter());
                match all.clone().position(|n| n.labels == labels) {
                    Some(i) => {
                        let n = all.clone().nth(i).expect("found");
                        if !props.is_empty() && n.props != props {
                            return Err(rule(
                                "an endpoint redeclares a node type with other properties",
                            ));
                        }
                        Ok(i)
                    }
                    None => {
                        implied.push(NodeType { labels, props });
                        Ok(g.nodes.len() + implied.len() - 1)
                    }
                }
            }
        }
    };
    let (from, to) = (endpoint(&e.source)?, endpoint(&e.destination)?);
    drop(endpoint);
    let (src, dst) = match e.direction {
        ast::EdgeDirection::Right => (from, to),
        ast::EdgeDirection::Left => (to, from),
        ast::EdgeDirection::Undirected => return Err(unsupported("GH02")),
        _ => return Err(unsupported("G043")),
    };
    g.nodes.extend(implied);
    Ok(EdgeType {
        label,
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
