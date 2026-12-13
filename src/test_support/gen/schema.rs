//! Seeded index and constraint schemas valid for a generated graph (TS-30
//! Generators; rmp #103).
//!
//! Each [`SchemaSpec`] is one call of [`crate::Session::create_index`] or
//! [`crate::Session::create_constraint`] that must succeed on the graph it
//! was drawn for: the data cannot violate it, since every candidate is
//! derived from the graph's values (Turso's `sql_generation` draws a
//! `CREATE INDEX` from the columns of a table it knows the same way;
//! Turso @ `1ce6968`, MIT, `sql_generation/generation/query.rs`,
//! `ArbitraryFrom<&Table> for CreateIndex`, studied only).
//!
//! * Indexes of every [`IndexKind`]: single-property, range and composite
//!   indexes on any label or edge type and property keys; point indexes
//!   on `p12`, the point kind of [`super::values::property_value`];
//!   lookup indexes on nodes or edges.
//! * Constraints of every [`ConstraintKind`]: uniqueness, existence and
//!   node keys on `uid` (nodes) and `eid` (edges), which number the
//!   elements; property types on a label or edge type and key whose values
//!   are all of the property types of a closed union (scalars and
//!   non-empty lists of one property type).

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::graph::Graph;
use crate::api::{ConstraintKind, Entity, IndexKind, TypeSpec};
use crate::index::PropertyType;
use crate::types::Value;

/// What a [`SchemaSpec`] creates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SchemaObject {
    /// An index.
    Index(IndexKind),
    /// A constraint.
    Constraint(ConstraintKind),
}

/// One index or constraint of a graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SchemaSpec {
    /// The index or constraint kind.
    pub(crate) object: SchemaObject,
    /// Nodes or edges.
    pub(crate) entity: Entity,
    /// The label or edge type; empty for a lookup index.
    pub(crate) label: String,
    /// The property keys.
    pub(crate) properties: Vec<String>,
}

impl SchemaSpec {
    /// Its variant, as the coverage tests count it: the kind and entity.
    #[must_use]
    pub(crate) fn variant(&self) -> String {
        let kind = match &self.object {
            SchemaObject::Index(k) => format!("{k:?} index"),
            SchemaObject::Constraint(ConstraintKind::PropertyType(_)) => {
                "PropertyType constraint".to_owned()
            }
            SchemaObject::Constraint(k) => format!("{k:?} constraint"),
        };
        format!("{kind} on {:?}", self.entity)
    }
}

/// Every variant [`SchemaSpec::variant`] reports: each index kind and each
/// constraint kind on nodes and edges, except a node key on edges (a node
/// key constrains nodes only, FR-IDX-002).
pub(crate) const VARIANTS: [&str; 17] = [
    "SingleProperty index on Node",
    "SingleProperty index on Relationship",
    "Composite index on Node",
    "Composite index on Relationship",
    "Lookup index on Node",
    "Lookup index on Relationship",
    "Range index on Node",
    "Range index on Relationship",
    "Point index on Node",
    "Point index on Relationship",
    "Unique constraint on Node",
    "Unique constraint on Relationship",
    "Exists constraint on Node",
    "Exists constraint on Relationship",
    "PropertyType constraint on Node",
    "PropertyType constraint on Relationship",
    "NodeKey constraint on Node",
];

/// The properties of one element.
type Props = Vec<(String, Value)>;

/// The element sets of `g` by label (nodes) or edge type (edges): each
/// name with the properties of its elements, sorted by name.
fn groups(g: &Graph, entity: Entity) -> Vec<(String, Vec<&Props>)> {
    let mut by: std::collections::BTreeMap<String, Vec<&Props>> = std::collections::BTreeMap::new();
    match entity {
        Entity::Node => {
            for n in &g.0 {
                for l in &n.labels {
                    by.entry(l.clone()).or_default().push(&n.props);
                }
            }
        }
        Entity::Relationship => {
            for e in &g.1 {
                by.entry(e.ty.clone()).or_default().push(&e.props);
            }
        }
    }
    by.into_iter().collect()
}

/// The type of `v` in a property type constraint, `None` if no union
/// names it (an empty list, a list of mixed or unnamed types).
fn type_spec(v: &Value) -> Option<TypeSpec> {
    if let Value::List(items) = v {
        let first = PropertyType::of(items.first()?)?;
        return items
            .iter()
            .all(|i| PropertyType::of(i) == Some(first))
            .then_some(TypeSpec::ListOf(first));
    }
    PropertyType::of(v).map(TypeSpec::Of)
}

/// The property keys of the elements `els`, sorted.
fn keys(els: &[&Vec<(String, Value)>]) -> Vec<String> {
    let mut k: Vec<String> = els
        .iter()
        .flat_map(|p| p.iter().map(|(k, _)| k.clone()))
        .collect();
    k.sort();
    k.dedup();
    k
}

/// One spec valid for `g`, of a kind drawn uniformly among those `g`
/// allows; `None` for a graph with no element.
pub(crate) fn spec(rng: &mut ChaCha8Rng, g: &Graph) -> Option<SchemaSpec> {
    let entity = match (g.0.is_empty(), g.1.is_empty()) {
        (true, true) => return None,
        (false, true) => Entity::Node,
        (true, false) => Entity::Relationship,
        (false, false) => {
            if rng.random_bool(0.5) {
                Entity::Node
            } else {
                Entity::Relationship
            }
        }
    };
    let id = match entity {
        Entity::Node => "uid",
        Entity::Relationship => "eid",
    };
    let groups = groups(g, entity);
    // A lookup index needs no label, so it fits a graph whose nodes have
    // none; every other kind needs a label or type.
    if groups.is_empty() {
        return Some(SchemaSpec {
            object: SchemaObject::Index(IndexKind::Lookup),
            entity,
            label: String::new(),
            properties: Vec::new(),
        });
    }
    let (label, els) = &groups[rng.random_range(0..groups.len())];
    let all = keys(els);
    let pick_keys = |rng: &mut ChaCha8Rng, n: usize| -> Vec<String> {
        let mut k = all.clone();
        let mut out = Vec::new();
        while out.len() < n && !k.is_empty() {
            out.push(k.swap_remove(rng.random_range(0..k.len())));
        }
        out
    };
    let typed: Vec<(String, Vec<TypeSpec>)> = all
        .iter()
        .filter_map(|k| {
            let mut specs = Vec::new();
            for p in els.iter() {
                if let Some((_, v)) = p.iter().find(|(n, _)| n == k) {
                    let t = type_spec(v)?;
                    if !specs.contains(&t) {
                        specs.push(t);
                    }
                }
            }
            Some((k.clone(), specs))
        })
        .collect();
    let mut kinds: Vec<u8> = vec![0, 2, 3, 5, 6, 7];
    if all.len() >= 2 {
        kinds.push(1);
    }
    if all.iter().any(|k| k == "p12") {
        kinds.push(4);
    }
    if !typed.is_empty() {
        kinds.push(8);
    }
    if entity == Entity::Node {
        kinds.push(9);
    }
    let one = |o: SchemaObject, props: Vec<String>| SchemaSpec {
        object: o,
        entity,
        label: label.clone(),
        properties: props,
    };
    Some(match kinds[rng.random_range(0..kinds.len())] {
        0 => one(
            SchemaObject::Index(IndexKind::SingleProperty),
            pick_keys(rng, 1),
        ),
        1 => {
            let n = rng.random_range(2..=all.len().min(3));
            one(SchemaObject::Index(IndexKind::Composite), pick_keys(rng, n))
        }
        2 => SchemaSpec {
            object: SchemaObject::Index(IndexKind::Lookup),
            entity,
            label: String::new(),
            properties: Vec::new(),
        },
        3 => {
            let n = rng.random_range(1..=all.len().min(3));
            one(SchemaObject::Index(IndexKind::Range), pick_keys(rng, n))
        }
        4 => one(
            SchemaObject::Index(IndexKind::Point),
            vec!["p12".to_owned()],
        ),
        5 => one(
            SchemaObject::Constraint(ConstraintKind::Unique),
            vec![id.to_owned()],
        ),
        6 => one(
            SchemaObject::Constraint(ConstraintKind::Exists),
            vec![id.to_owned()],
        ),
        7 if entity == Entity::Node => one(
            SchemaObject::Constraint(ConstraintKind::NodeKey),
            vec![id.to_owned()],
        ),
        7 => one(
            SchemaObject::Constraint(ConstraintKind::Unique),
            vec![id.to_owned()],
        ),
        8 => {
            let (k, specs) = &typed[rng.random_range(0..typed.len())];
            one(
                SchemaObject::Constraint(ConstraintKind::PropertyType(specs.clone())),
                vec![k.clone()],
            )
        }
        _ => one(
            SchemaObject::Constraint(ConstraintKind::NodeKey),
            vec![id.to_owned()],
        ),
    })
}

/// Up to `n` specs valid for `g` together: duplicates of an earlier spec
/// are left out (an equal index or constraint is refused or redundant).
pub(crate) fn schema(rng: &mut ChaCha8Rng, g: &Graph, n: usize) -> Vec<SchemaSpec> {
    let mut out: Vec<SchemaSpec> = Vec::new();
    for _ in 0..n {
        if let Some(s) = spec(rng, g)
            && !out.contains(&s)
        {
            out.push(s);
        }
    }
    out
}
