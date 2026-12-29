//! The largest values (TS-21, rmp #411): how deep a value nests and how
//! many bytes it has when every shared part is counted each time it occurs.
//!
//! Comparing, ordering, encoding, printing and dropping a value recurse
//! once per level and visit every occurrence of a shared part, and a list
//! that holds one list twice, forty times over, has 2^40 parts in 2 KiB. The
//! two limits bound the stack and the time those walks take. They are
//! checked where a value enters (a parameter, the metadata of a transaction,
//! a row of a procedure or the value of a function: [`enter`]) and where an
//! expression builds a list or a record, so no value inside the
//! engine passes them: a value that is accepted can be spilled and read
//! back ([`super::record::ROW_DEPTH`] is above [`MAX_DEPTH`]).
//!
//! `serde_json` bounds the depth it reads the same way (`remaining_depth`,
//! 128, `src/de.rs`), as DuckDB bounds expressions
//! (`max_expression_depth`, 1 000); PostgreSQL bounds the size of a value to
//! 1 GiB (`MaxAllocSize`, `src/include/utils/memutils.h`).

use super::Value;
use crate::sync::Arc;

/// The most levels of a value: a scalar has none, a list or a record one
/// more than its deepest element. The parser's nesting limit
/// (`crate::query::parser::MAX_DEPTH`), so every literal that parses is a
/// value.
pub(crate) const MAX_DEPTH: usize = 256;

/// The most bytes of a value, shared parts counted at each occurrence.
pub(crate) const MAX_BYTES: u64 = 1 << 30;

const _: () = assert!(MAX_DEPTH < super::record::ROW_DEPTH as usize);

/// Why a value is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refused {
    /// More than [`MAX_DEPTH`] levels.
    Depth,
    /// More than the bytes allowed.
    Bytes,
    /// A path that does not alternate nodes and edges from a node to a
    /// node: an even number of elements.
    Path,
    /// A record with two fields of one name ([`enter`] only).
    Field,
}

/// Whether a name occurs twice in `names`.
pub(crate) fn repeats<'a>(names: impl ExactSizeIterator<Item = &'a str> + Clone) -> bool {
    // Few names are compared in pairs, which allocates nothing.
    if names.len() <= 8 {
        let mut rest = names;
        while let Some(n) = rest.next() {
            if rest.clone().any(|m| m == n) {
                return true;
            }
        }
        return false;
    }
    let mut all: Vec<&str> = names.collect();
    all.sort_unstable();
    all.windows(2).any(|w| w[0] == w[1])
}

/// The bytes of `v`, every occurrence of a shared part counted, if it
/// keeps to [`MAX_DEPTH`] levels and `max` bytes and every path in it is
/// well formed.
///
/// The recursion stops at the depth limit, and the walk at the byte limit
/// (an element is at least 24 bytes), so both are bounded for any `v`.
///
/// # Errors
///
/// The first limit it passes.
pub(crate) fn measure(v: &Value, max: u64) -> Result<u64, Refused> {
    walk_all::<false>(v, max)
}

/// [`measure`] for a value that enters the engine, whose records must also
/// have distinct field names: a record is a set of fields (ISO/IEC 39075,
/// GV45), and an expression reads the first of two of one name, so the
/// other value would be lost without notice (rmp #437; TS-21).
///
/// # Errors
///
/// As [`measure`]; [`Refused::Field`].
pub(crate) fn enter(v: &Value, max: u64) -> Result<u64, Refused> {
    walk_all::<true>(v, max)
}

fn walk_all<const FIELDS: bool>(v: &Value, max: u64) -> Result<u64, Refused> {
    fn walk<const FIELDS: bool>(
        v: &Value,
        depth: usize,
        bytes: &mut u64,
        max: u64,
    ) -> Result<(), Refused> {
        *bytes += 24
            + match v {
                Value::String(s) => 16 + s.len() as u64,
                Value::Bytes(b) => 16 + b.len() as u64,
                Value::Path(p) => {
                    if p.len().is_multiple_of(2) {
                        return Err(Refused::Path);
                    }
                    16 + 8 * p.len() as u64
                }
                Value::Point(_) => 32,
                Value::ZonedDateTime(_) => 96,
                Value::List(_) | Value::Record(_) => 16,
                Value::Table(t) => t.bytes(),
                _ => 0,
            };
        if *bytes > max {
            return Err(Refused::Bytes);
        }
        if matches!(v, Value::List(_) | Value::Record(_)) && depth == MAX_DEPTH {
            return Err(Refused::Depth);
        }
        match v {
            Value::List(l) => l
                .iter()
                .try_for_each(|x| walk::<FIELDS>(x, depth + 1, bytes, max)),
            Value::Record(r) => {
                if FIELDS && repeats(r.iter().map(|(n, _)| &**n)) {
                    return Err(Refused::Field);
                }
                r.iter().try_for_each(|(n, x)| {
                    *bytes += 16 + n.len() as u64;
                    walk::<FIELDS>(x, depth + 1, bytes, max)
                })
            }
            _ => Ok(()),
        }
    }
    let mut bytes = 0;
    walk::<FIELDS>(v, 0, &mut bytes, max)?;
    Ok(bytes)
}

/// Drops `v` without recursion, however deep it nests: the parts that only
/// `v` holds are taken out of it, level by level. A part that is also held
/// elsewhere is left to its other holder.
pub(crate) fn discard(v: Value) {
    fn take(v: &mut Value, out: &mut Vec<Value>) {
        if matches!(v, Value::List(_) | Value::Record(_)) {
            out.push(std::mem::replace(v, Value::Null));
        }
    }
    let mut left = vec![v];
    while let Some(mut v) = left.pop() {
        match &mut v {
            Value::List(l) => {
                if let Some(l) = Arc::get_mut(l) {
                    l.iter_mut().for_each(|x| take(x, &mut left));
                }
            }
            Value::Record(r) => {
                if let Some(r) = Arc::get_mut(r) {
                    r.iter_mut().for_each(|(_, x)| take(x, &mut left));
                }
            }
            _ => {}
        }
    }
}

/// The parameters of a request, or a transaction's metadata, dropped by
/// [`discard`]: the application may nest them deeper than the engine
/// accepts, and dropping them must not overflow the stack of the thread that
/// refuses them. A public call wraps them before it makes its future, which
/// may be dropped before its first poll.
///
/// More than [`FEW`] values are dropped on a thread of the crate, since the
/// last holder may be a task on the application's runtime.
#[derive(Debug)]
pub(crate) struct Given(pub(crate) std::collections::BTreeMap<String, Value>);

impl std::ops::Deref for Given {
    type Target = std::collections::BTreeMap<String, Value>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for Given {
    fn drop(&mut self) {
        let rest = Rest(std::mem::take(&mut self.0));
        if rest.many() {
            crate::api::dispose(rest);
        }
    }
}

/// The values that a [`Given`] drops where it is dropped: less than 1 ms of
/// work (about 170 ns each, rmp #512).
const FEW: usize = 4096;

/// What a [`Given`] held.
struct Rest(std::collections::BTreeMap<String, Value>);

impl Rest {
    /// Whether it holds more than [`FEW`] values, at any depth. Looks at no
    /// more than that.
    fn many(&self) -> bool {
        fn nested(v: &Value) -> bool {
            matches!(v, Value::List(_) | Value::Record(_))
        }
        let mut n = self.0.len();
        if n > FEW {
            return true;
        }
        let mut left: Vec<&Value> = self.0.values().filter(|v| nested(v)).collect();
        while let Some(v) = left.pop() {
            n += match v {
                Value::List(l) => l.len(),
                Value::Record(r) => r.len(),
                _ => 0,
            };
            if n > FEW {
                return true;
            }
            match v {
                Value::List(l) => left.extend(l.iter().filter(|v| nested(v))),
                Value::Record(r) => left.extend(r.iter().map(|(_, v)| v).filter(|v| nested(v))),
                _ => {}
            }
        }
        false
    }
}

impl Drop for Rest {
    fn drop(&mut self) {
        while let Some((_, v)) = self.0.pop_first() {
            discard(v);
        }
    }
}
