//! The handshake (TS-22): the client sends the magic bytes and four
//! proposals; the server answers with a version, with its manifest of
//! versions, from which the client then chooses, or with zero.
//! (<https://neo4j.com/docs/bolt/current/bolt/handshake/>, read
//! 2026-12-24; behaviour measured on Neo4j 2026.09.0, rmp #509.)
//!
//! [`Server`] and [`Client`] hold no bytes: the caller keeps what it
//! received and calls `advance` with all of it, from the first byte that
//! was not taken.

/// The first bytes of every connection.
pub(crate) const MAGIC: [u8; 4] = [0x60, 0x60, 0xB0, 0x17];
/// The proposal of manifest version 1, and the head of the manifest.
const MANIFEST: [u8; 4] = [0, 0, 1, 0xFF];
/// The answer of a peer that supports none of the versions.
const NONE: [u8; 4] = [0; 4];
/// The versions of [`Version::SUPPORTED`] as ranges, highest first: the
/// range below the minor version, the minor version and the major one.
/// Version 5.5 lies in none.
const RANGES: [[u8; 4]; 3] = [[0, 1, 1, 6], [0, 2, 8, 5], [0, 4, 4, 5]];
/// The most entries of a manifest that a client reads.
const MAX_ENTRIES: u64 = 256;

/// A version of Bolt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Version {
    /// The major version.
    pub(crate) major: u8,
    /// The minor version.
    pub(crate) minor: u8,
}

impl Version {
    /// The supported versions, in ascending order. No version 5.5 exists.
    pub(crate) const SUPPORTED: [Version; 10] = [
        Version::new(5, 0),
        Version::new(5, 1),
        Version::new(5, 2),
        Version::new(5, 3),
        Version::new(5, 4),
        Version::new(5, 6),
        Version::new(5, 7),
        Version::new(5, 8),
        Version::new(6, 0),
        Version::new(6, 1),
    ];

    /// The version `major`.`minor`, supported or not.
    pub(crate) const fn new(major: u8, minor: u8) -> Version {
        Version { major, minor }
    }

    /// Whether the version has the structures `Vector` and
    /// `UnsupportedType`.
    pub(crate) fn has_vector(self) -> bool {
        self >= Version::new(6, 0)
    }

    /// Whether the version has PackStream 1.1 and its UUID.
    pub(crate) fn has_uuid(self) -> bool {
        self >= Version::new(6, 1)
    }

    /// The highest supported version of `major` from `minor` down to
    /// `minor - range`.
    fn in_range([_, range, minor, major]: [u8; 4]) -> Option<Version> {
        Version::SUPPORTED
            .into_iter()
            .rfind(|v| v.major == major && v.minor <= minor && v.minor >= minor - range)
    }

    /// The version of `bytes` alone, without a range.
    fn single([_, range, minor, major]: [u8; 4]) -> Option<Version> {
        let v = Version::new(major, minor);
        (range == 0 && Version::SUPPORTED.contains(&v)).then_some(v)
    }

    fn bytes(self) -> [u8; 4] {
        [0, 0, self.minor, self.major]
    }
}

/// What a call of `advance` decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// This many bytes were taken; the handshake needs more after them.
    More(usize),
    /// This many bytes were taken; the connection has this version.
    Agreed(usize, Version),
    /// No version. The connection is closed once the bytes to send, if
    /// any, are sent.
    Refused,
}

/// A number of base 128, least significant digits first, at the start of
/// `input`, with the bytes after it. `Ok(None)` when it is not complete,
/// `Err` when it does not fit 64 bits in ten bytes.
fn number(input: &[u8]) -> Result<Option<(u64, &[u8])>, ()> {
    let mut n = 0u64;
    for (i, &b) in input.iter().take(10).enumerate() {
        let digits = u64::from(b & 0x7F);
        let shifted = digits << (7 * i);
        if shifted >> (7 * i) != digits {
            return Err(());
        }
        n |= shifted;
        if b & 0x80 == 0 {
            return Ok(Some((n, &input[i + 1..])));
        }
    }
    if input.len() < 10 { Ok(None) } else { Err(()) }
}

/// The server's side.
#[derive(Debug, Default)]
pub(crate) struct Server {
    /// The manifest was sent; the client's choice comes next.
    offered: bool,
}

impl Server {
    /// The next step on `input`, the bytes received and not yet taken; the
    /// answer is appended to `out`.
    pub(crate) fn advance(&mut self, input: &[u8], out: &mut Vec<u8>) -> Step {
        if self.offered {
            return Server::choice(input);
        }
        let seen = input.len().min(4);
        if input[..seen] != MAGIC[..seen] {
            return Step::Refused;
        }
        let Some(proposals) = input.get(4..20) else {
            return Step::More(0);
        };
        let (proposals, _) = proposals.as_chunks::<4>();
        // A range below minor version 0 is malformed wherever it is.
        if proposals.iter().any(|p| p[1] > p[2]) {
            return Step::Refused;
        }
        for &p in proposals {
            // `00 00 vv FF` proposes a manifest version, with a range.
            if p[3] == MANIFEST[3] {
                if (p[2] - p[1]..=p[2]).contains(&MANIFEST[2]) {
                    out.extend_from_slice(&MANIFEST);
                    out.push(RANGES.len() as u8);
                    for r in RANGES.iter().rev() {
                        out.extend_from_slice(r);
                    }
                    // No capabilities.
                    out.push(0);
                    self.offered = true;
                    return Step::More(20);
                }
            } else if let Some(v) = Version::in_range(p) {
                out.extend_from_slice(&v.bytes());
                return Step::Agreed(20, v);
            }
        }
        out.extend_from_slice(&NONE);
        Step::Refused
    }

    /// The client's choice from the manifest: a version and capabilities,
    /// which must be a subset of those offered, so none.
    fn choice(input: &[u8]) -> Step {
        let Some((&version, rest)) = input.split_first_chunk::<4>() else {
            return Step::More(0);
        };
        match (Version::single(version), number(rest)) {
            (Some(_), Ok(None)) => Step::More(0),
            (Some(v), Ok(Some((0, rest)))) => Step::Agreed(input.len() - rest.len(), v),
            _ => Step::Refused,
        }
    }
}

/// The client's side.
#[derive(Debug)]
pub(crate) struct Client;

impl Client {
    /// Appends the magic bytes and the proposals: the manifest, then every
    /// supported version, highest first.
    pub(crate) fn start(out: &mut Vec<u8>) -> Client {
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&MANIFEST);
        for r in RANGES {
            out.extend_from_slice(&r);
        }
        Client
    }

    /// The next step on `input`, the bytes received and not yet taken; the
    /// choice from a manifest is appended to `out`.
    pub(crate) fn advance(&mut self, input: &[u8], out: &mut Vec<u8>) -> Step {
        let Some((&answer, rest)) = input.split_first_chunk::<4>() else {
            return Step::More(0);
        };
        if answer != MANIFEST {
            return match Version::single(answer) {
                Some(v) => Step::Agreed(4, v),
                None => Step::Refused,
            };
        }
        let (n, rest) = match number(rest) {
            Ok(Some((n, rest))) if n <= MAX_ENTRIES => (n as usize, rest),
            Ok(None) => return Step::More(0),
            _ => return Step::Refused,
        };
        let Some((entries, rest)) = rest.split_at_checked(4 * n) else {
            return Step::More(0);
        };
        let rest = match number(rest) {
            Ok(Some((_, rest))) => rest,
            Ok(None) => return Step::More(0),
            Err(()) => return Step::Refused,
        };
        let (entries, _) = entries.as_chunks::<4>();
        if entries.iter().any(|e| e[1] > e[2]) {
            return Step::Refused;
        }
        let best = entries.iter().filter_map(|&e| Version::in_range(e)).max();
        out.extend_from_slice(&best.map_or(NONE, Version::bytes));
        out.push(0);
        match best {
            Some(v) => Step::Agreed(input.len() - rest.len(), v),
            None => Step::Refused,
        }
    }
}
