//! The messages of the client: requests to bytes and answers from bytes
//! (<https://neo4j.com/docs/bolt/current/bolt/message/>, read 2026-12-24).

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use tokio::sync::oneshot;

use super::{ClientError, Failure};
use crate::api::Parameters;
use crate::bolt::packstream::{self as ps, Item, Limits, Reader};
use crate::bolt::value::{self, Data};
use crate::bolt::{Version, WireError, tag};
use crate::query::exec::refused;
use crate::sync::Arc;
use crate::types::Value;
use crate::types::limits::{self, Refused};
use crate::workers;

/// From this size on, a message is encoded or decoded on the worker pool,
/// so that it does not hold a thread of the caller's runtime for long.
pub(super) const LARGE: usize = 64 << 10;

/// The entries of a dictionary to send.
pub(super) type Extra = Vec<(&'static str, Value)>;

/// The entries of a dictionary received.
pub(super) type Fields = Vec<(Arc<str>, Data)>;

pub(super) fn text(s: &str) -> Value {
    Value::String(Arc::from(s))
}

pub(super) fn record(entries: &Parameters) -> Value {
    let all = entries.iter().map(|(k, v)| (Arc::from(&**k), v.clone()));
    Value::Record(all.collect())
}

/// Runs `f` on the worker pool, or here if it has no threads. `f` waits for
/// nothing, as the pool requires.
pub(super) async fn offload<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let Some(pool) = workers::pool() else {
        return f();
    };
    let (tx, rx) = oneshot::channel();
    // The result of a caller that is gone is dropped.
    pool.spawn(move || drop(tx.send(catch_unwind(AssertUnwindSafe(f)))));
    match rx.await.expect("the task sends its result, a panic too") {
        Ok(v) => v,
        Err(panic) => resume_unwind(panic),
    }
}

fn encode(out: &mut Vec<u8>, v: &Value, version: Version) -> Result<(), ClientError> {
    let left = Limits::AUTHENTICATED.message.saturating_sub(out.len());
    value::encode(out, v, version, None, left).map_err(|e| ClientError::Request(e.into()))
}

/// The message `tag` with one dictionary.
///
/// # Errors
///
/// [`ClientError::Request`] for a value that cannot be sent.
pub(super) fn with(tag: u8, extra: Extra, version: Version) -> Result<Vec<u8>, ClientError> {
    let v = dictionary(extra);
    limits::enter(&v, limits::MAX_BYTES)
        .map_err(|r| ClientError::Request(refused("the options", r)))?;
    let mut out = Vec::new();
    ps::structure(&mut out, tag, 1);
    encode(&mut out, &v, version)?;
    Ok(out)
}

fn dictionary(extra: Extra) -> Value {
    Value::Record(extra.into_iter().map(|(k, v)| (Arc::from(k), v)).collect())
}

/// The message `tag` without fields.
pub(super) fn bare(tag: u8) -> Vec<u8> {
    let mut out = Vec::new();
    ps::structure(&mut out, tag, 0);
    out
}

/// `PULL` or `DISCARD` of the next `n` records of the last statement, or of
/// all with -1.
pub(super) fn fetch(tag: u8, n: i64) -> Vec<u8> {
    let mut out = Vec::new();
    ps::structure(&mut out, tag, 1);
    // A dictionary of one entry, whose key has one byte.
    out.extend([0xA1, 0x81, b'n']);
    ps::int(&mut out, n);
    out
}

/// `RUN`.
///
/// # Errors
///
/// As [`with`].
pub(super) async fn run(
    text: &str,
    params: &Parameters,
    extra: Extra,
    version: Version,
) -> Result<Vec<u8>, ClientError> {
    let extra = dictionary(extra);
    match check_run(text, params, &extra, LARGE as u64) {
        Ok(()) => encode_run(text, params, &extra, version),
        Err((_, Refused::Bytes)) => {
            // The clone shares the content of the values.
            let (text, params) = (text.to_owned(), params.clone());
            offload(move || {
                check_run(&text, &params, &extra, limits::MAX_BYTES).map_err(cannot)?;
                encode_run(&text, &params, &extra, version)
            })
            .await
        }
        Err(e) => Err(cannot(e)),
    }
}

fn cannot((what, r): (String, Refused)) -> ClientError {
    ClientError::Request(refused(&what, r))
}

/// Checks that the parts of a `RUN` may be sent and have at most `left`
/// bytes together. The walk stops at the limit.
fn check_run(
    text: &str,
    params: &Parameters,
    extra: &Value,
    mut left: u64,
) -> Result<(), (String, Refused)> {
    left = left
        .checked_sub(text.len() as u64)
        .ok_or_else(|| ("the statement".to_owned(), Refused::Bytes))?;
    for (name, v) in params {
        let what = || format!("the parameter ${name}");
        left = left
            .checked_sub(name.len() as u64)
            .ok_or_else(|| (what(), Refused::Bytes))?;
        left -= limits::enter(v, left).map_err(|r| (what(), r))?;
    }
    limits::enter(extra, left)
        .map(drop)
        .map_err(|r| ("the options".to_owned(), r))
}

fn encode_run(
    text: &str,
    params: &Parameters,
    extra: &Value,
    version: Version,
) -> Result<Vec<u8>, ClientError> {
    let wire = |e: WireError| ClientError::Request(e.into());
    let mut out = Vec::new();
    ps::structure(&mut out, tag::RUN, 3);
    ps::string(&mut out, text).map_err(wire)?;
    ps::map(&mut out, params.len()).map_err(wire)?;
    for (name, v) in params {
        ps::string(&mut out, name).map_err(wire)?;
        encode(&mut out, v, version)?;
    }
    encode(&mut out, extra, version)?;
    Ok(out)
}

/// An answer of the server.
#[derive(Debug)]
pub(super) enum Reply {
    Success(Fields),
    /// A record, which [`values`] reads.
    Record,
    Ignored,
    Failure(Box<Failure>),
}

/// Whether `message` is a `RECORD`.
pub(super) fn is_record(message: &[u8]) -> bool {
    message.get(1) == Some(&tag::RECORD)
}

/// Reads an answer, but not the values of a record.
pub(super) fn reply(mut r: Reader<'_>) -> Result<Reply, WireError> {
    let reply = match r.message()? {
        (tag::RECORD, 1) => return Ok(Reply::Record),
        (tag::SUCCESS, 1) => Reply::Success(fields(&mut r)?),
        (tag::FAILURE, 1) => Reply::Failure(Box::new(failure(fields(&mut r)?))),
        (tag::IGNORED, 0) => Reply::Ignored,
        _ => return Err(WireError::Malformed("an answer that Bolt does not define")),
    };
    r.leave();
    r.finish()?;
    Ok(reply)
}

/// The values of a record.
pub(super) fn values(mut r: Reader<'_>) -> Result<Vec<Data>, WireError> {
    r.message()?;
    let Item::List(n) = r.item()? else {
        return Err(WireError::Malformed("a record that is not a list"));
    };
    r.enter()?;
    r.charge(n.saturating_mul(size_of::<Data>()))?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(r.data()?);
    }
    r.leave();
    r.leave();
    r.finish()?;
    Ok(out)
}

fn fields(r: &mut Reader<'_>) -> Result<Fields, WireError> {
    entries(r.data()?).ok_or(WireError::Malformed("metadata that is not a dictionary"))
}

/// The entries of a dictionary.
fn entries(d: Data) -> Option<Fields> {
    match d {
        Data::Map(m) => Some(m),
        Data::Value(Value::Record(r)) => Some(
            r.iter()
                .map(|(k, v)| (Arc::clone(k), Data::Value(v.clone())))
                .collect(),
        ),
        _ => None,
    }
}

pub(super) fn get<'a>(fields: &'a [(Arc<str>, Data)], key: &str) -> Option<&'a Value> {
    fields.iter().find_map(|(k, v)| match v {
        Data::Value(v) if **k == *key => Some(v),
        _ => None,
    })
}

pub(super) fn get_text(fields: &[(Arc<str>, Data)], key: &str) -> Option<Arc<str>> {
    match get(fields, key) {
        Some(Value::String(s)) => Some(Arc::clone(s)),
        _ => None,
    }
}

/// Bolt 5.7 renamed `code` and added the other fields. What is missing or
/// of another type is left out: the failure itself must not be lost.
fn failure(mut fields: Fields) -> Failure {
    let mut take = |key: &str| {
        let at = fields.iter().position(|(k, _)| **k == *key)?;
        entries(fields.swap_remove(at).1)
    };
    // The depth of a message bounds the recursion.
    let cause = take("cause").map(|c| Box::new(failure(c)));
    let diagnostic_record = take("diagnostic_record").unwrap_or_default();
    Failure {
        code: get_text(&fields, "neo4j_code").or_else(|| get_text(&fields, "code")),
        gql_status: get_text(&fields, "gql_status"),
        message: get_text(&fields, "message").unwrap_or_default(),
        description: get_text(&fields, "description"),
        diagnostic_record,
        cause,
    }
}

/// The names of the columns, in the answer to `RUN`.
pub(super) fn columns(fields: &[(Arc<str>, Data)]) -> Result<Arc<[Arc<str>]>, WireError> {
    const BAD: WireError = WireError::Malformed("an answer to RUN without its fields");
    let Some(Value::List(l)) = get(fields, "fields") else {
        return Err(BAD);
    };
    l.iter()
        .map(|v| match v {
            Value::String(s) => Ok(Arc::clone(s)),
            _ => Err(BAD),
        })
        .collect()
}
