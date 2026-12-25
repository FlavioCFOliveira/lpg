//! Value types: from their syntax to their descriptor (rmp #555).
//!
//! [`Binder::value_type`] is the one conversion, and holds the feature gate
//! of every type: a family is switched on when its codes enter
//! [`crate::query::features::SUPPORTED`].

use super::Binder;
use super::catalog::{filler, invalid_reference};
use super::statements::rule;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::ast;
use crate::query::features::gate;
use crate::query::span::Spanned;
use crate::types::decimal::MAX_DIGITS;
use crate::types::value_type::{
    DecimalType, EdgeRefType, ElementType, Fields, IntType, Invalid, Length, TypeKind, UNBOUNDED,
    ValueType, fields,
};

/// The most characters, octets or elements a type can declare (IL013,
/// IL015).
const MAX_LENGTH: u64 = u32::MAX as u64;

/// The most digits that a precision declares (IL011): decimal digits that
/// INT256, UINT256 and DECIMAL hold whatever they are, and significand bits
/// of FLOAT256.
const INT_DIGITS: u64 = 76;
const UINT_DIGITS: u64 = 77;
const DECIMAL_DIGITS: u64 = MAX_DIGITS as u64;
const FLOAT_BITS: u64 = 237;

/// The 42001 error of a type that cannot be declared.
fn invalid(what: &str) -> Error {
    Error::new(codes::C42001, format!("invalid syntax: {what}"))
}

/// The error of a type that has no descriptor.
pub(super) fn invalid_descriptor(e: Invalid) -> Error {
    match e {
        Invalid::Repeated(n) => rule(&format!("the field '{n}' is declared twice")),
        Invalid::TooDeep => invalid("a value type that nests too deeply"),
    }
}

/// The value of an unsigned integer, 1 to `max`.
fn count(n: &Spanned<ast::UnsignedInteger>, what: &str, max: u64) -> Result<u64, Error> {
    let digits: String = n.0.digits.chars().filter(|c| *c != '_').collect();
    match u64::from_str_radix(&digits, n.0.radix) {
        Ok(v) if (1..=max).contains(&v) => Ok(v),
        _ => Err(invalid(&format!("{what} outside 1 to {max}"))),
    }
}

/// A length, whose minimum may be 0.
fn minimum(n: &Spanned<ast::UnsignedInteger>) -> Result<u64, Error> {
    if n.0.digits.chars().all(|c| matches!(c, '0' | '_')) {
        return Ok(0);
    }
    count(n, "a minimum length", MAX_LENGTH)
}

/// The lengths of a string type; `codes` are the features of a minimum, a
/// maximum and a fixed length.
fn length(
    kind: ast::StringTypeKind,
    min: Option<&Spanned<ast::UnsignedInteger>>,
    max: Option<&Spanned<ast::UnsignedInteger>>,
    codes: [&str; 3],
) -> Result<Length, Error> {
    if kind == ast::StringTypeKind::Fixed {
        gate(codes[2])?;
        // `CHAR` is `CHAR(1)`.
        let n = max.map_or(Ok(1), |n| count(n, "a fixed length", MAX_LENGTH))?;
        return Ok(Length {
            min: n,
            max: n,
            fixed: true,
        });
    }
    let min = match min {
        Some(n) => {
            gate(codes[0])?;
            minimum(n)?
        }
        None => 0,
    };
    let max = match max {
        Some(n) => {
            gate(codes[1])?;
            count(n, "a maximum length", MAX_LENGTH)?
        }
        None => UNBOUNDED,
    };
    if min > max {
        return Err(invalid("a minimum length above the maximum"));
    }
    Ok(Length {
        min,
        max,
        fixed: false,
    })
}

/// A numeric type, with its gate.
fn numeric(
    kind: ast::NumericKind,
    precision: Option<&Spanned<ast::UnsignedInteger>>,
    scale: Option<&Spanned<ast::UnsignedInteger>>,
) -> Result<TypeKind, Error> {
    use ast::IntegerWidth as W;
    use ast::NumericKind as N;
    let most = match kind {
        N::Integer { signed: true, .. } => INT_DIGITS,
        N::Integer { signed: false, .. } => UINT_DIGITS,
        N::Decimal => DECIMAL_DIGITS,
        _ => FLOAT_BITS,
    };
    let precision = precision
        .map(|p| count(p, "a precision", most).map(|p| p as u16))
        .transpose()?;
    let scale = match scale {
        None => None,
        Some(s) if s.0.digits.chars().all(|c| matches!(c, '0' | '_')) => Some(0),
        Some(s) => Some(count(s, "a scale", most)? as u16),
    };
    let (code, kind) = match kind {
        N::Integer { signed, width } => {
            let (code, bits) = match (signed, width) {
                (true, W::Regular) => (None, 64),
                (false, W::Regular) => (Some("GV08"), 64),
                (true, W::Small) => (Some("GV18"), 16),
                (false, W::Small) => (Some("GV05"), 16),
                (true, W::Big) => (Some("GV19"), 64),
                (false, W::Big) => (Some("GV10"), 64),
                (true, W::Bits(8)) => (Some("GV02"), 8),
                (false, W::Bits(8)) => (Some("GV01"), 8),
                (true, W::Bits(16)) => (Some("GV04"), 16),
                (false, W::Bits(16)) => (Some("GV03"), 16),
                (true, W::Bits(32)) => (Some("GV07"), 32),
                (false, W::Bits(32)) => (Some("GV06"), 32),
                (true, W::Bits(64)) => (Some("GV12"), 64),
                (false, W::Bits(64)) => (Some("GV11"), 64),
                (true, W::Bits(128)) => (Some("GV14"), 128),
                (false, W::Bits(128)) => (Some("GV13"), 128),
                (true, W::Bits(_)) => (Some("GV16"), 256),
                (false, W::Bits(_)) => (Some("GV15"), 256),
            };
            // The narrowest width that holds every number of `p` decimal
            // digits (zu @ `a821319` `crates/zu-query/src/value_type.rs`).
            let bits = match precision {
                Some(p) => {
                    gate("GV09")?;
                    [8u16, 16, 32, 64, 128]
                        .into_iter()
                        .find(|b| {
                            let bits = u32::from(*b) - u32::from(signed);
                            u32::from(p) <= bits * 30_103 / 100_000
                        })
                        .unwrap_or(256)
                }
                None => bits,
            };
            let t = IntType {
                signed,
                bits,
                precision,
            };
            (code, TypeKind::Int(t))
        }
        N::Decimal => {
            // Without a precision DECIMAL(38, 0), as in SQL and in zu.
            let t = DecimalType {
                precision: precision.unwrap_or(MAX_DIGITS),
                scale: scale.unwrap_or(0),
            };
            if t.scale > t.precision {
                return Err(invalid("a scale above the precision"));
            }
            (Some("GV17"), TypeKind::Decimal(Some(t)))
        }
        N::FloatBits(16) => (Some("GV20"), TypeKind::Float(16)),
        N::FloatBits(32) => (Some("GV21"), TypeKind::Float(32)),
        N::FloatBits(64) => (Some("GV24"), TypeKind::Float(64)),
        N::FloatBits(128) => (Some("GV25"), TypeKind::Float(128)),
        N::FloatBits(_) => (Some("GV26"), TypeKind::Float(256)),
        // The narrowest format with as many significand bits as the
        // precision asks (IEEE 754: 11, 24, 53, 113, 237).
        N::Float => match precision {
            None => (None, TypeKind::Float(64)),
            Some(p) => {
                let bits = match p {
                    ..=11 => 16,
                    12..=24 => 32,
                    25..=53 => 64,
                    54..=113 => 128,
                    _ => 256,
                };
                (Some("GV22"), TypeKind::Float(bits))
            }
        },
        N::Real => (Some("GV23"), TypeKind::Float(32)),
        N::Double => (Some("GV23"), TypeKind::Float(64)),
    };
    if let Some(c) = code {
        gate(c)?;
    }
    Ok(kind)
}

impl Binder<'_> {
    /// The descriptor of a value type.
    ///
    /// # Errors
    ///
    /// 42001 for a type of a feature that is not supported, or whose
    /// lengths cannot be declared; 42000 for a field declared twice; the
    /// errors of a graph type.
    pub(super) fn value_type(&mut self, t: &ast::ValueType) -> Result<ValueType, Error> {
        self.value_type_of(t)?.checked().map_err(invalid_descriptor)
    }

    fn value_type_of(&mut self, t: &ast::ValueType) -> Result<ValueType, Error> {
        use ast::ValueType as V;
        let (kind, not_null) = match t {
            V::Bool { not_null } => (TypeKind::Bool, not_null),
            V::CharacterString {
                kind,
                min_length,
                max_length,
                not_null,
            } => {
                let codes = ["GV30", "GV31", "GV32"];
                let l = length(*kind, min_length.as_ref(), max_length.as_ref(), codes)?;
                (TypeKind::String(l), not_null)
            }
            V::ByteString {
                kind,
                min_length,
                max_length,
                not_null,
            } => {
                gate("GV35")?;
                let codes = ["GV36", "GV37", "GV38"];
                let l = length(*kind, min_length.as_ref(), max_length.as_ref(), codes)?;
                (TypeKind::Bytes(l), not_null)
            }
            V::Numeric {
                kind,
                precision,
                scale,
                not_null,
            } => (
                numeric(*kind, precision.as_ref(), scale.as_ref())?,
                not_null,
            ),
            V::Temporal { kind, not_null } => {
                use ast::TemporalKind as T;
                let kind = match kind {
                    T::ZonedDatetime => TypeKind::ZonedDateTime,
                    T::LocalDatetime => TypeKind::LocalDateTime,
                    T::Date => TypeKind::Date,
                    T::ZonedTime => TypeKind::ZonedTime,
                    T::LocalTime => TypeKind::LocalTime,
                    T::DurationYearToMonth => TypeKind::YearToMonth,
                    T::DurationDayToSecond => TypeKind::DayToSecond,
                    T::Duration => TypeKind::Duration,
                };
                (kind, not_null)
            }
            V::AnyGraph { not_null } => {
                gate("GV60")?;
                (TypeKind::Graph(None), not_null)
            }
            V::Graph {
                graph_type,
                not_null,
            } => {
                gate("GV60")?;
                let g = self.at(graph_type.1, |b| b.graph_type(&graph_type.0))?;
                (TypeKind::Graph(Some(Box::new(g))), not_null)
            }
            V::BindingTable { fields, not_null } => {
                gate("GV61")?;
                (TypeKind::Table(self.field_types(fields)?), not_null)
            }
            V::AnyNode { not_null } => (TypeKind::Node(None), not_null),
            V::Node {
                node_type,
                not_null,
            } => {
                let n = &node_type.0;
                let t = self.element_type(n.name.as_ref(), n.filler.as_ref())?;
                (TypeKind::Node(Some(Box::new(t))), not_null)
            }
            V::AnyEdge { not_null } => (TypeKind::Edge(None), not_null),
            V::Edge {
                edge_type,
                not_null,
            } => {
                let t = self.at(edge_type.1, |b| b.edge_ref_type(&edge_type.0))?;
                (TypeKind::Edge(Some(Box::new(t))), not_null)
            }
            V::Null => {
                gate("GV71")?;
                (TypeKind::Null, &false)
            }
            V::Empty => {
                gate("GV72")?;
                (TypeKind::Nothing, &false)
            }
            V::Path { not_null } => {
                gate("GV55")?;
                (TypeKind::Path, not_null)
            }
            V::List {
                element,
                max_length,
                not_null,
                ..
            } => {
                gate("GV50")?;
                let t = match element {
                    Some(t) => self.at(t.1, |b| b.value_type_of(&t.0))?,
                    // ID004: a list of no known element type.
                    None => ValueType::ANY,
                };
                let max = match max_length {
                    Some(n) => count(n, "a maximum cardinality", MAX_LENGTH)?,
                    None => UNBOUNDED,
                };
                (TypeKind::List(Box::new(t), max), not_null)
            }
            V::Record { fields, not_null } => {
                gate("GV45")?;
                let fs = match fields {
                    None => {
                        gate("GV47")?;
                        None
                    }
                    Some(fs) => {
                        gate("GV46")?;
                        Some(self.field_types(fs)?)
                    }
                };
                (TypeKind::Record(fs), not_null)
            }
            V::AnyValue { not_null } => {
                gate("GV66")?;
                (TypeKind::Any, not_null)
            }
            V::PropertyValue { not_null } => {
                gate("GV68")?;
                (TypeKind::Property, not_null)
            }
            V::Union(members) => {
                gate("GV67")?;
                let mut ts = Vec::with_capacity(members.len());
                for Spanned(m, span) in members {
                    ts.push(self.at(*span, |b| b.value_type_of(m))?);
                }
                return Ok(ValueType::union(ts));
            }
        };
        let t = ValueType::from(kind);
        if *not_null {
            gate("GV90")?;
            Ok(t.not_null())
        } else {
            Ok(t)
        }
    }

    /// The types of the fields of a record or of the columns of a table.
    pub(super) fn field_types(
        &mut self,
        list: &[Spanned<ast::FieldType>],
    ) -> Result<Fields, Error> {
        let mut out = Vec::with_capacity(list.len());
        for Spanned(f, _) in list {
            let t = self.at(f.value_type.1, |b| b.value_type_of(&f.value_type.0))?;
            if matches!(t.kind(), TypeKind::Record(_)) {
                gate("GV48")?;
            }
            out.push((f.name.0.to_string(), t));
        }
        fields(out).map_err(invalid_descriptor)
    }

    /// The type of binding tables with the columns `types`.
    pub(super) fn table_type(
        &mut self,
        types: Vec<(String, ValueType)>,
        nullable: bool,
    ) -> Result<ValueType, Error> {
        let kind = TypeKind::Table(fields(types).map_err(invalid_descriptor)?);
        let t = ValueType::from(kind);
        let t = if nullable { t.or_null() } else { t.not_null() };
        t.checked().map_err(invalid_descriptor)
    }

    /// The labels and properties of an element reference type. Its name (GG20)
    /// is its label when it gives none, as in a graph type; else it says
    /// nothing about an element, which has labels and no type name.
    fn element_type(
        &mut self,
        name: Option<&Spanned<ast::Ident>>,
        f: Option<&Spanned<ast::TypeFiller>>,
    ) -> Result<ElementType, Error> {
        let (mut labels, props) = filler(self, f)?;
        if let Some(Spanned(n, _)) = name {
            gate("GG20")?;
            if labels.is_empty() {
                labels.insert(n.to_string());
            }
        }
        Ok(ElementType { labels, props })
    }

    fn edge_ref_type(&mut self, e: &ast::EdgeTypeSpec) -> Result<EdgeRefType, Error> {
        if e.directed == Some(false) || e.direction == ast::EdgeDirection::Undirected {
            gate("GH02")?;
        }
        let edge = self.element_type(e.name.as_ref(), e.filler.as_ref())?;
        let mut end = |r: &Spanned<ast::NodeTypeRef>| match &r.0 {
            // A value type declares no node type that a name could mean.
            ast::NodeTypeRef::Alias(a) => {
                Err(invalid_reference(&format!("no node type is named '{a}'")))
            }
            ast::NodeTypeRef::Filler(f) => self.element_type(None, f.as_ref()),
        };
        let (from, to) = (end(&e.source)?, end(&e.destination)?);
        let (directed, src, dst) = match e.direction {
            ast::EdgeDirection::Right => (e.directed != Some(false), from, to),
            // The parser gives the source first, whatever the arrow is.
            ast::EdgeDirection::Left => (e.directed != Some(false), from, to),
            _ => (false, from, to),
        };
        Ok(EdgeRefType {
            edge,
            directed,
            src,
            dst,
        })
    }
}
