//! PackStream 1.0 and 1.1: the markers and the data after them (TS-22).
//!
//! Written from the specification
//! (<https://neo4j.com/docs/bolt/current/packstream/>, read 2026-12-24).
//! Writing uses the shortest form, which the specification asks for;
//! reading accepts every form. A marker that the specification does not
//! define is an error.

use std::fmt;

use super::{Version, WireError};
use crate::types::limits;

const MALFORMED_END: WireError = WireError::Malformed("the message ends inside a value");

/// Appends null.
pub(crate) fn null(out: &mut Vec<u8>) {
    out.push(0xC0);
}

/// Appends a boolean.
pub(crate) fn bool(out: &mut Vec<u8>, v: bool) {
    out.push(if v { 0xC3 } else { 0xC2 });
}

/// Appends a float.
pub(crate) fn float(out: &mut Vec<u8>, v: f64) {
    out.push(0xC1);
    out.extend_from_slice(&v.to_bits().to_be_bytes());
}

/// Appends an integer in its shortest form.
pub(crate) fn int(out: &mut Vec<u8>, v: i64) {
    if (-16..=127).contains(&v) {
        out.push(v as u8);
    } else if let Ok(v) = i8::try_from(v) {
        out.extend_from_slice(&[0xC8, v.cast_unsigned()]);
    } else if let Ok(v) = i16::try_from(v) {
        out.push(0xC9);
        out.extend_from_slice(&v.to_be_bytes());
    } else if let Ok(v) = i32::try_from(v) {
        out.push(0xCA);
        out.extend_from_slice(&v.to_be_bytes());
    } else {
        out.push(0xCB);
        out.extend_from_slice(&v.to_be_bytes());
    }
}

/// Appends a size after the marker of its width: `wide` is the marker of
/// one byte, followed by those of two and four.
fn size(out: &mut Vec<u8>, wide: u8, n: usize) -> Result<(), WireError> {
    if let Ok(n) = u8::try_from(n) {
        out.extend_from_slice(&[wide, n]);
    } else if let Ok(n) = u16::try_from(n) {
        out.push(wide + 1);
        out.extend_from_slice(&n.to_be_bytes());
    } else if let Ok(n) = i32::try_from(n) {
        out.push(wide + 2);
        out.extend_from_slice(&n.to_be_bytes());
    } else {
        return Err(WireError::Unsendable(
            "more than 2^31 - 1 elements or bytes",
        ));
    }
    Ok(())
}

fn tiny_or_size(out: &mut Vec<u8>, tiny: u8, wide: u8, n: usize) -> Result<(), WireError> {
    if n < 16 {
        out.push(tiny | n as u8);
        Ok(())
    } else {
        size(out, wide, n)
    }
}

/// Appends a byte string.
///
/// # Errors
///
/// [`WireError::Unsendable`] over 2^31 − 1 bytes, as for the next three.
pub(crate) fn bytes(out: &mut Vec<u8>, v: &[u8]) -> Result<(), WireError> {
    size(out, 0xCC, v.len())?;
    out.extend_from_slice(v);
    Ok(())
}

/// Appends a string.
pub(crate) fn string(out: &mut Vec<u8>, v: &str) -> Result<(), WireError> {
    tiny_or_size(out, 0x80, 0xD0, v.len())?;
    out.extend_from_slice(v.as_bytes());
    Ok(())
}

/// Appends the head of a list; its `n` elements follow.
pub(crate) fn list(out: &mut Vec<u8>, n: usize) -> Result<(), WireError> {
    tiny_or_size(out, 0x90, 0xD4, n)
}

/// Appends the head of a dictionary; `n` strings and values follow.
pub(crate) fn map(out: &mut Vec<u8>, n: usize) -> Result<(), WireError> {
    tiny_or_size(out, 0xA0, 0xD8, n)
}

/// Appends the head of a structure; its fields, at most 15, follow.
pub(crate) fn structure(out: &mut Vec<u8>, tag: u8, fields: u8) {
    debug_assert!(fields < 16, "a structure has at most 15 fields");
    out.extend_from_slice(&[0xB0 | fields, tag]);
}

/// Appends a UUID, which only PackStream 1.1 has.
#[cfg(test)]
pub(crate) fn uuid(out: &mut Vec<u8>, v: &[u8; 16]) {
    out.push(0xE0);
    out.extend_from_slice(v);
}

/// The bounds on what a peer sends (TS-22 Limits on received bytes).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// The most bytes of one message, for
    /// [`Dechunker`](super::framing::Dechunker).
    pub(crate) message: usize,
    /// The most bytes of memory that decoding one message takes at any
    /// time: the values, their boxes, the headers of their shared parts,
    /// and the vector that a list or a dictionary is copied from. It is
    /// never less than [`limits::measure`] counts for the value.
    pub(crate) decoded: u64,
    /// The most elements of one list, dictionary or structure.
    pub(crate) elements: usize,
    /// The most levels of lists, dictionaries and structures, the message
    /// structure included.
    pub(crate) depth: usize,
}

impl Limits {
    /// Before authentication: Neo4j's defaults (`8 KiB`, 64 and 4;
    /// `BoltConnectorInternalSettings.java:144-162` @ `60ecacb`, studied
    /// only; measured on 2026.09.0).
    pub(crate) const UNAUTHENTICATED: Limits = Limits {
        message: 8 << 10,
        decoded: 1 << 20,
        elements: 64,
        depth: 4,
    };

    /// After authentication: the limits of values. [`Reader::data`] checks
    /// that a value nests at most [`limits::MAX_DEPTH`] levels. `depth`
    /// bounds the recursion through the properties of elements; it leaves
    /// room for the message, its dictionary or list, and a path at the
    /// deepest level of a value with lists as properties (7 levels).
    pub(crate) const AUTHENTICATED: Limits = Limits {
        message: limits::MAX_BYTES as usize,
        decoded: limits::MAX_BYTES,
        elements: usize::MAX,
        depth: limits::MAX_DEPTH + 16,
    };
}

/// One marker with its data; the elements of a container follow it.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Item<'a> {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Bytes(&'a [u8]),
    String(&'a str),
    /// The number of elements.
    List(usize),
    /// The number of entries.
    Map(usize),
    /// The tag and the number of fields.
    Struct(u8, usize),
    Uuid([u8; 16]),
}

/// The type and the size without the content, which may be a credential.
impl fmt::Debug for Item<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Item::Null => f.write_str("Null"),
            Item::Bool(_) => f.write_str("Bool"),
            Item::Int(_) => f.write_str("Int"),
            Item::Float(_) => f.write_str("Float"),
            Item::Bytes(b) => write!(f, "Bytes({} bytes)", b.len()),
            Item::String(s) => write!(f, "String({} bytes)", s.len()),
            Item::List(n) => write!(f, "List({n})"),
            Item::Map(n) => write!(f, "Map({n})"),
            Item::Struct(tag, n) => write!(f, "Struct({tag:#04X}, {n})"),
            Item::Uuid(_) => f.write_str("Uuid"),
        }
    }
}

/// Reads the values of one message.
pub(crate) struct Reader<'a> {
    rest: &'a [u8],
    version: Version,
    limits: Limits,
    /// Containers entered and not left.
    depth: usize,
}

/// The state without the bytes, which may be credentials.
impl fmt::Debug for Reader<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reader")
            .field("rest", &format_args!("{} bytes", self.rest.len()))
            .field("version", &self.version)
            .field("limits", &self.limits)
            .field("depth", &self.depth)
            .finish()
    }
}

impl<'a> Reader<'a> {
    /// A reader of `message`, received on a connection of `version`.
    pub(crate) fn new(message: &'a [u8], version: Version, limits: Limits) -> Reader<'a> {
        Reader {
            rest: message,
            version,
            limits,
            depth: 0,
        }
    }

    /// The negotiated version.
    pub(crate) fn version(&self) -> Version {
        self.version
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        let (head, rest) = self.rest.split_at_checked(n).ok_or(MALFORMED_END)?;
        self.rest = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], WireError> {
        let (head, rest) = self.rest.split_first_chunk().ok_or(MALFORMED_END)?;
        self.rest = rest;
        Ok(*head)
    }

    /// A size of `1 << width` bytes.
    fn size(&mut self, width: u8) -> Result<usize, WireError> {
        let n = match width {
            0 => u32::from(self.array::<1>()?[0]),
            1 => u32::from(u16::from_be_bytes(self.array()?)),
            _ => u32::from_be_bytes(self.array()?),
        };
        if n > i32::MAX.cast_unsigned() {
            return Err(WireError::Limit("a size over 2^31 - 1"));
        }
        Ok(n as usize)
    }

    /// Checks a container of `n` elements of at least `least` bytes each.
    fn container(&self, n: usize, least: usize) -> Result<usize, WireError> {
        if n > self.limits.elements {
            return Err(WireError::Limit("the elements of a value"));
        }
        if n.saturating_mul(least) > self.rest.len() {
            return Err(MALFORMED_END);
        }
        Ok(n)
    }

    /// Counts `n` bytes of decoded values, before they are allocated.
    ///
    /// # Errors
    ///
    /// [`WireError::Limit`] past [`Limits::decoded`].
    pub(crate) fn charge(&mut self, n: usize) -> Result<(), WireError> {
        self.limits.decoded = self
            .limits
            .decoded
            .checked_sub(n as u64)
            .ok_or(WireError::Limit("the decoded message"))?;
        Ok(())
    }

    /// Gives back `n` bytes that [`Reader::charge`] counted and that were
    /// freed.
    pub(crate) fn refund(&mut self, n: usize) {
        self.limits.decoded += n as u64;
    }

    /// Enters a container whose head was just read.
    ///
    /// # Errors
    ///
    /// [`WireError::Limit`] past [`Limits::depth`].
    pub(crate) fn enter(&mut self) -> Result<(), WireError> {
        if self.depth == self.limits.depth {
            return Err(WireError::Limit("the levels of a message"));
        }
        self.depth += 1;
        Ok(())
    }

    /// Leaves a container after its last element.
    pub(crate) fn leave(&mut self) {
        self.depth -= 1;
    }

    /// The next marker and its data.
    ///
    /// # Errors
    ///
    /// [`WireError::Malformed`] for bytes that are not PackStream of the
    /// version, [`WireError::Limit`] for a size over the limits.
    pub(crate) fn item(&mut self) -> Result<Item<'a>, WireError> {
        let [marker] = self.array()?;
        Ok(match marker {
            0x00..=0x7F | 0xF0..=0xFF => Item::Int(i64::from(marker.cast_signed())),
            0x80..=0x8F => self.text(usize::from(marker & 15))?,
            0x90..=0x9F => Item::List(self.container(usize::from(marker & 15), 1)?),
            0xA0..=0xAF => Item::Map(self.container(usize::from(marker & 15), 2)?),
            0xB0..=0xBF => {
                let [tag] = self.array()?;
                Item::Struct(tag, self.container(usize::from(marker & 15), 1)?)
            }
            0xC0 => Item::Null,
            0xC1 => Item::Float(f64::from_bits(u64::from_be_bytes(self.array()?))),
            0xC2 => Item::Bool(false),
            0xC3 => Item::Bool(true),
            0xC8 => Item::Int(i64::from(i8::from_be_bytes(self.array()?))),
            0xC9 => Item::Int(i64::from(i16::from_be_bytes(self.array()?))),
            0xCA => Item::Int(i64::from(i32::from_be_bytes(self.array()?))),
            0xCB => Item::Int(i64::from_be_bytes(self.array()?)),
            0xCC..=0xCE => {
                let n = self.size(marker - 0xCC)?;
                Item::Bytes(self.take(n)?)
            }
            0xD0..=0xD2 => {
                let n = self.size(marker - 0xD0)?;
                self.text(n)?
            }
            0xD4..=0xD6 => {
                let n = self.size(marker - 0xD4)?;
                Item::List(self.container(n, 1)?)
            }
            0xD8..=0xDA => {
                let n = self.size(marker - 0xD8)?;
                Item::Map(self.container(n, 2)?)
            }
            0xE0 if self.version.has_uuid() => Item::Uuid(self.array()?),
            _ => return Err(WireError::Malformed("a reserved marker")),
        })
    }

    fn text(&mut self, n: usize) -> Result<Item<'a>, WireError> {
        std::str::from_utf8(self.take(n)?)
            .map(Item::String)
            .map_err(|_| WireError::Malformed("a string that is not UTF-8"))
    }

    /// The head of the message: a structure, entered. Its tag and its
    /// number of fields.
    ///
    /// # Errors
    ///
    /// As [`Reader::item`]; [`WireError::Malformed`] for another type.
    pub(crate) fn message(&mut self) -> Result<(u8, usize), WireError> {
        let Item::Struct(tag, fields) = self.item()? else {
            return Err(WireError::Malformed("a message that is not a structure"));
        };
        self.enter()?;
        Ok((tag, fields))
    }

    /// The next value, which must be a string.
    ///
    /// # Errors
    ///
    /// As [`Reader::item`]; [`WireError::Malformed`] for another type.
    pub(crate) fn string(&mut self) -> Result<&'a str, WireError> {
        match self.item()? {
            Item::String(s) => Ok(s),
            _ => Err(WireError::Malformed("a value that must be a string")),
        }
    }

    /// The next value, which must be an integer.
    ///
    /// # Errors
    ///
    /// As [`Reader::item`]; [`WireError::Malformed`] for another type.
    pub(crate) fn int(&mut self) -> Result<i64, WireError> {
        match self.item()? {
            Item::Int(i) => Ok(i),
            _ => Err(WireError::Malformed("a value that must be an integer")),
        }
    }

    /// The next value, which must be a float.
    ///
    /// # Errors
    ///
    /// As [`Reader::item`]; [`WireError::Malformed`] for another type.
    pub(crate) fn float(&mut self) -> Result<f64, WireError> {
        match self.item()? {
            Item::Float(f) => Ok(f),
            _ => Err(WireError::Malformed("a value that must be a float")),
        }
    }

    /// Ends the message.
    ///
    /// # Errors
    ///
    /// [`WireError::Malformed`] when bytes are left.
    pub(crate) fn finish(self) -> Result<(), WireError> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(WireError::Malformed("bytes after the end of the message"))
        }
    }
}
