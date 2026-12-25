//! LDBC SNB Interactive v1 operations (TS-30 Benchmark framework, Suites,
//! `ldbc-snb/`; rmp #126).
//!
//! **Origin.** Ported from lpg's `src/test_support/datasets/ldbc_snb.rs`
//! (rmp #110; lpg's own code, MIT), which is `cfg(test)`: the operation
//! types, the deduction of a type from the keys of its JSON operation, the
//! renaming of the driver's keys to the GQL parameters (`params_of`), the
//! update stages, the result specs and their comparison (`compare`) and the
//! validation-file line. Those pieces port R-LDBCI
//! (`ldbc/ldbc_snb_interactive_v1_impls` @ `11db98c`, Apache-2.0) and the
//! driver (`ldbc/ldbc_snb_interactive_v1_driver` @ `v1.2.0`, Apache-2.0,
//! Copyright Linked Data Benchmark Council); the update-stream decoder is
//! ported from the driver's `workloads/interactive/
//! WriteEventStreamReaderRegex.java` (field positions of each
//! `EventDecoder*`). The GQL texts are the #110 translations, copied into
//! `algs/ldbc-snb/snb.tasks` with their source and licence; all 29 types are
//! translated since rmp #206.
//!
//! **Tasks.**
//!
//! | Task | Measured work | Check | Records |
//! |---|---|---|---|
//! | `SnbValidate(lines)` | the first `lines` lines of the validation file (0: all), in file order: each update in its transaction, each translated read compared with its expected result | the #110 comparison (rows in order, fields by kind, IC7 `minutesLatency` ±1, lists compared as the driver compares them, IC14's rows as a set with the weights in order); a difference is fatal | lines |
//! | `SnbOp(type)` | one read of `type` (`IS1` … `IS7`, `IC1` … `IC14`) with official parameters | the type's result columns; a checksum per type, validation line and data version, equal on every run; a read during which a write committed is not checked and is counted (`unchecked_reads`), as rmp #120's reads | 1 |
//! | `SnbOp(type, explain)` | `Session::explain` of the read: parse, bind and plan only | the plan is produced | 1 |
//! | `SnbUpdate` | the next update of the official update streams (`updateStream_0_0_person.csv`, `updateStream_0_0_forum.csv`, merged by scheduled start), in its transaction | each statement creates the nodes and edges its type creates | 1 |
//!
//! **Parameters** are the operations of the official validation file
//! (`validation_params-sf<scale>.csv`, made by the driver from the
//! substitution parameters; the dataset archives in the cache hold no
//! `substitution_parameters/` directory, measured 2026-12-13): the file
//! the benchmark manifest names, else the single
//! `prepared/extract/*-validation_params-sf<scale>.csv`, else the
//! property `snb.validation` (relative to `LPG_DATASETS_DIR`). Per type,
//! `tasks.per.category` operations are selected with the static seed
//! (`tasks.static.seed`, else the stream `snb/static`) and repeated
//! `task.repeat.count` times in an order shuffled with the run seed, as
//! `QueryMaker` selects queries; `source.forever` restarts the order. The
//! GQL of each category comes from `snb.tasks.file` (default `snb.tasks`,
//! relative to the algorithm file).
//!
//! Every write (`SnbValidate`'s updates, `SnbUpdate`) advances the run's
//! data version (rmp #120), so that no read check spans a change.
//!
//! **Updates** must run on one framework thread: the streams are applied
//! in order, once each, through one cursor per process; their end ends
//! `: *`.

use std::collections::BTreeMap;
use std::io::BufRead as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use lpg::{Parameters, Session, TransactionOptions, Value};
use rand::SeedableRng;
use rand::rngs::ChaCha8Rng;
use rand::seq::SliceRandom;
use serde_json::Value as J;

use super::{exactly_one, extract_dirs, fatal, int_of, source_part, text};
use crate::digest::{RowDigest, orders_rows};
use crate::run::PerfRunData;
use crate::task::{CheckItem, PerfTask, Registry, TaskCtx, TaskError, TaskSpec, no_params};

// ---------------------------------------------------------------------
// Operation types
// ---------------------------------------------------------------------

/// An operation type of the workload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OpType {
    /// Interactive complex read 1 to 14.
    Complex(u8),
    /// Interactive short read 1 to 7.
    Short(u8),
    /// Interactive update 1 to 8.
    Update(u8),
}

impl OpType {
    /// The specification's code: `IC1`, `IS1`, `IU1`.
    #[must_use]
    pub fn code(self) -> String {
        match self {
            OpType::Complex(n) => format!("IC{n}"),
            OpType::Short(n) => format!("IS{n}"),
            OpType::Update(n) => format!("IU{n}"),
        }
    }

    /// The type of a code.
    #[must_use]
    pub fn parse(code: &str) -> Option<OpType> {
        let (kind, n) = code.split_at(code.len().min(2));
        let n: u8 = n.parse().ok()?;
        match kind {
            "IC" if (1..=14).contains(&n) => Some(OpType::Complex(n)),
            "IS" if (1..=7).contains(&n) => Some(OpType::Short(n)),
            "IU" if (1..=8).contains(&n) => Some(OpType::Update(n)),
            _ => None,
        }
    }

    /// Whether this is a translated read (validated against the validation
    /// file): every read since rmp #206.
    #[must_use]
    pub fn translated_read(self) -> bool {
        read_spec(self).is_some()
    }
}

/// The operation type of an operation's JSON object, from its keys, as the
/// driver's Jackson `DEDUCTION` typing finds it (#110 `deduce`).
///
/// # Errors
///
/// A message naming the keys, when no type has them.
pub fn deduce(op: &serde_json::Map<String, J>) -> Result<OpType, String> {
    let has = |k: &str| op.contains_key(k);
    for n in 1..=12u8 {
        if has(&format!("personIdQ{n}")) {
            return Ok(OpType::Complex(n));
        }
    }
    if has("person1IdQ13StartNode") {
        return Ok(OpType::Complex(13));
    }
    if has("person1IdQ14StartNode") {
        return Ok(OpType::Complex(14));
    }
    for (n, key) in [
        (1u8, "personIdSQ1"),
        (2, "personIdSQ2"),
        (3, "personIdSQ3"),
        (4, "messageIdContent"),
        (5, "messageIdCreator"),
        (6, "messageForumId"),
        (7, "messageRepliesId"),
    ] {
        if has(key) {
            return Ok(OpType::Short(n));
        }
    }
    let ty = if has("personFirstName") {
        1
    } else if has("moderatorPersonId") {
        4
    } else if has("joinDate") {
        5
    } else if has("replyToPostId") {
        7
    } else if has("imageFile") {
        6
    } else if has("person1Id") {
        8
    } else if has("postId") {
        2
    } else if has("commentId") {
        3
    } else {
        let keys: Vec<&String> = op.keys().collect();
        return Err(format!("no operation type has the keys {keys:?}"));
    };
    Ok(OpType::Update(ty))
}

/// A JSON value as an lpg value: integers as `INT64`, other numbers as
/// `FLOAT64`, arrays as lists, objects as records (#110 `value_of`).
#[must_use]
pub fn value_of(j: &J) -> Value {
    match j {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => n
            .as_i64()
            .map_or_else(|| Value::Float(n.as_f64().unwrap_or(f64::NAN)), Value::Int),
        J::String(s) => text(s),
        J::Array(a) => Value::List(a.iter().map(value_of).collect::<Vec<_>>().into()),
        J::Object(o) => Value::Record(
            o.iter()
                .map(|(k, v)| (Arc::from(k.as_str()), value_of(v)))
                .collect::<Vec<_>>()
                .into(),
        ),
    }
}

/// The value of the first of `keys` that `op` has.
fn field<'a>(op: &'a serde_json::Map<String, J>, keys: &[&str]) -> Result<&'a J, String> {
    keys.iter()
        .find_map(|k| op.get(*k))
        .ok_or_else(|| format!("the operation has none of the keys {keys:?}"))
}

/// The milliseconds in a day: R-LDBCI adds days in GMT.
const DAY_MS: i64 = 86_400_000;

/// The parameters of the main statement of `ty` from its JSON object: the
/// driver's keys renamed to the GQL parameters, as R-LDBCI's
/// `CypherQueryStore.java` and `CypherDb.java` map them; IC3 and IC4 get
/// `endDate` = `startDate` + `durationDays` days (#110 `params_of`).
///
/// # Errors
///
/// A message naming the missing key.
pub fn params_of(ty: OpType, op: &serde_json::Map<String, J>) -> Result<Parameters, String> {
    let map = param_map(ty).ok_or_else(|| format!("{} has no translation", ty.code()))?;
    let mut p = Parameters::new();
    for (name, keys) in map {
        p.insert((*name).to_owned(), value_of(field(op, keys)?));
    }
    if matches!(ty, OpType::Complex(3 | 4)) {
        let start = field(op, &["startDate"])?
            .as_i64()
            .ok_or("startDate is not an integer")?;
        let days = field(op, &["durationDays"])?
            .as_i64()
            .ok_or("durationDays is not an integer")?;
        p.insert("endDate".to_owned(), Value::Int(start + days * DAY_MS));
    }
    Ok(p)
}

/// The GQL parameter names `params_of` makes for the main statement of
/// `category` (`IC1` … `IU8`), or for a stage of an update (`IU1_tags`, …:
/// its update's names and the element's); `None` for a category no SNB
/// task runs. For `run --check` (rmp #124).
#[must_use]
pub fn category_params(category: &str) -> Option<Vec<&'static str>> {
    let names = |ty: OpType| -> Option<Vec<&'static str>> {
        let mut v: Vec<&'static str> = param_map(ty)?.iter().map(|(n, _)| *n).collect();
        if matches!(ty, OpType::Complex(3 | 4)) {
            v.push("endDate");
        }
        Some(v)
    };
    if let Some(ty) = OpType::parse(category) {
        return names(ty);
    }
    (1..=8u8).find_map(|n| {
        let st = stages(n).0.iter().find(|st| st.category == category)?;
        let mut v = names(OpType::Update(n))?;
        match st.element {
            Element::Int(name) => v.push(name),
            Element::Organisation(year) => v.extend(["organisationId", year]),
        }
        Some(v)
    })
}

/// The GQL parameters of the main statement of `ty` and the driver's keys
/// each is read from (R-LDBCI's `CypherQueryStore.java` and
/// `CypherDb.java`); `None` for a type without a translation.
fn param_map(ty: OpType) -> Option<&'static [(&'static str, &'static [&'static str])]> {
    let map: &'static [(&'static str, &'static [&'static str])] = match ty {
        OpType::Complex(1) => &[("personId", &["personIdQ1"]), ("firstName", &["firstName"])],
        OpType::Complex(2) => &[("personId", &["personIdQ2"]), ("maxDate", &["maxDate"])],
        OpType::Complex(3) => &[
            ("personId", &["personIdQ3"]),
            ("countryXName", &["countryXName"]),
            ("countryYName", &["countryYName"]),
            ("startDate", &["startDate"]),
        ],
        OpType::Complex(4) => &[("personId", &["personIdQ4"]), ("startDate", &["startDate"])],
        OpType::Complex(5) => &[("personId", &["personIdQ5"]), ("minDate", &["minDate"])],
        OpType::Complex(6) => &[("personId", &["personIdQ6"]), ("tagName", &["tagName"])],
        OpType::Complex(7) => &[("personId", &["personIdQ7"])],
        OpType::Complex(8) => &[("personId", &["personIdQ8"])],
        OpType::Complex(9) => &[("personId", &["personIdQ9"]), ("maxDate", &["maxDate"])],
        OpType::Complex(10) => &[("personId", &["personIdQ10"]), ("month", &["month"])],
        OpType::Complex(11) => &[
            ("personId", &["personIdQ11"]),
            ("countryName", &["countryName"]),
            ("workFromYear", &["workFromYear"]),
        ],
        OpType::Complex(12) => &[
            ("personId", &["personIdQ12"]),
            ("tagClassName", &["tagClassName"]),
        ],
        OpType::Complex(13) => &[
            ("person1Id", &["person1IdQ13StartNode"]),
            ("person2Id", &["person2IdQ13EndNode"]),
        ],
        OpType::Complex(14) => &[
            ("person1Id", &["person1IdQ14StartNode"]),
            ("person2Id", &["person2IdQ14EndNode"]),
        ],
        OpType::Short(1) => &[("personId", &["personIdSQ1"])],
        OpType::Short(2) => &[("personId", &["personIdSQ2"])],
        OpType::Short(3) => &[("personId", &["personIdSQ3"])],
        OpType::Short(4) => &[("messageId", &["messageIdContent"])],
        OpType::Short(5) => &[("messageId", &["messageIdCreator"])],
        OpType::Short(6) => &[("messageId", &["messageForumId"])],
        OpType::Short(7) => &[("messageId", &["messageRepliesId"])],
        OpType::Update(1) => &[
            ("personId", &["personId"]),
            ("personFirstName", &["personFirstName"]),
            ("personLastName", &["personLastName"]),
            ("gender", &["gender"]),
            ("birthday", &["birthday"]),
            ("creationDate", &["creationDate"]),
            ("locationIP", &["locationIp", "locationIP"]),
            ("browserUsed", &["browserUsed"]),
            ("cityId", &["cityId"]),
            ("languages", &["languages"]),
            ("emails", &["emails"]),
        ],
        OpType::Update(2) => &[
            ("personId", &["personId"]),
            ("postId", &["postId"]),
            ("creationDate", &["creationDate"]),
        ],
        OpType::Update(3) => &[
            ("personId", &["personId"]),
            ("commentId", &["commentId"]),
            ("creationDate", &["creationDate"]),
        ],
        OpType::Update(4) => &[
            ("forumId", &["forumId"]),
            ("forumTitle", &["forumTitle"]),
            ("creationDate", &["creationDate"]),
            ("moderatorPersonId", &["moderatorPersonId"]),
        ],
        OpType::Update(5) => &[
            ("forumId", &["forumId"]),
            ("personId", &["personId"]),
            ("joinDate", &["joinDate"]),
        ],
        OpType::Update(6) => &[
            ("postId", &["postId"]),
            ("imageFile", &["imageFile"]),
            ("creationDate", &["creationDate"]),
            ("locationIP", &["locationIp", "locationIP"]),
            ("browserUsed", &["browserUsed"]),
            ("language", &["language"]),
            ("content", &["content"]),
            ("length", &["length"]),
            ("authorPersonId", &["authorPersonId"]),
            ("forumId", &["forumId"]),
            ("countryId", &["countryId"]),
        ],
        OpType::Update(7) => &[
            ("commentId", &["commentId"]),
            ("creationDate", &["creationDate"]),
            ("locationIP", &["locationIp", "locationIP"]),
            ("browserUsed", &["browserUsed"]),
            ("content", &["content"]),
            ("length", &["length"]),
            (
                "authorPersonId",
                &["authorPersonId", "tagIdauthorPersonIds"],
            ),
            ("countryId", &["countryId"]),
            ("replyToPostId", &["replyToPostId"]),
            (
                "replyToCommentId",
                &["replyToCommentId", "tagreplyToCommentIdIds"],
            ),
        ],
        OpType::Update(8) => &[
            ("person1Id", &["person1Id"]),
            ("person2Id", &["person2Id"]),
            ("creationDate", &["creationDate"]),
        ],
        _ => return None,
    };
    Some(map)
}

// ---------------------------------------------------------------------
// Updates
// ---------------------------------------------------------------------

/// How an element of a stage's list becomes parameters.
#[derive(Clone, Copy)]
enum Element {
    /// An integer, as this parameter.
    Int(&'static str),
    /// An organisation `{organizationId, year}` or `[id, year]`, as
    /// `organisationId` and this parameter.
    Organisation(&'static str),
}

/// One stage of an update: a statement run once per element of a list.
struct Stage {
    /// Its category in `snb.tasks`.
    category: &'static str,
    /// The JSON key of the list.
    list: &'static str,
    element: Element,
}

/// The stages of update `n` after its main statement, and whether a stage
/// runs only if the stage before returned a row (IU1's `WITH p, count(*)`;
/// #110 `stages`).
fn stages(n: u8) -> (&'static [Stage], bool) {
    match n {
        1 => (
            &[
                Stage {
                    category: "IU1_tags",
                    list: "tagIds",
                    element: Element::Int("tagId"),
                },
                Stage {
                    category: "IU1_universities",
                    list: "studyAt",
                    element: Element::Organisation("classYear"),
                },
                Stage {
                    category: "IU1_companies",
                    list: "workAt",
                    element: Element::Organisation("workFrom"),
                },
            ],
            true,
        ),
        4 => (
            &[Stage {
                category: "IU4_tags",
                list: "tagIds",
                element: Element::Int("tagId"),
            }],
            false,
        ),
        6 => (
            &[Stage {
                category: "IU6_tags",
                list: "tagIds",
                element: Element::Int("tagId"),
            }],
            false,
        ),
        7 => (
            &[Stage {
                category: "IU7_tags",
                list: "tagIds",
                element: Element::Int("tagId"),
            }],
            false,
        ),
        _ => (&[], false),
    }
}

/// The parameters of one element of a stage (#110 `element_params`).
fn element_params(base: &Parameters, e: Element, j: &J) -> Result<Parameters, String> {
    let mut p = base.clone();
    match e {
        Element::Int(name) => {
            let v = j
                .as_i64()
                .ok_or_else(|| format!("element {j} is not an integer"))?;
            p.insert(name.to_owned(), Value::Int(v));
        }
        Element::Organisation(year) => {
            let (id, y) = match j {
                J::Object(o) => (
                    field(o, &["organizationId", "organisationId"])?.as_i64(),
                    field(o, &["year"])?.as_i64(),
                ),
                J::Array(a) if a.len() == 2 => (a[0].as_i64(), a[1].as_i64()),
                _ => (None, None),
            };
            let (Some(id), Some(y)) = (id, y) else {
                return Err(format!("element {j} is not an organisation"));
            };
            p.insert("organisationId".to_owned(), Value::Int(id));
            p.insert(year.to_owned(), Value::Int(y));
        }
    }
    Ok(p)
}

/// The nodes and edges the main statement of update `n` creates
/// (`algs/ldbc-snb/snb.tasks`: one node and its `IS_LOCATED_IN` edge for
/// IU1; one `LIKES` edge for IU2 and IU3; a forum and its moderator edge
/// for IU4; one `HAS_MEMBER` edge for IU5; a message and its three edges
/// for IU6 and IU7; the two `KNOWS` edges for IU8). Fewer means that a
/// `MATCH` found no endpoint: the update did nothing, a wrong result.
fn creates(n: u8) -> (u64, u64) {
    match n {
        1 | 4 => (1, 1),
        2 | 3 | 5 => (0, 1),
        6 | 7 => (1, 3),
        _ => (0, 2),
    }
}

/// An open transaction that runs the statements of an update: lpg's own,
/// or one over Bolt (`crate::tasks::bolt`; rmp #518).
pub(crate) trait Statements {
    /// Runs `gql` with `p` to its end: the rows it returned and its
    /// counters, or the error's code and message.
    async fn run(&mut self, gql: &str, p: &Parameters) -> Result<(u64, lpg::Counters), String>;
}

impl Statements for lpg::Transaction {
    async fn run(&mut self, gql: &str, p: &Parameters) -> Result<(u64, lpg::Counters), String> {
        let mut st = self
            .execute(gql, p.clone())
            .await
            .map_err(|e| format!("{} {}", e.code(), e.message()))?;
        let mut rows = 0u64;
        while st
            .next()
            .await
            .map_err(|e| format!("{} {}", e.code(), e.message()))?
            .is_some()
        {
            rows += 1;
        }
        let counters = st.summary().map(|s| s.counters).unwrap_or_default();
        Ok((rows, counters))
    }
}

/// The statements of one update operation with their parameters, to run in
/// one transaction.
pub(crate) struct UpdatePlan<'a> {
    main: &'a str,
    base: Parameters,
    /// The nodes and edges that the main statement creates.
    creates: (u64, u64),
    stages: Vec<(&'a str, Vec<Parameters>)>,
    gated: bool,
}

impl<'a> UpdatePlan<'a> {
    /// The plan of the operation `op` of type `ty`; `what` names it in
    /// errors.
    ///
    /// # Errors
    ///
    /// Fatal for an operation that is not an update or lacks a field.
    pub(crate) fn new(
        gql: &'a Gql,
        ty: OpType,
        op: &serde_json::Map<String, J>,
        what: &str,
    ) -> Result<UpdatePlan<'a>, TaskError> {
        let OpType::Update(n) = ty else {
            return Err(fatal(format!("{what}: {} is not an update", ty.code())));
        };
        let base = params_of(ty, op).map_err(|e| fatal(format!("{what}: {e}")))?;
        let main = gql.get(&ty.code())?;
        let (stage_list, gated) = stages(n);
        let mut plan = Vec::new();
        for st in stage_list {
            let list = field(op, &[st.list])
                .and_then(|l| {
                    l.as_array()
                        .ok_or_else(|| format!("{} is not a list", st.list))
                })
                .map_err(|e| fatal(format!("{what}: {e}")))?;
            let mut items = Vec::with_capacity(list.len());
            for e in list {
                items.push(
                    element_params(&base, st.element, e)
                        .map_err(|e| fatal(format!("{what}: {e}")))?,
                );
            }
            plan.push((gql.get(st.category)?, items));
        }
        Ok(UpdatePlan {
            main,
            base,
            creates: creates(n),
            stages: plan,
            gated,
        })
    }

    /// The statements in the order [`UpdatePlan::run`] sends them, when
    /// every stage matches, and the nodes and edges they create: the main
    /// statement's, and one edge per stage statement. A gated plan ends at
    /// its first empty stage. The comparison harness (`crate::external`;
    /// rmp #516) sends them to a server.
    pub(crate) fn steps(&self) -> (Vec<(&'a str, &Parameters)>, (u64, u64)) {
        let mut steps = vec![(self.main, &self.base)];
        for (text, items) in &self.stages {
            if self.gated && items.is_empty() {
                break;
            }
            steps.extend(items.iter().map(|p| (*text, p)));
        }
        let (nodes, edges) = self.creates;
        let stages = steps.len() as u64 - 1;
        (steps, (nodes, edges + stages))
    }

    /// Runs the statements in `tx` and checks what each one wrote; returns
    /// the elements written. The caller commits.
    ///
    /// # Errors
    ///
    /// The statement's error, or `WRONG: ` and a counter that differs.
    pub(crate) async fn run(&self, tx: &mut impl Statements) -> Result<u64, String> {
        let (_, c) = tx.run(self.main, &self.base).await?;
        let (nodes, edges) = self.creates;
        if c.nodes_created != nodes || c.edges_created != edges {
            return Err(format!(
                "WRONG: the main statement created {} nodes and {} edges, expected {nodes} \
                 and {edges}",
                c.nodes_created, c.edges_created
            ));
        }
        let mut written = nodes + edges;
        for (text, items) in &self.stages {
            let mut matched = 0u64;
            for p in items {
                let (rows, c) = tx.run(text, p).await?;
                if c.edges_created != rows {
                    return Err(format!(
                        "WRONG: a stage statement returned {rows} rows and created {} edges",
                        c.edges_created
                    ));
                }
                matched += rows;
                written += c.edges_created;
            }
            if self.gated && matched == 0 {
                break;
            }
        }
        Ok(written)
    }
}

/// The error of [`UpdatePlan::run`] as a task outcome.
pub(crate) fn update_error(what: &str, e: &str) -> TaskError {
    if let Some(wrong) = e.strip_prefix("WRONG: ") {
        fatal(format!("{what}: {wrong}"))
    } else if e.starts_with("51N72") || e.starts_with("51N73") {
        TaskError::Refused(format!("{what}: {e}"))
    } else {
        TaskError::Failed(format!("{what}: {e}"))
    }
}

/// Applies update `ty` of `op` in one transaction: its main statement,
/// then each stage once per element of its list (a gated stage runs only
/// if the stage before returned a row), as #110 `update` does; each
/// statement's write counters are checked ([`creates`]; a stage statement
/// creates one edge per row it returns). Returns the elements written.
///
/// # Errors
///
/// [`TaskError::Fatal`] for an update that wrote less than its type
/// writes; a refusal or failure of lpg otherwise.
fn apply_update(
    run: &PerfRunData,
    s: &Session,
    gql: &Gql,
    ty: OpType,
    op: &serde_json::Map<String, J>,
    what: &str,
) -> Result<u64, TaskError> {
    let plan = UpdatePlan::new(gql, ty, op, what)?;
    let r: Result<Result<u64, String>, lpg::Error> = run.block_on(async {
        let mut tx = s.begin(TransactionOptions::default()).await?;
        match plan.run(&mut tx).await {
            Ok(w) => {
                tx.commit().await?;
                Ok(Ok(w))
            }
            Err(e) => {
                let _ = tx.rollback().await;
                Ok(Err(e))
            }
        }
    });
    match r {
        Ok(Ok(w)) => Ok(w),
        Ok(Err(e)) => Err(update_error(what, &e)),
        Err(e) => Err(crate::tasks::lpg_err(what, &e)),
    }
}

// ---------------------------------------------------------------------
// Reads and their comparison
// ---------------------------------------------------------------------

/// How a result column compares with its expected field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// An integer, exactly; an integral `FLOAT64` counts (IC13's
    /// `totalCost`).
    Int,
    /// A string or NULL, exactly.
    Text,
    /// A boolean, exactly.
    Bool,
    /// An integer within this distance: the driver's `LdbcQuery7Result`
    /// accepts a `minutesLatency` off by one.
    IntWithin(i64),
    /// A number equal to 10 decimal places, each rounded up (the driver's
    /// `ValidationEquality.doubleEquals`): IC14's `pathWeight`.
    Float,
    /// A list of integers, in order: IC14's `personIdsInPath`.
    IntList,
    /// A list of strings, the same length and set (`ListUtils.listsEqual`);
    /// NULL is the empty list, as R-LDBCI's handlers read it.
    TextSet,
    /// IC1's organisations: `[name, year, place]` lists against the
    /// driver's `{organizationName, year, placeName}` objects, compared as
    /// `ListUtils.listsEqual` does; NULL is the empty list.
    OrgSet,
}

/// A result column, the expected result's field (the first of `keys`
/// present), and how they compare.
#[derive(Debug, Clone, Copy)]
struct FieldSpec {
    column: &'static str,
    keys: &'static [&'static str],
    kind: Kind,
}

const fn f(column: &'static str, keys: &'static [&'static str], kind: Kind) -> FieldSpec {
    FieldSpec { column, keys, kind }
}

/// A read's expected result: a list of rows, or one row.
#[derive(Debug, Clone, Copy)]
struct ReadSpec {
    fields: &'static [FieldSpec],
    singleton: bool,
    /// The rows compare as a set, and only this column in order: IC14
    /// (driver `DbValidator.java:117-128`,
    /// `LdbcQuery14Result.resultListEqual`). `None`: rows in order.
    set_ordered_by: Option<&'static str>,
}

const IS1: &[FieldSpec] = &[
    f("firstName", &["firstName"], Kind::Text),
    f("lastName", &["lastName"], Kind::Text),
    f("birthday", &["birthday"], Kind::Int),
    f("locationIP", &["locationIp", "locationIP"], Kind::Text),
    f("browserUsed", &["browserUsed"], Kind::Text),
    f("cityId", &["cityId"], Kind::Int),
    f("gender", &["gender"], Kind::Text),
    f("creationDate", &["creationDate"], Kind::Int),
];
const IS3: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("firstName", &["firstName"], Kind::Text),
    f("lastName", &["lastName"], Kind::Text),
    f(
        "friendshipCreationDate",
        &["friendshipCreationDate"],
        Kind::Int,
    ),
];
const IS4: &[FieldSpec] = &[
    f("messageCreationDate", &["messageCreationDate"], Kind::Int),
    f("messageContent", &["messageContent"], Kind::Text),
];
const IS5: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("firstName", &["firstName"], Kind::Text),
    f("lastName", &["lastName"], Kind::Text),
];
const IS7: &[FieldSpec] = &[
    f("commentId", &["commentId"], Kind::Int),
    f("commentContent", &["commentContent"], Kind::Text),
    f("commentCreationDate", &["commentCreationDate"], Kind::Int),
    f("replyAuthorId", &["replyAuthorId"], Kind::Int),
    f(
        "replyAuthorFirstName",
        &["replyAuthorFirstName"],
        Kind::Text,
    ),
    f("replyAuthorLastName", &["replyAuthorLastName"], Kind::Text),
    f(
        "replyAuthorKnowsOriginalMessageAuthor",
        &[
            "isReplyAuthorKnowsOriginalMessageAuthor",
            "replyAuthorKnowsOriginalMessageAuthor",
        ],
        Kind::Bool,
    ),
];
const IC2: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("postOrCommentId", &["messageId"], Kind::Int),
    f("postOrCommentContent", &["messageContent"], Kind::Text),
    f(
        "postOrCommentCreationDate",
        &["messageCreationDate"],
        Kind::Int,
    ),
];
const IC3: &[FieldSpec] = &[
    f("friendId", &["personId"], Kind::Int),
    f("friendFirstName", &["personFirstName"], Kind::Text),
    f("friendLastName", &["personLastName"], Kind::Text),
    f("xCount", &["xCount"], Kind::Int),
    f("yCount", &["yCount"], Kind::Int),
    f("xyCount", &["count"], Kind::Int),
];
const IC4_6: &[FieldSpec] = &[
    f("tagName", &["tagName"], Kind::Text),
    f("postCount", &["postCount"], Kind::Int),
];
const IC5: &[FieldSpec] = &[
    f("forumName", &["forumTitle"], Kind::Text),
    f("postCount", &["postCount"], Kind::Int),
];
const IC7: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("likeCreationDate", &["likeCreationDate"], Kind::Int),
    f("commentOrPostId", &["messageId"], Kind::Int),
    f("commentOrPostContent", &["messageContent"], Kind::Text),
    f("minutesLatency", &["minutesLatency"], Kind::IntWithin(1)),
    f("isNew", &["isNew", "new"], Kind::Bool),
];
const IC8: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("commentCreationDate", &["commentCreationDate"], Kind::Int),
    f("commentId", &["commentId"], Kind::Int),
    f("commentContent", &["commentContent"], Kind::Text),
];
const IC9: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("commentOrPostId", &["messageId"], Kind::Int),
    f("commentOrPostContent", &["messageContent"], Kind::Text),
    f(
        "commentOrPostCreationDate",
        &["messageCreationDate"],
        Kind::Int,
    ),
];
const IC11: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("organizationName", &["organizationName"], Kind::Text),
    f(
        "organizationWorkFromYear",
        &["organizationWorkFromYear"],
        Kind::Int,
    ),
];
const IC13: &[FieldSpec] = &[f("shortestPathLength", &["shortestPathLength"], Kind::Int)];
const IC1: &[FieldSpec] = &[
    f("friendId", &["friendId"], Kind::Int),
    f("friendLastName", &["friendLastName"], Kind::Text),
    f("distanceFromPerson", &["distanceFromPerson"], Kind::Int),
    f("friendBirthday", &["friendBirthday"], Kind::Int),
    f("friendCreationDate", &["friendCreationDate"], Kind::Int),
    f("friendGender", &["friendGender"], Kind::Text),
    f("friendBrowserUsed", &["friendBrowserUsed"], Kind::Text),
    f("friendLocationIp", &["friendLocationIp"], Kind::Text),
    f("friendEmails", &["friendEmails"], Kind::TextSet),
    f("friendLanguages", &["friendLanguages"], Kind::TextSet),
    f("friendCityName", &["friendCityName"], Kind::Text),
    f("friendUniversities", &["friendUniversities"], Kind::OrgSet),
    f("friendCompanies", &["friendCompanies"], Kind::OrgSet),
];
const IC10: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("commonInterestScore", &["commonInterestScore"], Kind::Int),
    f("personGender", &["personGender"], Kind::Text),
    f("personCityName", &["personCityName"], Kind::Text),
];
const IC12: &[FieldSpec] = &[
    f("personId", &["personId"], Kind::Int),
    f("personFirstName", &["personFirstName"], Kind::Text),
    f("personLastName", &["personLastName"], Kind::Text),
    f("tagNames", &["tagNames"], Kind::TextSet),
    f("replyCount", &["replyCount"], Kind::Int),
];
const IC14: &[FieldSpec] = &[
    f("personIdsInPath", &["personIdsInPath"], Kind::IntList),
    f("pathWeight", &["pathWeight"], Kind::Float),
];
const IS2: &[FieldSpec] = &[
    f("messageId", &["messageId"], Kind::Int),
    f("messageContent", &["messageContent"], Kind::Text),
    f("messageCreationDate", &["messageCreationDate"], Kind::Int),
    f("postId", &["originalPostId"], Kind::Int),
    f("personId", &["originalPostAuthorId"], Kind::Int),
    f(
        "personFirstName",
        &["originalPostAuthorFirstName"],
        Kind::Text,
    ),
    f(
        "personLastName",
        &["originalPostAuthorLastName"],
        Kind::Text,
    ),
];
const IS6: &[FieldSpec] = &[
    f("forumId", &["forumId"], Kind::Int),
    f("forumTitle", &["forumTitle"], Kind::Text),
    f("moderatorId", &["moderatorId"], Kind::Int),
    f("moderatorFirstName", &["moderatorFirstName"], Kind::Text),
    f("moderatorLastName", &["moderatorLastName"], Kind::Text),
];

/// The result spec of a translated read (#110 `read_spec`): GQL columns
/// to the `@JsonProperty` names of driver v1.2.0's `Ldbc*Result.java`.
fn read_spec(ty: OpType) -> Option<ReadSpec> {
    let (fields, singleton) = match ty {
        OpType::Short(1) => (IS1, true),
        OpType::Short(2) => (IS2, false),
        OpType::Short(3) => (IS3, false),
        OpType::Short(4) => (IS4, true),
        OpType::Short(5) => (IS5, true),
        OpType::Short(6) => (IS6, true),
        OpType::Short(7) => (IS7, false),
        OpType::Complex(1) => (IC1, false),
        OpType::Complex(2) => (IC2, false),
        OpType::Complex(3) => (IC3, false),
        OpType::Complex(4 | 6) => (IC4_6, false),
        OpType::Complex(5) => (IC5, false),
        OpType::Complex(7) => (IC7, false),
        OpType::Complex(8) => (IC8, false),
        OpType::Complex(9) => (IC9, false),
        OpType::Complex(10) => (IC10, false),
        OpType::Complex(11) => (IC11, false),
        OpType::Complex(12) => (IC12, false),
        OpType::Complex(13) => (IC13, true),
        OpType::Complex(14) => (IC14, false),
        _ => return None,
    };
    let set_ordered_by = (ty == OpType::Complex(14)).then_some("pathWeight");
    Some(ReadSpec {
        fields,
        singleton,
        set_ordered_by,
    })
}

/// Whether lpg value `v` equals JSON value `j` under `kind`.
fn same(kind: Kind, v: &Value, j: &J) -> bool {
    match kind {
        Kind::Int => int_of(v).is_some_and(|i| j.as_i64() == Some(i)),
        Kind::IntWithin(d) => {
            int_of(v).is_some_and(|i| j.as_i64().is_some_and(|e| (i - e).abs() <= d))
        }
        Kind::Text => match (v, j) {
            (Value::Null, J::Null) => true,
            (Value::String(s), J::String(t)) => **s == **t,
            _ => false,
        },
        Kind::Bool => matches!((v, j), (Value::Bool(a), J::Bool(b)) if a == b),
        Kind::Float => {
            let x = match v {
                #[allow(clippy::cast_precision_loss)]
                Value::Int(i) => *i as f64,
                Value::Float(x) => *x,
                _ => return false,
            };
            j.as_f64().is_some_and(|e| ceil10(x) == ceil10(e))
        }
        Kind::IntList => match (list_of(v), j.as_array()) {
            (Some(l), Some(a)) => {
                l.len() == a.len()
                    && l.iter()
                        .zip(a)
                        .all(|(x, e)| int_of(x).is_some_and(|i| e.as_i64() == Some(i)))
            }
            _ => false,
        },
        Kind::TextSet => {
            let got: Option<Vec<&str>> = list_of(v).and_then(|l| {
                l.iter()
                    .map(|x| match x {
                        Value::String(s) => Some(&**s),
                        _ => None,
                    })
                    .collect()
            });
            let want: Option<Vec<&str>> =
                j.as_array().and_then(|a| a.iter().map(J::as_str).collect());
            match (got, want) {
                (Some(g), Some(w)) => lists_equal(&g, &w),
                _ => false,
            }
        }
        Kind::OrgSet => {
            let got: Option<Vec<(&str, i64, &str)>> = list_of(v).and_then(|l| {
                l.iter()
                    .map(|x| match list_of(x)? {
                        [Value::String(n), y, Value::String(p)] => Some((&**n, int_of(y)?, &**p)),
                        _ => None,
                    })
                    .collect()
            });
            let want: Option<Vec<(&str, i64, &str)>> = j.as_array().and_then(|a| {
                a.iter()
                    .map(|o| {
                        Some((
                            o.get("organizationName")?.as_str()?,
                            o.get("year")?.as_i64()?,
                            o.get("placeName")?.as_str()?,
                        ))
                    })
                    .collect()
            });
            match (got, want) {
                (Some(g), Some(w)) => lists_equal(&g, &w),
                _ => false,
            }
        }
    }
}

/// `x` to 10 decimal places, rounded up, as the driver's
/// `ValidationEquality.doubleEquals` formats it; the scaling by 10^10 is
/// exact for IC14's weights, multiples of 0.5.
fn ceil10(x: f64) -> f64 {
    (x * 1e10).ceil()
}

/// The elements of a list value; NULL is the empty list, as R-LDBCI's
/// handlers read a NULL list.
fn list_of(v: &Value) -> Option<&[Value]> {
    match v {
        Value::Null => Some(&[]),
        Value::List(l) => Some(l),
        _ => None,
    }
}

/// The driver's `ListUtils.listsEqual`: the same length and the same set.
fn lists_equal<T: Ord>(a: &[T], b: &[T]) -> bool {
    a.len() == b.len()
        && a.iter().collect::<std::collections::BTreeSet<_>>()
            == b.iter().collect::<std::collections::BTreeSet<_>>()
}

/// The positions of `spec`'s columns in `columns`.
fn positions(spec: &ReadSpec, columns: &[String]) -> Result<Vec<usize>, String> {
    spec.fields
        .iter()
        .map(|fs| {
            columns.iter().position(|c| c == fs.column).ok_or_else(|| {
                format!(
                    "the result has no column {} (columns {columns:?})",
                    fs.column
                )
            })
        })
        .collect()
}

/// Compares a read's result with its expected JSON result: row by row in
/// order (the driver compares lists with `List.equals`), each field by its
/// kind; IC14 as a set of rows whose weights are in order; a singleton
/// compares the first row (#110 `compare`).
///
/// # Errors
///
/// The first differing row and field, with both rows.
fn compare(
    spec: &ReadSpec,
    columns: &[String],
    rows: &[Vec<Value>],
    expected: &J,
) -> Result<(), String> {
    let at = positions(spec, columns)?;
    let show = |r: &[Value]| -> String {
        spec.fields
            .iter()
            .zip(&at)
            .map(|(fs, &i)| format!("{} = {:?}", fs.column, r[i]))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let want: Vec<&J> = if spec.singleton {
        vec![expected]
    } else {
        expected
            .as_array()
            .ok_or_else(|| format!("the expected result is not a list: {expected}"))?
            .iter()
            .collect()
    };
    let got: &[Vec<Value>] = if spec.singleton {
        &rows[..rows.len().min(1)]
    } else {
        rows
    };
    if want.len() != got.len() {
        let shown: Vec<String> = got.iter().take(5).map(|r| show(r)).collect();
        return Err(format!(
            "{} rows, expected {}; first actual rows: [{}]; expected: {expected}",
            got.len(),
            want.len(),
            shown.join("; ")
        ));
    }
    let mut objs = Vec::with_capacity(want.len());
    for (n, w) in want.iter().enumerate() {
        objs.push(
            w.as_object()
                .ok_or_else(|| format!("expected row {n} is not an object: {w}"))?,
        );
    }
    // The first field of row `g` that differs from expected row `obj`: its
    // index in `spec.fields` and its expected value.
    let differs =
        |obj: &serde_json::Map<String, J>, g: &[Value]| -> Result<Option<(usize, J)>, String> {
            for (k, (fs, &i)) in spec.fields.iter().zip(&at).enumerate() {
                let ev = field(obj, fs.keys)?;
                if !same(fs.kind, &g[i], ev) {
                    return Ok(Some((k, ev.clone())));
                }
            }
            Ok(None)
        };
    if let Some(col) = spec.set_ordered_by {
        // The driver's `resultListEqual`: `ListUtils.listsEqual` over the
        // rows, then the ordering column row by row.
        for (n, obj) in objs.iter().enumerate() {
            let mut found = false;
            for g in got {
                if differs(obj, g)
                    .map_err(|e| format!("expected row {n}: {e}"))?
                    .is_none()
                {
                    found = true;
                    break;
                }
            }
            if !found {
                return Err(format!(
                    "expected row {n} is not in the result\n  expected row: {}",
                    want[n]
                ));
            }
        }
        for (n, g) in got.iter().enumerate() {
            let mut found = false;
            for obj in &objs {
                if differs(obj, g)?.is_none() {
                    found = true;
                    break;
                }
            }
            if !found {
                return Err(format!(
                    "actual row {n} is not expected\n  actual row: {}",
                    show(g)
                ));
            }
        }
        let (k, fs) = spec
            .fields
            .iter()
            .enumerate()
            .find(|(_, fs)| fs.column == col)
            .ok_or_else(|| format!("no field {col}"))?;
        for (n, (obj, g)) in objs.iter().zip(got).enumerate() {
            let ev = field(obj, fs.keys).map_err(|e| format!("expected row {n}: {e}"))?;
            if !same(fs.kind, &g[at[k]], ev) {
                return Err(format!(
                    "row {n}, {col} out of order: expected {ev}, actual {:?}\n  actual row: {}",
                    g[at[k]],
                    show(g)
                ));
            }
        }
        return Ok(());
    }
    for (n, (obj, g)) in objs.iter().zip(got).enumerate() {
        if let Some((k, ev)) = differs(obj, g).map_err(|e| format!("expected row {n}: {e}"))? {
            let (fs, i) = (&spec.fields[k], at[k]);
            return Err(format!(
                "row {n}, field {} ({:?}): expected {ev}, actual {:?}\n  expected row: {}\n  \
                 actual row:   {}",
                fs.column,
                fs.kind,
                g[i],
                want[n],
                show(g)
            ));
        }
    }
    Ok(())
}

/// Runs the translated read `ty` with `params`, its statement as it stands;
/// IC13 with no row is one row of -1, as R-LDBCI's
/// `CypherIC13OperationHandler` reports zero records (#110 `run_read`).
fn run_read(
    run: &PerfRunData,
    s: &Session,
    gql: &Gql,
    ty: OpType,
    params: Parameters,
) -> Result<(Vec<String>, Vec<Vec<Value>>), TaskError> {
    let (columns, rows) = super::rows(run, s, gql.get(&ty.code())?, params)?;
    if ty == OpType::Complex(13) && rows.is_empty() {
        return Ok((columns, vec![vec![Value::Int(-1)]]));
    }
    Ok((columns, rows))
}

// ---------------------------------------------------------------------
// Inputs: the task file, the validation file, the update streams
// ---------------------------------------------------------------------

/// The GQL statements of `snb.tasks`, by category.
pub struct Gql {
    by_category: BTreeMap<String, String>,
    path: PathBuf,
}

impl Gql {
    /// Reads the task file at `path`: one statement per category.
    ///
    /// # Errors
    ///
    /// An unreadable or malformed file, or a category given twice.
    pub fn read(path: &Path) -> Result<Gql, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("snb.tasks.file {}: {e}", path.display()))?;
        let entries = crate::feeds::query_maker::parse_tasks(&text)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let mut by_category = BTreeMap::new();
        for e in entries {
            if by_category.insert(e.category.clone(), e.gql).is_some() {
                return Err(format!(
                    "{} line {}: category {} given twice",
                    path.display(),
                    e.line,
                    e.category
                ));
            }
        }
        Ok(Gql {
            by_category,
            path: path.to_owned(),
        })
    }

    /// The statement of `category`.
    ///
    /// # Errors
    ///
    /// Fatal when the task file has no such category.
    pub fn get(&self, category: &str) -> Result<&str, TaskError> {
        self.by_category
            .get(category)
            .map(String::as_str)
            .ok_or_else(|| fatal(format!("{}: no category {category}", self.path.display())))
    }
}

fn gql_of(run: &PerfRunData) -> Result<Arc<Gql>, TaskError> {
    let file = run
        .config()
        .get_str("snb.tasks.file")
        .unwrap_or("snb.tasks")
        .to_owned();
    let path = run.base_dir().join(file);
    cached(&GQL, &path, || Gql::read(&path))
}

/// A process-wide cache of parsed inputs by path: the inputs are read once
/// per run (a run is one process), outside the measured interval.
type Cache<T> = OnceLock<Mutex<BTreeMap<PathBuf, Arc<T>>>>;

static GQL: Cache<Gql> = OnceLock::new();
static OPS: Cache<Ops> = OnceLock::new();
static STREAM: Cache<Stream> = OnceLock::new();

fn cached<T>(
    cache: &Cache<T>,
    key: &Path,
    make: impl FnOnce() -> Result<T, String>,
) -> Result<Arc<T>, TaskError> {
    let mut m = cache
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(v) = m.get(key) {
        return Ok(Arc::clone(v));
    }
    let v = Arc::new(make().map_err(fatal)?);
    m.insert(key.to_owned(), Arc::clone(&v));
    Ok(v)
}

/// The scale factor of an SNB part: `quick` is SF0.1, `monster` SF1
/// (TS-30 Feeds).
pub(crate) fn scale(part: &str) -> Result<&'static str, TaskError> {
    match part {
        "quick" => Ok("0.1"),
        "monster" => Ok("1"),
        p => Err(fatal(format!(
            "graph.source=snb:{p}: the parts are quick (SF0.1) and monster (SF1)"
        ))),
    }
}

/// The validation file of the run (module documentation).
fn validation_file(run: &PerfRunData) -> Result<PathBuf, TaskError> {
    let part = source_part(run, "snb")?;
    let datasets = run.datasets_dir();
    if let Some(p) = run.config().get_str("snb.validation") {
        return Ok(datasets.join(p));
    }
    let spec = format!("snb:{part}");
    let manifest = crate::feeds::graph_source::GraphSource::open(datasets, &spec)?;
    if let Some(p) = manifest.params {
        return Ok(p);
    }
    let name = format!("-validation_params-sf{}.csv", scale(&part)?);
    let found: Vec<PathBuf> = std::fs::read_dir(datasets.join("prepared/extract"))
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.file_name()
                            .is_some_and(|n| n.to_string_lossy().ends_with(&name))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut found = found;
    found.sort();
    exactly_one(
        found,
        &format!(
            "the validation file validation_params-sf{}.csv",
            scale(&part)?
        ),
        &format!(
            "zstd -dc {d}/snb/validation_params-interactive-v1.0.0-sf0.1-to-sf10.tar.zst | tar -xO \
             validation_params-sf{s}.csv > {d}/prepared/extract/manual{name}`, or set \
             `snb.validation",
            d = datasets.display(),
            s = scale(&part)?
        ),
    )
}

/// One line of the validation file.
pub(crate) struct Line {
    number: u64,
    pub(crate) ty: OpType,
    pub(crate) op: serde_json::Map<String, J>,
    pub(crate) expected: J,
}

/// Parses line `number`: a JSON object, `|`, then a JSON value; the first
/// value is read as JSON, so a `|` inside one of its strings is not the
/// separator (#110 `parse_line`). With `expected` false, the expected
/// result is not parsed.
pub(crate) fn parse_line(text: &str, number: u64, expected: bool) -> Result<Line, String> {
    let mut stream = serde_json::Deserializer::from_str(text).into_iter::<J>();
    let op = match stream.next() {
        Some(Ok(J::Object(o))) => o,
        Some(Ok(v)) => {
            return Err(format!(
                "line {number}: the operation is not an object: {v}"
            ));
        }
        Some(Err(e)) => return Err(format!("line {number}: the operation: {e}")),
        None => return Err(format!("line {number}: empty")),
    };
    let exp = if expected {
        let rest = text[stream.byte_offset()..].trim_start();
        let rest = rest
            .strip_prefix('|')
            .ok_or_else(|| format!("line {number}: no `|` after the operation"))?;
        serde_json::from_str(rest.trim())
            .map_err(|e| format!("line {number}: the expected result: {e}"))?
    } else {
        J::Null
    };
    let ty = deduce(&op).map_err(|e| format!("line {number}: {e}"))?;
    Ok(Line {
        number,
        ty,
        op,
        expected: exp,
    })
}

/// An operation of the validation file and its line.
type Op = (u64, Arc<serde_json::Map<String, J>>);

/// The operations of the validation file by type.
struct Ops {
    by_type: BTreeMap<OpType, Vec<Op>>,
}

fn read_ops(path: &Path) -> Result<Ops, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut by_type: BTreeMap<OpType, Vec<_>> = BTreeMap::new();
    for (i, l) in std::io::BufReader::new(f).lines().enumerate() {
        let l = l.map_err(|e| format!("{}: {e}", path.display()))?;
        if l.trim().is_empty() {
            continue;
        }
        let n = i as u64 + 1;
        let line = parse_line(&l, n, false).map_err(|e| format!("{}: {e}", path.display()))?;
        by_type
            .entry(line.ty)
            .or_default()
            .push((n, Arc::new(line.op)));
    }
    Ok(Ops { by_type })
}

/// The official update streams, merged by scheduled start time (ties in
/// file order: the person stream first), each event as the operation
/// object of its type.
pub(crate) struct Stream {
    pub(crate) events: Vec<(OpType, serde_json::Map<String, J>)>,
    next: AtomicUsize,
}

/// The directory of the update streams of an SNB part.
fn stream_dir(run: &PerfRunData) -> Result<PathBuf, TaskError> {
    let part = source_part(run, "snb")?;
    let sf = scale(&part)?;
    let leaf = format!("social_network-sf{sf}-CsvComposite-LongDateFormatter");
    let found: Vec<PathBuf> = extract_dirs(run.datasets_dir())
        .into_iter()
        .map(|d| d.join(&leaf))
        .filter(|d| d.join("updateStream_0_0_person.csv").is_file())
        .collect();
    exactly_one(
        found,
        &format!("the update streams of SF{sf} (updateStream_0_0_*.csv)"),
        &crate::feeds::graph_source::prepare_command("snb", &part),
    )
}

/// `a;b;c` as a list of strings (empty: an empty list), as the driver's
/// `collectionSeparatorPattern.split` with the empty check.
fn strings(s: &str) -> J {
    if s.is_empty() {
        J::Array(Vec::new())
    } else {
        J::Array(s.split(';').map(|x| J::String(x.to_owned())).collect())
    }
}

fn longs(s: &str) -> Result<J, String> {
    if s.is_empty() {
        return Ok(J::Array(Vec::new()));
    }
    s.split(';')
        .map(|x| {
            x.parse::<i64>()
                .map(J::from)
                .map_err(|e| format!("{x:?}: {e}"))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(J::Array)
}

/// `id,year;id,year` as a list of `[id, year]` pairs.
fn organisations(s: &str) -> Result<J, String> {
    if s.is_empty() {
        return Ok(J::Array(Vec::new()));
    }
    s.split(';')
        .map(|t| {
            let (id, y) = t
                .split_once(',')
                .ok_or_else(|| format!("{t:?} is not `id,year`"))?;
            let id: i64 = id.parse().map_err(|e| format!("{id:?}: {e}"))?;
            let y: i64 = y.parse().map_err(|e| format!("{y:?}: {e}"))?;
            Ok(J::Array(vec![J::from(id), J::from(y)]))
        })
        .collect::<Result<Vec<_>, String>>()
        .map(J::Array)
}

/// Decodes one update-stream row (`|`-separated: scheduled start,
/// dependency time, type, then the fields of the type) into its scheduled
/// start, type and operation object with the keys of the validation file,
/// at the positions of driver v1.2.0's `WriteEventStreamReaderRegex`
/// decoders.
fn decode_event(row: &str) -> Result<(i64, OpType, serde_json::Map<String, J>), String> {
    let c: Vec<&str> = row.split('|').collect();
    let at = |i: usize| -> Result<&str, String> {
        c.get(i)
            .copied()
            .ok_or_else(|| format!("no field {i} in {row:?}"))
    };
    let long = |i: usize| -> Result<J, String> {
        let s = at(i)?;
        s.parse::<i64>()
            .map(J::from)
            .map_err(|e| format!("field {i} {s:?}: {e}"))
    };
    let s = |i: usize| -> Result<J, String> { Ok(J::String(at(i)?.to_owned())) };
    let time: i64 = at(0)?
        .parse()
        .map_err(|e| format!("the scheduled start of {row:?}: {e}"))?;
    let n: u8 = at(2)?
        .parse()
        .map_err(|e| format!("the type of {row:?}: {e}"))?;
    let pairs: Vec<(&str, J)> = match n {
        1 => vec![
            ("personId", long(3)?),
            ("personFirstName", s(4)?),
            ("personLastName", s(5)?),
            ("gender", s(6)?),
            ("birthday", long(7)?),
            ("creationDate", long(8)?),
            ("locationIp", s(9)?),
            ("browserUsed", s(10)?),
            ("cityId", long(11)?),
            ("languages", strings(at(12)?)),
            ("emails", strings(at(13)?)),
            ("tagIds", longs(at(14)?)?),
            ("studyAt", organisations(at(15)?)?),
            ("workAt", organisations(at(16)?)?),
        ],
        2 => vec![
            ("personId", long(3)?),
            ("postId", long(4)?),
            ("creationDate", long(5)?),
        ],
        3 => vec![
            ("personId", long(3)?),
            ("commentId", long(4)?),
            ("creationDate", long(5)?),
        ],
        4 => vec![
            ("forumId", long(3)?),
            ("forumTitle", s(4)?),
            ("creationDate", long(5)?),
            ("moderatorPersonId", long(6)?),
            ("tagIds", longs(at(7)?)?),
        ],
        5 => vec![
            ("forumId", long(3)?),
            ("personId", long(4)?),
            ("joinDate", long(5)?),
        ],
        6 => vec![
            ("postId", long(3)?),
            ("imageFile", s(4)?),
            ("creationDate", long(5)?),
            ("locationIp", s(6)?),
            ("browserUsed", s(7)?),
            ("language", s(8)?),
            ("content", s(9)?),
            ("length", long(10)?),
            ("authorPersonId", long(11)?),
            ("forumId", long(12)?),
            ("countryId", long(13)?),
            ("tagIds", longs(at(14)?)?),
        ],
        7 => vec![
            ("commentId", long(3)?),
            ("creationDate", long(4)?),
            ("locationIp", s(5)?),
            ("browserUsed", s(6)?),
            ("content", s(7)?),
            ("length", long(8)?),
            ("authorPersonId", long(9)?),
            ("countryId", long(10)?),
            ("replyToPostId", long(11)?),
            ("replyToCommentId", long(12)?),
            ("tagIds", longs(at(13)?)?),
        ],
        8 => vec![
            ("person1Id", long(3)?),
            ("person2Id", long(4)?),
            ("creationDate", long(5)?),
        ],
        other => return Err(format!("unknown update type {other} in {row:?}")),
    };
    let op = pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
    Ok((time, OpType::Update(n), op))
}

pub(crate) fn read_stream(dir: &Path) -> Result<Stream, String> {
    let mut all = Vec::new();
    for (k, name) in ["updateStream_0_0_person.csv", "updateStream_0_0_forum.csv"]
        .iter()
        .enumerate()
    {
        let path = dir.join(name);
        let f = std::fs::File::open(&path).map_err(|e| format!("open {}: {e}", path.display()))?;
        for (i, l) in std::io::BufReader::new(f).lines().enumerate() {
            let l = l.map_err(|e| format!("{}: {e}", path.display()))?;
            if l.trim().is_empty() {
                continue;
            }
            let (t, ty, op) =
                decode_event(&l).map_err(|e| format!("{} line {}: {e}", path.display(), i + 1))?;
            all.push((t, k, i, ty, op));
        }
    }
    all.sort_by_key(|e| (e.0, e.1, e.2));
    Ok(Stream {
        events: all.into_iter().map(|e| (e.3, e.4)).collect(),
        next: AtomicUsize::new(0),
    })
}

// ---------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------

/// `SnbValidate(lines)` (module documentation).
#[derive(Clone)]
struct SnbValidate {
    lines: u64,
}

impl PerfTask for SnbValidate {
    fn check_items(&self) -> Vec<CheckItem> {
        snb_check_items()
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let run = ctx.run;
        let gql = gql_of(run)?;
        let path = validation_file(run)?;
        let s = super::session(run)?;
        let f = std::fs::File::open(&path)
            .map_err(|e| fatal(format!("open {}: {e}", path.display())))?;
        let mut checked: BTreeMap<OpType, u64> = BTreeMap::new();
        let mut skipped: BTreeMap<OpType, u64> = BTreeMap::new();
        let mut applied: BTreeMap<OpType, u64> = BTreeMap::new();
        let mut done = 0u64;
        for (i, l) in std::io::BufReader::new(f).lines().enumerate() {
            if self.lines > 0 && done >= self.lines {
                break;
            }
            if ctx.stop_requested() {
                break;
            }
            let l = l.map_err(|e| fatal(format!("{}: {e}", path.display())))?;
            if l.trim().is_empty() {
                continue;
            }
            let line = parse_line(&l, i as u64 + 1, true)
                .map_err(|e| fatal(format!("{}: {e}", path.display())))?;
            let what = format!("validation line {} ({})", line.number, line.ty.code());
            done += 1;
            if matches!(line.ty, OpType::Update(_)) {
                let r = {
                    let _write = run.ext().write_guard();
                    apply_update(run, &s, &gql, line.ty, &line.op, &what)
                };
                r?;
                *applied.entry(line.ty).or_default() += 1;
                continue;
            }
            let Some(spec) = read_spec(line.ty) else {
                *skipped.entry(line.ty).or_default() += 1;
                continue;
            };
            let params = params_of(line.ty, &line.op).map_err(|e| fatal(format!("{what}: {e}")))?;
            let (columns, rows) = run_read(run, &s, &gql, line.ty, params)?;
            compare(&spec, &columns, &rows, &line.expected).map_err(|e| {
                fatal(format!(
                    "WRONG RESULT: LDBC SNB {what}: {e}\n  operation: {}\n  expected: {}",
                    J::Object(line.op.clone()),
                    line.expected
                ))
            })?;
            *checked.entry(line.ty).or_default() += 1;
        }
        let show = |m: &BTreeMap<OpType, u64>| {
            m.iter()
                .map(|(t, n)| format!("{} {n}", t.code()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let total: u64 = checked.values().sum();
        run.log(&format!(
            "SnbValidate: {done} lines of {}: reads equal to the validation file: {total} ({}); \
             updates applied: {}; not expressible, skipped: {}",
            path.display(),
            show(&checked),
            show(&applied),
            show(&skipped)
        ));
        ctx.check(
            &format!("snb:validate:{}:{}", path.display(), self.lines),
            &format!("{done} lines, {total} reads equal"),
        )?;
        Ok(done)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

/// The selected operations of one `SnbOp` and its position.
struct OpState {
    gql: Arc<Gql>,
    ops: Vec<Op>,
    order: Vec<usize>,
    pos: usize,
    forever: bool,
}

/// `SnbOp(type[, explain])` (module documentation).
struct SnbOp {
    ty: OpType,
    explain: bool,
    state: Option<OpState>,
    /// The session, line and parameters of the next run (set in `setup`).
    next: Option<(Session, u64, Parameters)>,
}

impl SnbOp {
    fn state(&mut self, ctx: &TaskCtx<'_>) -> Result<&mut OpState, TaskError> {
        if self.state.is_none() {
            let run = ctx.run;
            let gql = gql_of(run)?;
            let path = validation_file(run)?;
            let ops = cached(&OPS, &path, || read_ops(&path))?;
            let all = ops.by_type.get(&self.ty).cloned().unwrap_or_default();
            if all.is_empty() {
                return Err(fatal(format!(
                    "{} has no {} operation",
                    path.display(),
                    self.ty.code()
                )));
            }
            let per: usize = run
                .config()
                .get("tasks.per.category", 1usize)
                .map_err(|e| fatal(e.to_string()))?;
            let repeat: u64 = run
                .config()
                .get("task.repeat.count", 20u64)
                .map_err(|e| fatal(e.to_string()))?;
            let forever: bool = run
                .config()
                .get("source.forever", true)
                .map_err(|e| fatal(e.to_string()))?;
            let static_seed = match run.config().get_str("tasks.static.seed") {
                Some(s) => crate::seeds::parse_seed(s)
                    .map_err(|e| fatal(format!("tasks.static.seed: {e}")))?,
                None => crate::seeds::stream_seed(run.seed(), "snb/static"),
            };
            let mut idx: Vec<usize> = (0..all.len()).collect();
            idx.shuffle(&mut ChaCha8Rng::seed_from_u64(crate::seeds::stream_seed(
                static_seed,
                &self.ty.code(),
            )));
            idx.truncate(per.max(1));
            let ops: Vec<_> = idx.into_iter().map(|i| all[i].clone()).collect();
            let run_seed = crate::seeds::stream_seed(
                run.seed(),
                &format!("snb/run/{}/{}", self.ty.code(), ctx.thread),
            );
            let order = crate::feeds::query_maker::order(ops.len(), repeat, run_seed);
            self.state = Some(OpState {
                gql,
                ops,
                order,
                pos: 0,
                forever,
            });
        }
        Ok(self.state.as_mut().expect("just made"))
    }
}

impl PerfTask for SnbOp {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let ty = self.ty;
        let st = self.state(ctx)?;
        if st.pos >= st.order.len() {
            if !st.forever || st.order.is_empty() {
                return Err(TaskError::NoMoreData);
            }
            st.pos = 0;
        }
        let (line, op) = st.ops[st.order[st.pos]].clone();
        st.pos += 1;
        let params = params_of(ty, &op)
            .map_err(|e| fatal(format!("validation line {line} ({}): {e}", ty.code())))?;
        let s = super::session(ctx.run)?;
        ctx.set_label(&ty.code(), &format!("{} line {line}", ty.code()));
        self.next = Some((s, line, params));
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let (s, line, params) = self
            .next
            .take()
            .ok_or_else(|| fatal("SnbOp: no operation prepared"))?;
        let run = ctx.run;
        let gql = Arc::clone(&self.state.as_ref().expect("set in setup").gql);
        let what = format!("{} line {line}", self.ty.code());
        if self.explain {
            let text = gql.get(&self.ty.code())?.to_owned();
            run.block_on(async { s.explain(&text, params).await })
                .map_err(|e| crate::tasks::lpg_err(&what, &e))?;
            return Ok(1);
        }
        let v0 = run.ext().data_version();
        let (columns, rows) = run_read(run, &s, &gql, self.ty, params)?;
        let stable = run.ext().stable_since(v0);
        let spec = read_spec(self.ty).expect("a translated read, checked at build");
        positions(&spec, &columns).map_err(|e| fatal(format!("WRONG RESULT: {what}: {e}")))?;
        if stable {
            let ordered = orders_rows(gql.get(&self.ty.code())?);
            let mut d = RowDigest::new(ordered);
            for r in &rows {
                d.add(r);
            }
            ctx.check(&format!("snb:{what} | data v{v0}"), &d.finish())?;
            run.ext()
                .count_read("SnbOp", crate::ext::ReadCheck::Checked);
        } else {
            crate::ext::record(ctx, "unchecked_reads", 1.0);
            run.ext()
                .count_read("SnbOp", crate::ext::ReadCheck::SkippedWrite);
        }
        Ok(1)
    }

    fn tear_down(&mut self, _ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        self.next = None;
        Ok(())
    }

    fn check_items(&self) -> Vec<CheckItem> {
        snb_check_items()
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(SnbOp {
            ty: self.ty,
            explain: self.explain,
            state: None,
            next: None,
        })
    }
}

/// The next event of the run's update stream and the statements.
pub(crate) struct NextEvent {
    stream: Arc<Stream>,
    /// The statements of the updates.
    pub(crate) gql: Arc<Gql>,
    index: usize,
}

impl NextEvent {
    /// Takes the next event; every task of the run draws from one stream.
    ///
    /// # Errors
    ///
    /// [`TaskError::NoMoreData`] at the end of the stream; fatal for a
    /// missing input.
    pub(crate) fn take(run: &PerfRunData) -> Result<NextEvent, TaskError> {
        let gql = gql_of(run)?;
        let dir = stream_dir(run)?;
        let stream = cached(&STREAM, &dir, || read_stream(&dir))?;
        let index = stream.next.fetch_add(1, Ordering::Relaxed);
        if index >= stream.events.len() {
            return Err(TaskError::NoMoreData);
        }
        Ok(NextEvent { stream, gql, index })
    }

    /// Its type and operation.
    pub(crate) fn event(&self) -> &(OpType, serde_json::Map<String, J>) {
        &self.stream.events[self.index]
    }

    /// Its name in errors.
    pub(crate) fn what(&self) -> String {
        format!(
            "update stream event {} ({})",
            self.index + 1,
            self.event().0.code()
        )
    }
}

/// The session and the event of the next update.
type NextUpdate = (Session, NextEvent);

/// `SnbUpdate` (module documentation).
struct SnbUpdate {
    next: Option<NextUpdate>,
}

impl PerfTask for SnbUpdate {
    fn setup(&mut self, ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        let run = ctx.run;
        let event = NextEvent::take(run)?;
        let code = event.event().0.code();
        ctx.set_label(&code, &code);
        let s = super::session(run)?;
        self.next = Some((s, event));
        Ok(())
    }

    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let (s, event) = self
            .next
            .take()
            .ok_or_else(|| fatal("SnbUpdate: no update prepared"))?;
        let (ty, op) = event.event();
        let what = event.what();
        let r = {
            let _write = ctx.run.ext().write_guard();
            apply_update(ctx.run, &s, &event.gql, *ty, op, &what)
        };
        r?;
        Ok(1)
    }

    fn tear_down(&mut self, _ctx: &mut TaskCtx<'_>) -> Result<(), TaskError> {
        self.next = None;
        Ok(())
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(SnbUpdate { next: None })
    }

    fn check_items(&self) -> Vec<CheckItem> {
        snb_check_items()
    }
}

/// The statements of the SNB tasks for `run --check`: every entry of
/// `snb.tasks.file` (default `snb.tasks`), its placeholders bound.
pub(crate) fn snb_check_items() -> Vec<CheckItem> {
    vec![CheckItem::TaskFile {
        property: "snb.tasks.file",
        default: Some("snb.tasks"),
        file: None,
        category: None,
        params: crate::task::TaskParams::Snb,
    }]
}

/// Registers `SnbValidate`, `SnbOp` and `SnbUpdate`.
pub fn register(r: &mut Registry) {
    r.register("SnbValidate", |s: &TaskSpec| {
        let lines: u64 = s
            .params
            .as_deref()
            .ok_or("SnbValidate needs (lines): 0 for every line")?
            .trim()
            .parse()
            .map_err(|e| format!("SnbValidate(lines): {e}"))?;
        Ok(Box::new(SnbValidate { lines }) as Box<dyn PerfTask>)
    });
    r.register("SnbOp", |s: &TaskSpec| {
        let p = s.params.as_deref().ok_or("SnbOp needs (type[, explain])")?;
        let mut parts = p.split(',').map(str::trim);
        let code = parts.next().unwrap_or("");
        let ty = OpType::parse(code).ok_or_else(|| format!("SnbOp: unknown type {code:?}"))?;
        if !ty.translated_read() {
            return Err(format!(
                "SnbOp({code}): not a read (the reads are IS1 to IS7 and IC1 to IC14; updates run \
                 through SnbUpdate)"
            ));
        }
        let mut explain = false;
        for flag in parts {
            match flag {
                "explain" => explain = true,
                o => return Err(format!("SnbOp: unknown flag {o:?} (explain)")),
            }
        }
        Ok(Box::new(SnbOp {
            ty,
            explain,
            state: None,
            next: None,
        }) as Box<dyn PerfTask>)
    });
    r.register("SnbUpdate", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(SnbUpdate { next: None }) as Box<dyn PerfTask>)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_stream_rows_decode_to_validation_keys() {
        let (t, ty, op) = decode_event(
            "1347529090363|1331161432355|7|1099511997932|1347529090363|1.12.242.179|Opera|roflol|6|\
             26388279068220|1|-1|1099511997926|",
        )
        .unwrap();
        assert_eq!((t, ty), (1_347_529_090_363, OpType::Update(7)));
        assert_eq!(deduce(&op).unwrap(), OpType::Update(7));
        let p = params_of(ty, &op).unwrap();
        assert_eq!(p["replyToCommentId"], Value::Int(1_099_511_997_926));
        assert_eq!(op["tagIds"], J::Array(Vec::new()));
        let (_, ty, op) = decode_event(
            "1347681355202|0|1|35184372090466|Rahim|Zaland|female|611712000000|1347681355202|\
             58.147.130.150|Firefox|953|tk;uz;en|Rahim@x.com|1671;1747||1,2009;2,2009",
        )
        .unwrap();
        assert_eq!(deduce(&op).unwrap(), ty);
        assert_eq!(op["workAt"], serde_json::json!([[1, 2009], [2, 2009]]));
        let e = element_params(
            &params_of(ty, &op).unwrap(),
            Element::Organisation("workFrom"),
            &op["workAt"][0],
        )
        .unwrap();
        assert_eq!(e["organisationId"], Value::Int(1));
    }

    #[test]
    fn types_parse_and_every_read_is_translated() {
        let translated: Vec<String> = (1..=14)
            .map(OpType::Complex)
            .chain((1..=7).map(OpType::Short))
            .filter(|t| t.translated_read())
            .map(OpType::code)
            .collect();
        assert_eq!(
            translated,
            [
                "IC1", "IC2", "IC3", "IC4", "IC5", "IC6", "IC7", "IC8", "IC9", "IC10", "IC11",
                "IC12", "IC13", "IC14", "IS1", "IS2", "IS3", "IS4", "IS5", "IS6", "IS7"
            ]
        );
        assert_eq!(OpType::parse("IU8"), Some(OpType::Update(8)));
        assert_eq!(OpType::parse("IC15"), None);
    }
}
