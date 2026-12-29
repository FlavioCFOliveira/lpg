//! The messages of the server endpoint (TS-22 Messages): the requests it
//! reads, the answers it writes and the errors of Neo4j that they carry.
//!
//! The answers are those that Neo4j 2026.09.0 gave to the same bytes (rmp
//! #514, `tools/bolt-drivers/records/neo4j`).
//! (<https://neo4j.com/docs/bolt/current/bolt/message/>, read 2026-12-24.)

use std::time::Duration;

use super::packstream::{self as ps, Limits, Reader};
use super::value::{self, Contents, EdgeContent, NodeContent};
use super::{FIELD, PROTOCOL, Version, WireError, chain, tag};
use crate::api::Parameters;
use crate::api::contents::Row;
use crate::error::Error;
use crate::gqlstatus::{DiagnosticRecord, GqlStatus, Severity, StatusObject, codes};
use crate::storage::error::Error as StorageError;
use crate::sync::Arc;
use crate::tx::status::Reason;
use crate::types::{Value, limits};

/// The codes of Neo4j for errors of the protocol.
const INVALID: &str = "Neo.ClientError.Request.Invalid";
const INVALID_FORMAT: &str = "Neo.ClientError.Request.InvalidFormat";
const NO_DATABASE: &str = "Neo.ClientError.Database.DatabaseNotFound";
const UNAUTHORIZED: &str = "Neo.ClientError.Security.Unauthorized";

/// The fields of a request of `version`, or `None` if the version has no
/// such request.
pub(super) fn fields_of(request: u8, version: Version) -> Option<usize> {
    let since = |minor, fields| (version >= Version::new(5, minor)).then_some(fields);
    match request {
        tag::HELLO | tag::BEGIN | tag::PULL | tag::DISCARD => Some(1),
        tag::GOODBYE | tag::RESET | tag::COMMIT | tag::ROLLBACK => Some(0),
        tag::RUN | tag::ROUTE => Some(3),
        tag::LOGON => since(1, 1),
        tag::LOGOFF => since(1, 0),
        tag::TELEMETRY => since(4, 1),
        _ => None,
    }
}

/// The name of a request.
fn name(request: u8) -> &'static str {
    match request {
        tag::HELLO => "HELLO",
        tag::GOODBYE => "GOODBYE",
        tag::RESET => "RESET",
        tag::RUN => "RUN",
        tag::BEGIN => "BEGIN",
        tag::COMMIT => "COMMIT",
        tag::ROLLBACK => "ROLLBACK",
        tag::DISCARD => "DISCARD",
        tag::PULL => "PULL",
        tag::TELEMETRY => "TELEMETRY",
        tag::ROUTE => "ROUTE",
        tag::LOGON => "LOGON",
        tag::LOGOFF => "LOGOFF",
        _ => "message",
    }
}

/// A request that failed: what `FAILURE` says of it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Fault {
    pub(super) error: Error,
    /// Neo4j's code.
    pub(super) code: &'static str,
    /// The connection ends after the answer.
    pub(super) closes: bool,
}

impl From<Error> for Fault {
    /// A failure of the engine.
    fn from(error: Error) -> Fault {
        Fault {
            code: neo4j_code(&error),
            error,
            closes: false,
        }
    }
}

impl From<WireError> for Fault {
    /// A message that cannot be read, or a value that cannot be sent.
    fn from(e: WireError) -> Fault {
        let mut fault = Fault::from(Error::from(e));
        if e == WireError::Fields {
            fault.code = INVALID_FORMAT;
        }
        fault
    }
}

impl Fault {
    fn new(code: &'static str, error: Error) -> Fault {
        Fault {
            error,
            code,
            closes: false,
        }
    }

    /// `request` cannot follow what came before it: the connection ends.
    pub(super) fn state(request: u8, state: &str) -> Fault {
        let what = format!("{} is not allowed in the state {state}", name(request));
        Fault {
            closes: true,
            ..Fault::new(INVALID, chain(&[PROTOCOL, (codes::C08N10, &what)]))
        }
    }

    /// A message that is not a structure.
    pub(super) fn no_structure() -> Fault {
        let links = [
            (codes::C22G03, "invalid value type: a message"),
            (codes::C22N01, "a message must be a structure"),
        ];
        Fault::new(INVALID, chain(&links))
    }

    /// `request` has the wrong number of fields.
    pub(super) fn field_count(request: u8, got: usize, want: usize) -> Fault {
        let what = format!("{} has {got} fields and must have {want}", name(request));
        let links = [
            (codes::C08N11, "the request is not valid"),
            (codes::C22N57, what.as_str()),
        ];
        Fault::new(INVALID_FORMAT, chain(&links))
    }

    /// `PULL` or `DISCARD` of a result that is not open.
    pub(super) fn no_result() -> Fault {
        let links = [PROTOCOL, (codes::C22004, "no result with this qid is open")];
        Fault::new(INVALID_FORMAT, chain(&links))
    }

    /// The field `what` is of another type than `want`. `outer` counts the
    /// messages that name the field, as in Neo4j.
    fn wrong_type(outer: usize, what: &str, want: &str) -> Fault {
        let last = format!("{what} must be {want}");
        let mut links = vec![PROTOCOL];
        links.extend(std::iter::repeat_n(FIELD, outer - 1));
        links.push((codes::C22G03, "invalid value type"));
        links.push((codes::C22N01, &last));
        Fault::new(INVALID, chain(&links))
    }

    /// The field `what` is absent or null.
    fn missing(outer: usize, what: &str) -> Fault {
        let last = format!("{what} is missing");
        let mut links = vec![PROTOCOL];
        links.extend(std::iter::repeat_n(FIELD, outer - 1));
        links.push((codes::C22N05, "input failed validation"));
        links.push((codes::C22004, &last));
        Fault::new(INVALID, chain(&links))
    }

    /// The field `what` has a value that it may not have.
    fn refused(status: GqlStatus, what: &str) -> Fault {
        Fault::new(INVALID, chain(&[PROTOCOL, FIELD, (status, what)]))
    }

    /// The scheme or the credentials are refused (FR-BOLT-013).
    pub(super) fn unauthorized() -> Fault {
        let e = Error::new(
            codes::C42NFF,
            "permission denied: the authentication was refused",
        );
        Fault {
            closes: true,
            ..Fault::new(UNAUTHORIZED, e)
        }
    }

    /// The principal may not act as another (FR-BOLT-012).
    pub(super) fn no_impersonation() -> Fault {
        Error::new(
            codes::C42NFF,
            "permission denied: the impersonation was refused",
        )
        .into()
    }

    /// `db` names no graph and no schema (FR-BOLT-007).
    pub(super) fn no_place(route: bool) -> Fault {
        let what = "graph reference not found: db names no graph and no schema";
        let links = if route {
            [(codes::C22000, "data exception"), (codes::C22N51, what)]
        } else {
            [(codes::C42001, "invalid syntax"), (codes::C42N00, what)]
        };
        Fault::new(NO_DATABASE, chain(&links))
    }

    /// A text that is no bookmark of this database (FR-BOLT-017).
    pub(super) fn bookmark() -> Fault {
        Error::new(
            codes::C08N12,
            "failed to parse bookmark: it is not one of this database",
        )
        .into()
    }

    /// A bookmark of a commit that this database does not have.
    pub(super) fn later_bookmark() -> Fault {
        let what = "database not up to requested bookmark: it does not have that commit";
        chain(&[(codes::C08N13, what), (codes::C08N13, what)]).into()
    }

    /// The request was stopped by a `RESET`.
    pub(super) fn reset() -> Fault {
        Reason::Cancelled.error().into()
    }
}

/// Neo4j's code of `e` (FR-BOLT-006): what `FAILURE` carries before Bolt
/// 5.7, and beside the GQLSTATUS from 5.7. The official drivers retry a
/// transaction that fails with a `TransientError`. The codes are those of
/// Neo4j's `Status.java` (@ `60ecacb`, studied only) for the same failure:
/// where Neo4j has the GQLSTATUS too, the one it was measured to send with
/// it (rmp #514), and else the one whose description fits.
pub(super) fn neo4j_code(e: &Error) -> &'static str {
    // By the message: the error also says where its request ran (GA08).
    let timed_out =
        || e.message() == Error::from(StorageError::Stopped(Reason::TimedOut)).message();
    let caused_by = |code| e.cause().is_some_and(|c| c.code() == code);
    match e.code() {
        // The transaction may be stored (TS-16 Unknown outcome): never a
        // `TransientError`, after which a driver would write it twice.
        "08007" => "Neo.DatabaseError.Transaction.TransactionCommitFailed",
        "08N03" => "Neo.ClientError.Statement.AccessMode",
        "08N09" => "Neo.TransientError.General.DatabaseUnavailable",
        "08N12" => "Neo.ClientError.Transaction.InvalidBookmark",
        "08N13" => "Neo.TransientError.Transaction.BookmarkTimeout",
        "22012" => "Neo.ClientError.Statement.ArithmeticError",
        "22G03" => "Neo.ClientError.Statement.TypeError",
        "22N77" | "22N78" | "22N79" | "G1000" | "G1001" | "G1002" | "G1003" | "G2000" => {
            "Neo.ClientError.Schema.ConstraintValidationFailed"
        }
        "25N05" => "Neo.ClientError.Transaction.TransactionNotFound",
        "25N11" => "Neo.TransientError.Transaction.Outdated",
        "25N14" if timed_out() => {
            "Neo.ClientError.Transaction.TransactionTimedOutClientConfiguration"
        }
        "25N14" => "Neo.ClientError.Transaction.Terminated",
        "42002" if caused_by("42N81") => "Neo.ClientError.Statement.ParameterMissing",
        "42N02" => "Neo.ClientError.Statement.AccessMode",
        "42N08" => "Neo.ClientError.Procedure.ProcedureNotFound",
        "42NFF" => "Neo.ClientError.Security.Forbidden",
        "50N05" => "Neo.TransientError.Transaction.DeadlockDetected",
        "51N26" => "Neo.ClientError.Statement.UnsupportedOperationError",
        "51N40" => "Neo.DatabaseError.Database.UnableToStartDatabase",
        "51N66" => "Neo.TransientError.Request.ResourceExhaustion",
        "51N72" => "Neo.TransientError.General.MemoryPoolOutOfMemoryError",
        "51N73" => "Neo.ClientError.General.TransactionOutOfMemoryError",
        c => match &c[..2] {
            "08" => INVALID,
            "22" => "Neo.ClientError.Statement.ArgumentError",
            "25" | "2D" | "40" => "Neo.ClientError.Request.Invalid",
            "42" => "Neo.ClientError.Statement.SyntaxError",
            _ => "Neo.DatabaseError.General.UnknownError",
        },
    }
}

/// A request as it was received. It has no `Debug`: it may hold credentials
/// and parameters (FR-OBS-002).
pub(super) struct Request {
    pub(super) tag: u8,
    fields: std::vec::IntoIter<Value>,
}

/// The tag of `message` and its number of fields, `None` if it is not a
/// structure.
pub(super) fn head(message: &[u8], version: Version) -> Option<(u8, usize)> {
    let most = Limits::AUTHENTICATED;
    Reader::new(message, version, most).message().ok()
}

/// Reads the fields of `message` within `limits`.
///
/// # Errors
///
/// [`WireError`] for a field that is not a [`Value`] or is over the limits,
/// and for bytes after the last one.
pub(super) fn read(message: &[u8], version: Version, limits: Limits) -> Result<Request, WireError> {
    let mut r = Reader::new(message, version, limits);
    let (tag, n) = r.message()?;
    // At most 15: the head has four bits for them.
    let fields = (0..n)
        .map(|_| r.parameter())
        .collect::<Result<Vec<_>, _>>()?;
    r.finish()?;
    Ok(Request {
        tag,
        fields: fields.into_iter(),
    })
}

/// A message whose fields were read.
pub(super) enum Ask {
    Begin(Extra),
    Run(Arc<str>, Parameters, Extra),
    /// `ROUTE`: `db` and `imp_user`.
    Route(Name, Name),
    /// The fields of another message are few and small.
    Other(Request),
}

/// Reads `message` within `limits`, and then its fields. Returns them with the
/// bytes that they hold. `uuid` is the text of this database's.
///
/// # Errors
///
/// As [`read`]; the [`Fault`] of a field that is not what the message asks
/// for.
pub(super) fn ask(
    message: &[u8],
    version: Version,
    limits: Limits,
    uuid: &str,
) -> Result<Result<(Ask, u64), Fault>, WireError> {
    let mut r = read(message, version, limits)?;
    let fields = |r: &mut Request| {
        Ok(match r.tag {
            tag::BEGIN => {
                let extra = r.extra(uuid)?;
                let n = held(&extra.metadata);
                (Ask::Begin(extra), n)
            }
            tag::RUN => {
                let (text, parameters) = r.query()?;
                let extra = r.extra(uuid)?;
                let n = text.len() as u64 + held(&parameters) + held(&extra.metadata);
                (Ask::Run(text, parameters, extra), n)
            }
            tag::ROUTE => {
                let (db, imp_user) = r.route()?;
                (Ask::Route(db, imp_user), 0)
            }
            _ => (
                Ask::Other(Request {
                    tag: r.tag,
                    fields: std::mem::take(&mut r.fields),
                }),
                0,
            ),
        })
    };
    Ok(fields(&mut r))
}

/// The bytes that `p` holds.
fn held(p: &Parameters) -> u64 {
    // The nodes of the tree are at least about half full.
    let entry = 2 * size_of::<(String, Value)>();
    let of = |(k, v): (&String, &Value)| {
        // It was decoded within the limits, so it has a measure.
        (k.capacity() + entry) as u64 + limits::measure(v, u64::MAX).unwrap_or(u64::MAX)
    };
    p.iter().map(of).fold(0, u64::saturating_add)
}

/// Whether `e` says that the values need more memory than they were given.
pub(super) fn needs_memory(e: WireError) -> bool {
    e == WireError::Limit("the decoded message")
}

/// A dictionary of a request.
pub(super) struct Map(Arc<[(Arc<str>, Value)]>);

impl Map {
    /// The value of `key`, unless it is null.
    fn get(&self, key: &str) -> Option<&Value> {
        let found = self.0.iter().find(|(k, _)| &**k == key).map(|(_, v)| v);
        found.filter(|v| !matches!(v, Value::Null))
    }

    /// The text at `key`, if there is one.
    fn text(&self, outer: usize, key: &str) -> Result<Option<Arc<str>>, Fault> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(Fault::wrong_type(outer, key, "a string")),
        }
    }

    /// The integer at `key`, if there is one.
    fn int(&self, key: &str) -> Result<Option<i64>, Fault> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::Int(i)) => Ok(Some(*i)),
            Some(_) => Err(Fault::wrong_type(2, key, "an integer")),
        }
    }
}

/// A time limit that a client asks for (FR-BOLT-021).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Timeout {
    /// That of the endpoint: the client gave none, or a negative one.
    Default,
    /// None: the client gave 0.
    Never,
    After(Duration),
}

/// A name that a client may leave out.
type Name = Option<Arc<str>>;

/// What the bookmarks of a transaction ask for (TS-22 Bookmarks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Bookmarks {
    /// The latest commit that they name; 0 without a bookmark.
    Upto(u64),
    /// One is not a bookmark of this database.
    Foreign,
}

/// The bookmark of the commit `at` of the database `uuid`.
pub(super) fn bookmark(uuid: &str, at: u64) -> Value {
    Value::string(&format!("{uuid}:{at}"))
}

/// The commit that `bookmark` names, `None` if it is not the text that
/// [`bookmark`] gives.
fn named(uuid: &str, bookmark: &str) -> Option<u64> {
    let at = bookmark.strip_prefix(uuid)?.strip_prefix(':')?;
    let plain = at.bytes().all(|b| b.is_ascii_digit()) && (at == "0" || !at.starts_with('0'));
    if plain { at.parse().ok() } else { None }
}

/// What `BEGIN` and an auto-commit `RUN` say of a transaction.
pub(super) struct Extra {
    pub(super) bookmarks: Bookmarks,
    pub(super) timeout: Timeout,
    pub(super) metadata: Parameters,
    pub(super) read_only: bool,
    /// An empty name is an absent one (FR-BOLT-007).
    pub(super) db: Name,
    pub(super) imp_user: Name,
    /// Whether the client asks for the warnings of its statements; `None` if
    /// it does not say.
    pub(super) warnings: Option<bool>,
}

impl Request {
    /// The next field. The number of fields was checked.
    fn next(&mut self) -> Value {
        self.fields.next().unwrap_or(Value::Null)
    }

    /// The next field, a dictionary; `what` names it.
    pub(super) fn map(&mut self, what: &str) -> Result<Map, Fault> {
        match self.next() {
            Value::Record(r) => Ok(Map(r)),
            _ => Err(Fault::wrong_type(1, what, "a dictionary")),
        }
    }

    /// The query and the parameters of `RUN`.
    fn query(&mut self) -> Result<(Arc<str>, Parameters), Fault> {
        let Value::String(text) = self.next() else {
            return Err(Fault::wrong_type(1, "the query", "a string"));
        };
        let params = self.map("parameters")?;
        Ok((text, parameters(&params)))
    }

    /// The last field of `BEGIN` and `RUN`.
    fn extra(&mut self, uuid: &str) -> Result<Extra, Fault> {
        let map = self.map("extra")?;
        let bookmarks = bookmarks(&map, if self.tag == tag::RUN { 2 } else { 1 }, uuid)?;
        let timeout = match map.int("tx_timeout")? {
            Some(0) => Timeout::Never,
            Some(ms @ 1..) => Timeout::After(Duration::from_millis(ms.unsigned_abs())),
            _ => Timeout::Default,
        };
        let metadata = match map.get("tx_metadata") {
            None => Parameters::new(),
            Some(Value::Record(r)) => parameters(&Map(r.clone())),
            Some(_) => return Err(Fault::wrong_type(2, "tx_metadata", "a dictionary")),
        };
        let read_only = match map.text(2, "mode")?.as_deref() {
            None | Some("w") => false,
            Some("r") => true,
            Some(_) => return Err(Fault::refused(codes::C22N04, "mode must be r or w")),
        };
        let warnings = warnings(&map)?;
        Ok(Extra {
            warnings,
            bookmarks,
            timeout,
            metadata,
            read_only,
            db: map.text(2, "db")?.filter(|d| !d.is_empty()),
            imp_user: map.text(2, "imp_user")?,
        })
    }

    /// The fields of `ROUTE`: `db` and `imp_user`. The routing context and
    /// the bookmarks say nothing to a single instance.
    fn route(&mut self) -> Result<(Name, Name), Fault> {
        let typed = |v, want: fn(&Value) -> bool| {
            let wrong = [
                (codes::C22G03, "invalid value type"),
                (codes::C22N01, "a field of ROUTE is of the wrong type"),
            ];
            if want(&v) {
                Ok(v)
            } else {
                Err(Fault::new(INVALID, chain(&wrong)))
            }
        };
        typed(self.next(), |v| matches!(v, Value::Record(_)))?;
        typed(self.next(), |v| matches!(v, Value::List(_) | Value::Null))?;
        let extra = typed(self.next(), |v| matches!(v, Value::Record(_)))?;
        let Value::Record(extra) = extra else {
            unreachable!("checked above");
        };
        let extra = Map(extra);
        Ok((
            extra.text(2, "db")?.filter(|d| !d.is_empty()),
            extra.text(2, "imp_user")?,
        ))
    }

    /// The fields of `PULL` and `DISCARD`: how many rows, `None` for all, and
    /// of which result, `None` for the last.
    pub(super) fn portion(&mut self) -> Result<(Option<u64>, Option<i64>), Fault> {
        let map = self.map("extra")?;
        let n = match map.int("n")?.ok_or_else(|| Fault::missing(2, "n"))? {
            -1 => None,
            n @ 1.. => Some(n.unsigned_abs()),
            _ => return Err(Fault::refused(codes::C22N03, "n must be -1 or at least 1")),
        };
        Ok((n, map.int("qid")?.filter(|q| *q != -1)))
    }
}

fn parameters(map: &Map) -> Parameters {
    map.0
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

fn bookmarks(map: &Map, outer: usize, uuid: &str) -> Result<Bookmarks, Fault> {
    let wrong = || Fault::wrong_type(outer, "bookmarks", "a list of strings");
    let mut all = Bookmarks::Upto(0);
    match map.get("bookmarks") {
        None => {}
        Some(Value::List(l)) => {
            for b in l.iter() {
                let Value::String(b) = b else {
                    return Err(wrong());
                };
                all = match (all, named(uuid, b)) {
                    (Bookmarks::Upto(a), Some(at)) => Bookmarks::Upto(a.max(at)),
                    _ => Bookmarks::Foreign,
                };
            }
        }
        Some(_) => return Err(wrong()),
    }
    Ok(all)
}

/// The severity and the classification of the warnings of lpg, as Neo4j's
/// notification for 01G11 has them.
const SEVERITY: &str = "WARNING";
const CLASSIFICATION: &str = "UNRECOGNIZED";
/// Neo4j's code for 01G11, and the text that is its title and description
/// (Status Codes, "Aggregation skipped null"). The Java driver gives the
/// severity and the classification only of a status that has a code.
const SKIPPED_NULL: &str = "Neo.ClientNotification.Statement.AggregationSkippedNull";
const SKIPPED_NULL_TEXT: &str =
    "The query contains an aggregation function that skips null values.";

/// Whether the client asks for warnings, by `notifications_minimum_severity`
/// and `notifications_disabled_classifications`; `None` if it gives neither.
fn warnings(map: &Map) -> Result<Option<bool>, Fault> {
    let least = map.text(2, "notifications_minimum_severity")?;
    let severe = match least.as_deref() {
        None | Some("WARNING" | "INFORMATION") => true,
        Some("OFF") => false,
        Some(_) => {
            return Err(Fault::refused(
                codes::C22N04,
                "notifications_minimum_severity is not a severity",
            ));
        }
    };
    let disabled = match map.get("notifications_disabled_classifications") {
        Some(Value::List(l)) => Some(
            l.iter()
                .any(|c| matches!(c, Value::String(c) if &**c == CLASSIFICATION)),
        ),
        _ => None,
    };
    Ok((least.is_some() || disabled.is_some()).then(|| severe && disabled != Some(true)))
}

/// Checks the dictionary of `HELLO`; returns whether the client asks for the
/// warnings of the statements that do not say it themselves.
pub(super) fn hello(map: &Map, version: Version) -> Result<bool, Fault> {
    if map.text(1, "user_agent")?.is_none() {
        return Err(Fault::missing(1, "user_agent"));
    }
    if version >= Version::new(5, 3) {
        let named = |r: &Arc<[(Arc<str>, Value)]>| {
            matches!(Map(r.clone()).get("product"), Some(Value::String(_)))
        };
        if !matches!(map.get("bolt_agent"), Some(Value::Record(r)) if named(r)) {
            return Err(Fault::wrong_type(
                1,
                "bolt_agent",
                "a dictionary with a product",
            ));
        }
    }
    Ok(warnings(map)?.unwrap_or(true))
}

/// The scheme and the credentials of `HELLO` of 5.0 or of `LOGON`, in the
/// form that [`Authoriser::authenticate`](crate::auth::Authoriser) states.
pub(super) fn credentials(map: &Map) -> Result<(Arc<str>, String), Fault> {
    // The type of a field that may hold a secret is not told either.
    let text = |key| map.text(1, key).map_err(|_| Fault::unauthorized());
    // The Python driver sends an empty dictionary for no authentication.
    let scheme = text("scheme")?.unwrap_or_else(|| Arc::from("none"));
    let principal = text("principal")?.unwrap_or_default();
    let secret = text("credentials")?.unwrap_or_default();
    if principal.is_empty() && &*scheme != "basic" {
        return Ok((scheme, secret.to_string()));
    }
    if principal.contains(':') {
        return Err(Fault::unauthorized());
    }
    Ok((scheme, format!("{principal}:{secret}")))
}

/// Metadata of an answer.
pub(super) type Meta<'a> = Vec<(&'a str, Value)>;

/// A dictionary value.
pub(super) fn record(fields: Meta<'_>) -> Value {
    Value::Record(fields.into_iter().map(|(k, v)| (Arc::from(k), v)).collect())
}

/// Writes `fields` as a message `tag` with one dictionary.
fn with_map(out: &mut Vec<u8>, version: Version, tag: u8, fields: Meta<'_>) {
    out.clear();
    ps::structure(out, tag, 1);
    // What the endpoint sends of its own has no value that a version lacks,
    // and its texts were in a message or are its own.
    if value::encode(out, &record(fields), version, None, usize::MAX).is_err() {
        ps::null(out);
    }
}

/// Writes a `SUCCESS` with `fields`.
pub(super) fn success(out: &mut Vec<u8>, version: Version, fields: Meta<'_>) {
    with_map(out, version, tag::SUCCESS, fields);
}

/// Writes an `IGNORED`.
pub(super) fn ignored(out: &mut Vec<u8>) {
    out.clear();
    ps::structure(out, tag::IGNORED, 0);
}

/// Writes a `FAILURE` for `fault`.
pub(super) fn failure(out: &mut Vec<u8>, version: Version, fault: &Fault) {
    let e = &fault.error;
    let fields = if version < Version::new(5, 7) {
        vec![
            ("code", Value::string(fault.code)),
            ("message", Value::string(e.message())),
        ]
    } else {
        let mut fields = vec![("neo4j_code", Value::string(fault.code))];
        fields.extend(described(e, fault.code));
        fields
    };
    with_map(out, version, tag::FAILURE, fields);
}

/// The keys of the standard in a diagnostic record (GA08). Neo4j's
/// `OPERATION_CODE` is a string.
fn diagnostics(r: &DiagnosticRecord) -> Meta<'static> {
    vec![
        ("OPERATION", Value::string(r.operation())),
        (
            "OPERATION_CODE",
            Value::string(&r.operation_code().to_string()),
        ),
        ("CURRENT_SCHEMA", Value::string(r.current_schema())),
    ]
}

/// The `statuses` of a `SUCCESS` from 5.6: the objects of a statement, the
/// primary one first, without its warnings unless the client asks for them.
pub(super) fn statuses(all: &[StatusObject], warnings: bool) -> Value {
    let of = |s: &StatusObject| {
        let c = s.status().condition();
        let mut diagnostics = diagnostics(s.record());
        // Neo4j's form of the text, which leaves out the class `warning`.
        let text = match (c.severity, c.subclass) {
            (Severity::Warning, sub) => {
                diagnostics.push(("_severity", Value::string(SEVERITY)));
                diagnostics.push(("_classification", Value::string(CLASSIFICATION)));
                format!("warn: {}", sub.unwrap_or(c.class))
            }
            (_, Some(sub)) => format!("note: {} - {sub}", c.class),
            (_, None) => format!("note: {}", c.class),
        };
        let mut fields = vec![
            ("gql_status", Value::string(s.status().code())),
            ("status_description", Value::string(&text)),
        ];
        if s.status().code() == "01G11" {
            fields.push(("neo4j_code", Value::string(SKIPPED_NULL)));
            fields.push(("title", Value::string(SKIPPED_NULL_TEXT)));
            fields.push(("description", Value::string(SKIPPED_NULL_TEXT)));
        }
        fields.push(("diagnostic_record", record(diagnostics)));
        record(fields)
    };
    Value::List(
        all.iter()
            .filter(|s| warnings || s.status().severity() != Severity::Warning)
            .map(of)
            .collect(),
    )
}

/// The fields of a `FAILURE` or of a cause from 5.7. `code` classifies it.
fn described(e: &Error, code: &str) -> Meta<'static> {
    let c = e.status().condition();
    let of = c.subclass.map(|s| format!(" - {s}")).unwrap_or_default();
    let class = if code.starts_with("Neo.ClientError") {
        "CLIENT_ERROR"
    } else if code.starts_with("Neo.TransientError") {
        "TRANSIENT_ERROR"
    } else {
        "DATABASE_ERROR"
    };
    let mut diagnostics = diagnostics(&e.record());
    diagnostics.push(("_classification", Value::string(class)));
    if let Some(p) = e.position() {
        let int = |n: usize| Value::Int(i64::try_from(n).unwrap_or(i64::MAX));
        let at = vec![
            ("offset", int(p.offset)),
            ("line", Value::Int(i64::from(p.line))),
            ("column", Value::Int(i64::from(p.column))),
        ];
        diagnostics.push(("_position", record(at)));
    }
    let mut fields = vec![
        ("gql_status", Value::string(e.code())),
        ("message", Value::string(e.message())),
        (
            "description",
            Value::string(&format!("error: {}{of}. {}", c.class, e.message())),
        ),
        ("diagnostic_record", record(diagnostics)),
    ];
    if let Some(cause) = e.cause() {
        fields.push(("cause", record(described(cause, neo4j_code(cause)))));
    }
    fields
}

impl Contents for Row<'_> {
    fn node(&self, id: u64) -> Option<NodeContent<'_>> {
        let (labels, properties) = Row::node(self, id)?;
        Some(NodeContent { labels, properties })
    }

    fn edge(&self, id: u64) -> Option<EdgeContent<'_>> {
        // Bolt has no undirected relationship (module documentation of
        // [`crate::bolt`]).
        let (kind, start, end, _, properties) = Row::edge(self, id)?;
        Some(EdgeContent {
            kind,
            start: *start,
            end: *end,
            properties,
        })
    }
}

/// Writes a `RECORD` with `row`, of at most `max` bytes.
///
/// # Errors
///
/// [`WireError::TooLarge`] for a longer one, and [`WireError::Unsendable`]
/// for a value that the version cannot carry; `out` then holds nothing of
/// use.
pub(super) fn row(
    out: &mut Vec<u8>,
    row: &Row<'_>,
    version: Version,
    max: usize,
) -> Result<(), WireError> {
    out.clear();
    ps::structure(out, tag::RECORD, 1);
    ps::list(out, row.values.len())?;
    for v in row.values {
        let left = max.checked_sub(out.len()).ok_or(WireError::TooLarge)?;
        value::encode(out, v, version, Some(row), left)?;
    }
    Ok(())
}
