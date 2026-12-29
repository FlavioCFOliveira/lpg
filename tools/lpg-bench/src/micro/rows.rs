//! The row path of the executor (rmp #524): projection, filter and `LIMIT`
//! over a list, without a graph, so that nothing but the operators, the
//! expressions and the result stream is measured. These are the operators
//! that rmp #523 changes to return the rows before an error; no row fails
//! here, so the same file measures lpg before and after that change.
//!
//! | Case | Statement after `FOR i IN $l` |
//! |---|---|
//! | `project` | `RETURN i * 2 + 1 AS x` |
//! | `filter` | `FILTER i < $k RETURN i AS x`, which keeps half of the rows |
//! | `filter_project` | `FILTER i < $k RETURN i * 2 + 1 AS x` |
//! | `limit` | `RETURN i * 2 + 1 AS x LIMIT 10` |
//! | `filter_limit` | `FILTER i < $k RETURN i * 2 + 1 AS x LIMIT 10` |
//!
//! `rows:N` (default 10 000) is the length of the list, a fixed permutation
//! of `0..N`: more than a batch of the executor (1 024 rows). One operation is
//! one statement, read to its end. Every batch checks the number of rows and
//! a digest of them in order against the same computation in Rust.

use lpg::{Database, Parameters, Session, Value};

use super::queries::{open, rows};
use super::{Bench, Cx, Done, OrFail, Params, expect_eq, wrong};
use crate::task::TaskError;

/// What `LIMIT` takes.
const LIMIT: usize = 10;

pub(super) fn make(name: &str, p: &mut Params) -> Option<Result<Box<dyn Bench>, String>> {
    (name == "query.rows").then(|| RowsBench::new(p).map(|b| Box::new(b) as Box<dyn Bench>))
}

struct RowsBench {
    case: &'static str,
    rows: i64,
    gql: String,
    params: Parameters,
    /// The rows of one statement and their digest.
    want: (u64, u64),
    // The session goes before the database.
    session: Option<Session>,
    db: Option<Database>,
}

/// The digest of the rows so far and one more.
fn fold(digest: u64, x: i64) -> u64 {
    digest
        .wrapping_mul(0x0100_0000_01b3)
        .wrapping_add(x.cast_unsigned())
        .wrapping_add(1)
}

/// `0..n` in a fixed order without a pattern of the length of a batch.
fn permuted(n: i64) -> Vec<i64> {
    // A prime above every `n` allowed has no factor in common with it.
    (0..n).map(|i| i * 1_000_003 % n).collect()
}

impl RowsBench {
    fn new(p: &mut Params) -> Result<RowsBench, String> {
        let case = p.choice(
            "case",
            &[
                "project",
                "filter",
                "filter_project",
                "limit",
                "filter_limit",
            ],
            "project",
        )?;
        let rows = p.get("rows", 10_000i64)?;
        if !(100..=1_000_000).contains(&rows) {
            return Err(format!("parameter rows:{rows}: from 100 to 1000000"));
        }
        let filter = if case.starts_with("filter") {
            "FILTER i < $k "
        } else {
            ""
        };
        let item = if case == "filter" { "i" } else { "i * 2 + 1" };
        let limit = if case.ends_with("limit") {
            format!(" LIMIT {LIMIT}")
        } else {
            String::new()
        };
        Ok(RowsBench {
            case,
            rows,
            gql: format!("FOR i IN $l {filter}RETURN {item} AS x{limit}"),
            params: Parameters::new(),
            want: (0, 0),
            session: None,
            db: None,
        })
    }

    /// The rows of the case, computed here.
    fn reference(&self, list: &[i64]) -> Vec<i64> {
        let filtered = self.case.starts_with("filter");
        let kept = list.iter().filter(|i| !filtered || **i < self.rows / 2);
        let of = |i: &i64| if self.case == "filter" { *i } else { i * 2 + 1 };
        let take = if self.case.ends_with("limit") {
            LIMIT
        } else {
            usize::MAX
        };
        kept.map(of).take(take).collect()
    }
}

/// Runs `gql` to its end: its rows and their digest.
async fn digest(s: &Session, gql: &str, p: &Parameters) -> Result<(u64, u64), TaskError> {
    let mut stream = s.execute(gql, p.clone()).await.or_fail(gql)?;
    let (mut n, mut digest) = (0, 0);
    while let Some(row) = stream.next().await.or_fail(gql)? {
        let [Value::Int(x)] = row.as_slice() else {
            return Err(wrong(format!("{gql}: a row {row:?}")));
        };
        (n, digest) = (n + 1, fold(digest, *x));
    }
    Ok((n, digest))
}

impl Drop for RowsBench {
    fn drop(&mut self) {
        drop(self.session.take());
        drop(self.db.take());
    }
}

impl Bench for RowsBench {
    fn publish_metrics(&self) {
        super::publish_database(self.db.as_ref());
    }

    /// A batch reads a parameter and changes nothing.
    fn reusable(&self) -> bool {
        true
    }

    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError> {
        let (db, sess) = open(cx)?;
        let list = permuted(self.rows);
        let values: Vec<Value> = list.iter().map(|i| Value::Int(*i)).collect();
        self.params
            .insert("l".to_owned(), Value::List(values.into()));
        if self.case.starts_with("filter") {
            self.params
                .insert("k".to_owned(), Value::Int(self.rows / 2));
        }
        let want = self.reference(&list);
        self.want = (
            want.len() as u64,
            want.iter().fold(0, |digest, x| fold(digest, *x)),
        );
        let want: Vec<Vec<Value>> = want.into_iter().map(|x| vec![Value::Int(x)]).collect();
        let (got, _) = cx
            .run
            .block_on(rows(&sess, &self.gql, self.params.clone()))?;
        if got != want {
            return Err(wrong(format!(
                "{}: {} rows, not the {} of the reference",
                self.case,
                got.len(),
                want.len()
            )));
        }
        self.db = Some(db);
        self.session = Some(sess);
        let (n, digest) = self.want;
        Ok(format!("{}: {n} rows, digest {digest:016x}", self.case))
    }

    fn run(&mut self, cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        let sess = self
            .session
            .as_ref()
            .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
        let mut right = 0;
        cx.run.block_on(async {
            for _ in 0..batch {
                right += u64::from(digest(sess, &self.gql, &self.params).await? == self.want);
            }
            Ok::<_, TaskError>(())
        })?;
        Ok(Done {
            ops: batch,
            result: right,
        })
    }

    fn after(&mut self, _: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        expect_eq(
            &format!("{} results equal to the reference", self.case),
            done.result,
            batch,
        )
    }
}
