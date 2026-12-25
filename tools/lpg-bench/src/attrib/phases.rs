//! The phases of a statement that crosses the Bolt endpoints (rmp #518):
//! which part of the client or the server a stack belongs to, for the CPU
//! samples and the allocations of a profiled run ([`super::hot`]).
//!
//! A stack is walked from its leaf outward. Its *phase* is that of the
//! first function that names one, so that what `std`, tokio and the
//! kernel do for a function counts as that function's; but the engine's
//! work below the reader of contents is `contents`. Its *side* is the
//! first of `lpg::bolt::server` and `lpg::bolt::client` on it.
//!
//! | Phase | Functions |
//! |---|---|
//! | `handshake` | the version handshake |
//! | `encode` | values and messages to PackStream |
//! | `decode` | PackStream to messages and values |
//! | `framing` | messages to and from chunks |
//! | `contents` | the server's reading of the contents of the elements it returns |
//! | `send` | the output buffers and the writes to the transport |
//! | `receive` | the reads from the transport and the hand-over of what they hold |
//! | `state machine` | the other functions of the endpoints: requests, transactions, limits, results |
//! | `engine` | lpg outside its Bolt endpoints |
//! | `benchmark` | `lpg_bench`, the digest of the rows included |
//! | `runtime` | none of these on the stack: tokio's scheduler, the kernel's work for it |
//!
//! Work that the endpoint hands to another thread, as the server does with
//! most of a statement's execution and the reading of contents, has a
//! phase and no side: only the endpoint's own stacks name one.
//!
//! `perf` walks frame pointers and does not see inlined functions: a
//! function inlined into one of another phase counts there. heaptrack
//! resolves inlined frames.

use std::collections::BTreeMap;
use std::fmt;

/// The end of a connection a stack belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Side {
    /// `lpg::bolt::Client`.
    Client,
    /// `lpg::bolt::Server`.
    Server,
}

/// A phase (module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[allow(missing_docs)]
pub enum Phase {
    Handshake,
    Encode,
    Decode,
    Framing,
    Contents,
    Send,
    Receive,
    StateMachine,
    Engine,
    Benchmark,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Phase::Handshake => "handshake",
            Phase::Encode => "encode",
            Phase::Decode => "decode",
            Phase::Framing => "framing",
            Phase::Contents => "contents",
            Phase::Send => "send",
            Phase::Receive => "receive",
            Phase::StateMachine => "state machine",
            Phase::Engine => "engine",
            Phase::Benchmark => "benchmark",
        }
    }
}

/// Where a stack, or a part of one, belongs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    /// The end, `None` outside the endpoints.
    pub side: Option<Side>,
    /// The phase, `None` for `runtime`.
    pub phase: Option<Phase>,
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let phase = self.phase.map_or("runtime", Phase::name);
        match self.side {
            Some(Side::Client) => write!(f, "client: {phase}"),
            Some(Side::Server) => write!(f, "server: {phase}"),
            None => f.write_str(phase),
        }
    }
}

/// The phases by module path; the first that a function's path starts with
/// decides.
const PATHS: [(&str, Phase); 35] = [
    ("lpg::api::contents::Reader", Phase::Contents),
    ("lpg::ops::bulk::export::read_contents", Phase::Contents),
    ("lpg::bolt::handshake", Phase::Handshake),
    ("lpg::bolt::server::shake_hands", Phase::Handshake),
    ("lpg::bolt::framing", Phase::Framing),
    ("lpg::bolt::packstream::Reader", Phase::Decode),
    ("lpg::bolt::packstream", Phase::Encode),
    ("lpg::bolt::value::push", Phase::Decode),
    ("lpg::bolt::value::date", Phase::Decode),
    ("lpg::bolt::value::time", Phase::Decode),
    ("lpg::bolt::value::offset", Phase::Decode),
    ("lpg::bolt::value::carried", Phase::Decode),
    ("lpg::bolt::value::timestamp", Phase::Decode),
    ("lpg::bolt::value", Phase::Encode),
    ("lpg::bolt::message::read", Phase::Decode),
    ("lpg::bolt::message::head", Phase::Decode),
    ("lpg::bolt::message::row", Phase::Encode),
    ("lpg::bolt::message::Row", Phase::Encode),
    ("lpg::bolt::message::with_map", Phase::Encode),
    ("lpg::bolt::message::success", Phase::Encode),
    ("lpg::bolt::message::failure", Phase::Encode),
    ("lpg::bolt::message::ignored", Phase::Encode),
    ("lpg::bolt::client::message::reply", Phase::Decode),
    ("lpg::bolt::client::message::values", Phase::Decode),
    ("lpg::bolt::client::message::fields", Phase::Decode),
    ("lpg::bolt::client::message::failure", Phase::Decode),
    ("lpg::bolt::client::message::columns", Phase::Decode),
    ("lpg::bolt::client::message", Phase::Encode),
    ("lpg::bolt::server::output", Phase::Send),
    ("lpg::bolt::server::link", Phase::Receive),
    ("lpg::bolt::client::link", Phase::Receive),
    ("lpg::bolt", Phase::StateMachine),
    ("lpg::bench", Phase::Benchmark),
    ("lpg", Phase::Engine),
    ("lpg_bench", Phase::Benchmark),
];

/// The methods of the client's link that send.
const CLIENT_SENDS: [&str; 3] = [">::poll_out", ">::flush", ">::ask"];

/// `f` starts with the path `p`, whole segments or generic arguments.
fn under(f: &str, p: &str) -> bool {
    f.strip_prefix(p)
        .is_some_and(|r| !r.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
}

impl Place {
    /// What one demangled function says; nothing for a function of neither
    /// crate, for the counting transport of the benchmark, which forwards
    /// each call, and for `lpg::types`, whose values every phase makes.
    #[must_use]
    pub fn of(function: &str) -> Place {
        let f = function.trim_start_matches(['<', '&']);
        let f = f.strip_prefix("mut ").unwrap_or(f);
        if under(f, "lpg_bench::tasks::bolt::Counted") || under(f, "lpg::types") {
            return Place::default();
        }
        let side = if under(f, "lpg::bolt::server") {
            Some(Side::Server)
        } else if under(f, "lpg::bolt::client") {
            Some(Side::Client)
        } else {
            None
        };
        let sends =
            under(f, "lpg::bolt::client::link") && CLIENT_SENDS.iter().any(|m| f.contains(m));
        let phase = if sends {
            Some(Phase::Send)
        } else {
            PATHS.iter().find(|(p, _)| under(f, p)).map(|(_, k)| *k)
        };
        Place { side, phase }
    }

    /// This part of a stack with the part `outer` to it.
    #[must_use]
    pub fn or(self, outer: Place) -> Place {
        Place {
            side: self.side.or(outer.side),
            phase: match (self.phase, outer.phase) {
                (Some(Phase::Engine), Some(Phase::Contents)) => Some(Phase::Contents),
                (inner, outer) => inner.or(outer),
            },
        }
    }
}

/// Counts by place.
pub type Tally = BTreeMap<Place, u64>;

/// Whether `t` holds work of the Bolt endpoints; only then is it shown.
#[must_use]
pub fn crosses_bolt(t: &Tally) -> bool {
    t.keys().any(|p| p.side.is_some())
}

/// The rows of `t`, the largest first.
#[must_use]
pub fn rows(t: &Tally) -> Vec<(String, u64)> {
    let mut v: Vec<(String, u64)> = t.iter().map(|(p, n)| (p.to_string(), *n)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}
