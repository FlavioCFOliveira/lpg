//! Value encoding and decoding (TS-21; rmp #122): the record encoding of
//! a node or edge (labels and properties, the value of its tree entry)
//! and the order-preserving key encoding of values (index keys).

use crate::types::{Value, key, record};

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
