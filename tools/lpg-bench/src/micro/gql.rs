//! GQL front-end micro-benchmarks (rmp #122): parse, bind and plan as
//! separate steps (`lpg::bench::gql`), on the SNB short reads of
//! [`super::queries`] over its SNB-shaped graph (`query:IS1..IS7`,
//! default IS7, the longest), and on one statement for each area of
//! `algs/gql/` (`query:paths`, `aggregation`, `composition`, `expressions`,
//! `types`, `frontend`, `catalog`; rmp #599). A catalog statement is run by
//! the executor as it is bound, so `gql.plan` refuses `query:catalog`.
//!
//! Binding and planning read the catalog in a transaction, so they run
//! inside an application procedure, `CALL micro.gql($n)`, that repeats the
//! step `n` = batch times in the statement's transaction (the pattern of
//! `lpg::bench::algo`, rmp #196). The measured time of a batch therefore
//! includes one `CALL` statement (its parse, bind, plan and transaction);
//! `gql.call` measures that statement with `n` = 0, for subtraction.
//! `gql.plan` binds once per `CALL`, before its `n` plans.
//!
//! | Benchmark | Operation | Result check |
//! |---|---|---|
//! | `gql.parse` | parse the statement (no transaction) | the syntax tree's digest equals `prepare`'s |
//! | `gql.bind` | bind the parsed statement | the bound program's digest equals `prepare`'s; `n` repetitions done |
//! | `gql.plan` | plan the bound statement | the plan's digest equals `prepare`'s; `n` repetitions done |
//! | `gql.call` | `CALL micro.gql(0)`: the procedure statement alone | 0 repetitions done |
//!
//! The recorded result check is the statement's rows, run through the
//! public API, as the SNB reference gives them: digests of internal
//! structures differ legitimately between two revisions, rows do not.

use std::hint::black_box;
use std::sync::Arc;

use lpg::bench::gql::{Parsed, bind, parse, parse_only, plan};
use lpg::proc::{Parameter, ReadContext, ReadProcedure, Rows, Signature};
use lpg::{Database, Error, Parameters, Session, Value};

use super::queries::{area_statements, open, rows, short_reads, snb_insert};
use super::{Bench, Cx, Done, OrFail, Params, expect_eq, fnv, wrong};
use crate::task::TaskError;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Parse,
    Bind,
    Plan,
    Call,
}

pub(super) fn make(name: &str, p: &mut Params) -> Option<Result<Box<dyn Bench>, String>> {
    let kind = match name {
        "gql.parse" => Kind::Parse,
        "gql.bind" => Kind::Bind,
        "gql.plan" => Kind::Plan,
        "gql.call" => Kind::Call,
        _ => return None,
    };
    Some(GqlBench::new(kind, p).map(|b| Box::new(b) as Box<dyn Bench>))
}

/// The procedure that runs the bind or plan step `n` times.
struct Steps {
    kind: Kind,
    parsed: Parsed,
    params: Parameters,
}

impl ReadProcedure for Steps {
    fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, Error> {
        let n = match args.first() {
            Some(Value::Int(n)) => u64::try_from(*n).unwrap_or(0),
            _ => 0,
        };
        let mut digest = 0u64;
        match self.kind {
            Kind::Bind => {
                for i in 0..n {
                    let b = bind(cx, black_box(&self.parsed))?;
                    if i + 1 == n {
                        digest = fnv(b.shape().as_bytes());
                    }
                    black_box(b);
                }
            }
            Kind::Plan => {
                let b = bind(cx, &self.parsed)?;
                for i in 0..n {
                    let p = plan(cx, black_box(&b), &self.params)?;
                    if i + 1 == n {
                        digest = fnv(p.shape().as_bytes());
                    }
                    black_box(p);
                }
            }
            Kind::Parse | Kind::Call => {}
        }
        let row = vec![
            Value::Int(i64::try_from(n).unwrap_or(i64::MAX)),
            Value::Int(i64::from_ne_bytes(digest.to_ne_bytes())),
        ];
        Ok(Box::new(std::iter::once(Ok(row))))
    }
}

struct GqlBench {
    kind: Kind,
    case: &'static str,
    text: String,
    session: Option<Session>,
    db: Option<Database>,
    digest: u64,
}

impl GqlBench {
    fn new(kind: Kind, p: &mut Params) -> Result<GqlBench, String> {
        let case = p.choice(
            "query",
            &[
                "IS1",
                "IS2",
                "IS3",
                "IS4",
                "IS5",
                "IS6",
                "IS7",
                "paths",
                "aggregation",
                "composition",
                "expressions",
                "types",
                "frontend",
                "catalog",
            ],
            "IS7",
        )?;
        if kind == Kind::Plan && case == "catalog" {
            return Err("a catalog statement has no plan: use gql.parse or gql.bind".to_owned());
        }
        Ok(GqlBench {
            kind,
            case,
            text: String::new(),
            session: None,
            db: None,
            digest: 0,
        })
    }

    /// `CALL micro.gql(n)`: the repetitions done and the digest.
    async fn call(sess: &Session, n: u64) -> Result<(u64, u64), TaskError> {
        let p: Parameters = [(
            "n".to_owned(),
            Value::Int(i64::try_from(n).unwrap_or(i64::MAX)),
        )]
        .into_iter()
        .collect();
        let (r, _) = rows(sess, "CALL micro.gql($n)", p).await?;
        match r.as_slice() {
            [row] => match row.as_slice() {
                [Value::Int(done), Value::Int(d)] => Ok((
                    u64::try_from(*done).unwrap_or(0),
                    u64::from_ne_bytes(d.to_ne_bytes()),
                )),
                _ => Err(wrong("micro.gql returned another row shape")),
            },
            _ => Err(wrong("micro.gql returned another row count")),
        }
    }
}

impl Drop for GqlBench {
    fn drop(&mut self) {
        drop(self.session.take());
        drop(self.db.take());
    }
}

impl Bench for GqlBench {
    fn publish_metrics(&self) {
        super::publish_database(self.db.as_ref());
    }

    /// rmp #269: a batch parses the statement text, or reads the database
    /// through `CALL micro.gql`, whose steps parse, bind and plan in
    /// memory; nothing a batch does changes the database or the text.
    fn reusable(&self) -> bool {
        true
    }

    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError> {
        let (db, sess) = open(cx)?;
        let (text, params, rows_digest, nrows) = cx.run.block_on(async {
            rows(&sess, &snb_insert(), Parameters::new()).await?;
            let (_, gql, params, want) = short_reads()?
                .into_iter()
                .map(|(case, gql, params, want)| (case, gql.to_owned(), params, want))
                .chain(area_statements())
                .find(|r| r.0 == self.case)
                .ok_or_else(|| wrong("an unknown statement"))?;
            let (r, _) = rows(&sess, &gql, params.clone()).await?;
            expect_eq(self.case, &r, &want)?;
            Ok::<_, TaskError>((gql, params, fnv(format!("{r:?}").as_bytes()), r.len()))
        })?;
        self.text = text;
        let parsed = parse(&self.text).or_fail("parse")?;
        let parse_digest = fnv(parsed.shape().as_bytes());
        if self.kind != Kind::Parse {
            db.register_procedure(
                Signature::new("micro.gql", vec![Parameter::new("n")], &["n", "digest"]),
                Arc::new(Steps {
                    kind: self.kind,
                    parsed,
                    params,
                }),
            )
            .or_fail("register micro.gql")?;
        }
        self.digest = match self.kind {
            Kind::Parse => parse_digest,
            _ => {
                let (a, b) = (
                    cx.run.block_on(Self::call(&sess, 1))?,
                    cx.run.block_on(Self::call(&sess, 1))?,
                );
                expect_eq("digest of two steps", a, b)?;
                a.1
            }
        };
        self.db = Some(db);
        self.session = Some(sess);
        // Rows, not internal digests: they must agree across revisions.
        Ok(format!(
            "{}: {nrows} rows as the SNB reference, digest {rows_digest:016x}",
            self.case
        ))
    }

    fn run(&mut self, cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        match self.kind {
            Kind::Parse => {
                for _ in 0..batch {
                    parse_only(black_box(&self.text)).or_fail("parse")?;
                }
                // The tree's digest is checked after the batch.
                Ok(Done {
                    ops: batch,
                    result: batch,
                })
            }
            Kind::Bind | Kind::Plan | Kind::Call => {
                let n = if self.kind == Kind::Call { 0 } else { batch };
                let sess = self
                    .session
                    .as_ref()
                    .ok_or_else(|| TaskError::Fatal("not prepared".into()))?;
                let (done, digest) = cx.run.block_on(Self::call(sess, n))?;
                if done != n {
                    return Err(wrong(format!("micro.gql did {done} steps of {n}")));
                }
                Ok(Done {
                    ops: batch,
                    result: digest,
                })
            }
        }
    }

    fn after(&mut self, _cx: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        match self.kind {
            Kind::Parse => {
                expect_eq("statements parsed", done.result, batch)?;
                let d = fnv(parse(&self.text).or_fail("parse")?.shape().as_bytes());
                expect_eq("syntax tree digest", d, self.digest)
            }
            Kind::Bind | Kind::Plan => expect_eq("step digest", done.result, self.digest),
            Kind::Call => expect_eq("digest of no step", done.result, 0),
        }
    }

    fn fixed_batch(&self) -> Option<u64> {
        // `CALL micro.gql(0)`: one statement per run.
        (self.kind == Kind::Call).then_some(1)
    }
}
