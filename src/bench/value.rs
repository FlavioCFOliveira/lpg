//! Value encoding and decoding (TS-21; rmp #122): the record encoding of
//! a node or edge (labels and properties, the value of its tree entry)
//! and the order-preserving key encoding of values (index keys). Keys are
//! compared and never decoded, so there is no decoding of them.
//!
//! The operations of the numeric types (rmp #599): arithmetic, comparison,
//! `CAST` and `IS TYPED`, as the executor calls them.

use std::collections::BTreeSet;

use crate::error::Error;
use crate::query::expr::{self, ArithOp, CmpOp};
use crate::types::temporal::Zone;
use crate::types::value_type::{DecimalType, Elements, IntType, Length, TypeKind, ValueType};
use crate::types::{Value, cast, key, record};

/// Why a record could not be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooLarge;

impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a count, a length or a value outside the record encoding")
    }
}

impl std::error::Error for TooLarge {}

/// Appends the record of `labels` and `props` (key token, value) to
/// `out`; labels and keys are sorted, a repeated key keeps its last value.
///
/// # Errors
///
/// [`TooLarge`] for a count or length over 2³² − 1, or a value outside
/// the domain the decoder accepts.
pub fn encode_record(
    labels: &[u64],
    props: &[(u64, Value)],
    out: &mut Vec<u8>,
) -> Result<(), TooLarge> {
    record::encode(labels, props, out).map_err(|_| TooLarge)
}

/// Labels, and properties as (key token, value).
pub type Decoded = (Vec<u64>, Vec<(u64, Value)>);

/// The labels and properties of the record `b`; `None` for a malformed
/// record.
#[must_use]
pub fn decode_record(b: &[u8]) -> Option<Decoded> {
    record::decode(b)
}

/// Appends the order-preserving key encoding of `v` to `out` (index keys:
/// byte order equals value order).
pub fn encode_key(v: &Value, out: &mut Vec<u8>) {
    key::encode(v, out);
}

/// An arithmetic operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arith {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
}

/// `a op b`, as an expression of a statement computes it.
///
/// # Errors
///
/// The data exceptions of the operator.
pub fn arith(op: Arith, a: &Value, b: &Value) -> Result<Value, Error> {
    let op = match op {
        Arith::Add => ArithOp::Add,
        Arith::Sub => ArithOp::Sub,
        Arith::Mul => ArithOp::Mul,
        Arith::Div => ArithOp::Div,
    };
    expr::arith(op, a, b)
}

/// Whether `a < b` is TRUE.
#[must_use]
pub fn less(a: &Value, b: &Value) -> bool {
    expr::compare(CmpOp::Lt, a, b) == Value::Bool(true)
}

/// A numeric or character string value type.
#[derive(Debug, Clone)]
pub struct Type(ValueType);

impl Type {
    /// `STRING`.
    #[must_use]
    pub fn string() -> Type {
        Type(TypeKind::String(Length::ANY).into())
    }

    /// The signed integer type of `bits` bits.
    #[must_use]
    pub fn int(bits: u16) -> Type {
        Type(
            TypeKind::Int(IntType {
                signed: true,
                bits,
                precision: None,
            })
            .into(),
        )
    }

    /// `DECIMAL(precision, scale)`.
    #[must_use]
    pub fn decimal(precision: u16, scale: u16) -> Type {
        Type(TypeKind::Decimal(Some(DecimalType { precision, scale })).into())
    }

    /// The approximate numeric type of `bits` bits.
    #[must_use]
    pub fn float(bits: u16) -> Type {
        Type(TypeKind::Float(bits).into())
    }

    /// `v IS TYPED` this type.
    #[must_use]
    pub fn holds(&self, v: &Value) -> bool {
        self.0.accepts(v)
    }

    /// `CAST(v AS` this type `)`.
    ///
    /// # Errors
    ///
    /// The data exceptions of the conversion.
    pub fn cast(&self, v: Value) -> Result<Value, Error> {
        cast::cast(v, &self.0, &mut Alone)
    }
}

/// A conversion outside a statement: without a memory account, and without
/// a session, which only conversions of times read.
struct Alone;

/// No graph: a number and a string refer to no element.
impl Elements for Alone {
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

impl cast::Site for Alone {
    fn charge(&mut self, _: u64) -> Result<(), Error> {
        Ok(())
    }
    fn truncated(&mut self) {}
    fn now(&self) -> jiff::Timestamp {
        jiff::Timestamp::now()
    }
    fn zone(&self) -> Result<Zone, Error> {
        Err(crate::api::internal("a time zone read without a session"))
    }
}
