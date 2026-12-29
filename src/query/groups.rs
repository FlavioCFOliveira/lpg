//! The hash table of an aggregation and the sets of its `DISTINCT` functions
//! (rmp #674; [TS-20] "Aggregation").
//!
//! * **[`Keys`]**: encoded keys one after the other in chunks, and an
//!   open-addressing index of 4-byte entries: the place of a key and a few bits
//!   of its hash. A key has no allocation, no length word and no hash of its
//!   own beside it.
//! * **[`Groups`]**: the keys of the groups, their accumulators and, unless
//!   the key itself gives them back, their key values.
//!
//! Nothing that has grown to a chunk is ever moved, so a table needs its size
//! and not up to three times it while it grows. Only the index moves, and its
//! old and its new allocation are both asked for.
//!
//! **Charges.** Each part says what its next growth allocates
//! ([`Growth`]), rounded as glibc rounds it ([`allocated`]), and then allocates
//! exactly that.
//!
//! The layout, tuples in blocks and a table of pointers with bits of the hash,
//! is that of DuckDB's aggregate hash table (@ `767d6279`
//! `src/include/duckdb/execution/ht_entry.hpp`, MIT) and of the hash tables of
//! PostgreSQL's hash aggregation (R-PG @ `9d8a5ab`
//! `src/include/lib/simplehash.h`, tuples in a memory context): studied,
//! nothing copied.
//!
//! [TS-20]: ../../../docs/technical-spec/query-engine.md

use std::hash::{BuildHasher, RandomState};
use std::ops::Range;

use super::aggregate::{Accumulator, AggKind};
use super::exec::value_bytes;
use crate::types::{Value, key};

/// The bytes that glibc's `malloc` takes for a request of `bytes`: a word
/// before them, in steps of 16, at least 32; whole pages from 128 KiB on.
pub(crate) fn allocated(bytes: usize) -> u64 {
    let n = match bytes {
        0 => 0,
        1..=0x1_FFFF => (bytes + 8).next_multiple_of(16).max(32),
        _ => bytes.saturating_add(16 + 4095) & !4095,
    };
    n as u64
}

/// The bytes that `v` holds beyond its own 24.
pub(crate) fn heap_bytes(v: &Value) -> u64 {
    allocated(value_bytes(v) - size_of::<Value>())
}

/// What the next change of a structure allocates, and what it frees once it is
/// made: the memory of both is held meanwhile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Growth {
    pub(crate) ask: u64,
    pub(crate) back: u64,
}

impl Growth {
    /// An allocation of `new` bytes in place of one of `old`.
    pub(crate) fn of(new: usize, old: usize) -> Growth {
        Growth {
            ask: allocated(new),
            back: allocated(old),
        }
    }

    /// `bytes` more, which stay.
    pub(crate) fn kept(bytes: u64) -> Growth {
        Growth {
            ask: bytes,
            back: 0,
        }
    }

    pub(crate) fn and(self, o: Growth) -> Growth {
        Growth {
            ask: self.ask.saturating_add(o.ask),
            back: self.back + o.back,
        }
    }
}

/// The bytes of a chunk of keys.
const KEY_CHUNK: usize = 1 << 16;
/// The keys that are looked for one by one, without an index.
const FEW: usize = 8;
/// The bits of the place of a key, plus one, in an index entry; the others are
/// bits of its hash. A table with more chunks gives all of them to the place.
const PLACE_BITS: u32 = 26;

/// A set of encoded keys ([`key::encode`]), each with `N` bytes beside it.
#[derive(Debug, Clone)]
pub(crate) struct Keys<const N: usize> {
    /// The first chunk, which grows to its size; then the others.
    first: Vec<u8>,
    rest: Vec<Vec<u8>>,
    /// 0 for a free entry; empty up to [`FEW`] keys.
    index: Vec<u32>,
    len: usize,
    hasher: RandomState,
}

/// Where a key begins: its chunk and its byte there.
type Place = (usize, usize);

/// The bytes of the length `n` of a key.
fn length_bytes(n: usize) -> usize {
    (usize::BITS - (n | 1).leading_zeros()).div_ceil(7) as usize
}

impl<const N: usize> Keys<N> {
    pub(crate) fn new() -> Keys<N> {
        Keys {
            first: Vec::new(),
            rest: Vec::new(),
            index: Vec::new(),
            len: 0,
            hasher: RandomState::new(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    fn chunk(&self, i: usize) -> &[u8] {
        match i.checked_sub(1) {
            None => &self.first,
            Some(i) => self.rest.get(i).map_or(&[], Vec::as_slice),
        }
    }

    /// The bytes beside the key at `at`, the key, and the place after it;
    /// `None` at the end.
    pub(crate) fn read(&self, at: Place) -> Option<([u8; N], &[u8], Place)> {
        let (mut c, mut i) = at;
        if i == self.chunk(c).len() {
            (c, i) = (c + 1, 0);
        }
        let b = self.chunk(c).get(i..)?;
        let (beside, mut b) = b.split_first_chunk::<N>()?;
        let mut n = 0usize;
        for shift in (0..).step_by(7) {
            let (&x, rest) = b.split_first()?;
            b = rest;
            n |= usize::from(x & 0x7F) << shift;
            if x < 0x80 {
                break;
            }
        }
        let end = i + N + length_bytes(n) + n;
        Some((*beside, b.get(..n)?, (c, end)))
    }

    /// Every key with the bytes beside it, in the order they were added.
    pub(crate) fn iter(&self) -> impl Iterator<Item = ([u8; N], &[u8])> {
        let mut at = (0, 0);
        std::iter::from_fn(move || {
            let (beside, k, next) = self.read(at)?;
            at = next;
            Some((beside, k))
        })
    }

    fn hash(&self, k: &[u8]) -> u64 {
        self.hasher.hash_one(k)
    }

    /// The bits of an entry that hold a place.
    fn place_bits(&self) -> u32 {
        if self.rest.len() + 1 < 1 << (PLACE_BITS - 16) {
            PLACE_BITS
        } else {
            u32::BITS
        }
    }

    /// The bits of the hash `h` in an entry whose place has `bits`.
    fn tag(h: u64, bits: u32) -> u32 {
        ((h >> 32) as u32).checked_shl(bits).unwrap_or(0)
    }

    /// The bytes beside `k`; `None` if it is not in the set.
    pub(crate) fn get(&self, k: &[u8]) -> Option<[u8; N]> {
        let is = |(beside, x, _): ([u8; N], &[u8], Place)| (x == k).then_some(beside);
        if self.index.is_empty() {
            return self
                .iter()
                .find_map(|(beside, x)| (x == k).then_some(beside));
        }
        let h = self.hash(k);
        let bits = self.place_bits();
        let tag = Self::tag(h, bits);
        let places = u32::MAX >> (u32::BITS - bits);
        let mask = self.index.len() - 1;
        let mut i = h as usize & mask;
        loop {
            let e = self.index[i];
            if e == 0 {
                return None;
            }
            if e & !places == tag {
                let at = (e & places) as usize - 1;
                if let Some(found) = self.read((at >> 16, at & 0xFFFF)).and_then(is) {
                    return Some(found);
                }
            }
            i = (i + 1) & mask;
        }
    }

    /// The new capacity of the last chunk that a record of `n` bytes makes it
    /// take, `Err` when it goes to a new chunk of that capacity; `None` when
    /// there is room.
    fn room(&self, n: usize) -> Option<Result<usize, usize>> {
        let last = self.rest.last().unwrap_or(&self.first);
        let want = last.len() + n;
        if want <= last.capacity() {
            None
        } else if last.is_empty() || want <= KEY_CHUNK {
            Some(Ok(want.max((2 * last.capacity()).clamp(16, KEY_CHUNK))))
        } else {
            Some(Err(n.max(KEY_CHUNK)))
        }
    }

    /// The entries of the index that one key more needs, when it is not those
    /// it has: a quarter of them stay free.
    fn entries(&self) -> Option<usize> {
        let n = self.len + 1;
        (n > FEW && 4 * n > 3 * self.index.len()).then(|| (2 * self.index.len()).max(4 * FEW))
    }

    /// What adding a key of `n` bytes allocates.
    pub(crate) fn growth(&self, n: usize) -> Growth {
        let chunk = match self.room(N + length_bytes(n) + n) {
            None => Growth::default(),
            Some(Ok(new)) => Growth::of(new, self.rest.last().unwrap_or(&self.first).capacity()),
            // An entry names no place past 4 GiB.
            Some(Err(_)) if self.rest.len() + 2 >= 1 << 16 => Growth::kept(u64::MAX),
            Some(Err(new)) => Growth::kept(allocated(new)).and(list_growth(&self.rest)),
        };
        match self.entries() {
            None => chunk,
            Some(new) => chunk.and(Growth::of(
                size_of::<u32>() * new,
                size_of::<u32>() * self.index.len(),
            )),
        }
    }

    /// Adds `k`, which is not in the set, with `beside`.
    pub(crate) fn add(&mut self, k: &[u8], beside: [u8; N]) {
        let bits = self.place_bits();
        let n = N + length_bytes(k.len()) + k.len();
        match self.room(n) {
            None => {}
            Some(Ok(new)) => {
                let last = self.rest.last_mut().unwrap_or(&mut self.first);
                last.reserve_exact(new - last.len());
            }
            Some(Err(new)) => {
                grow_list(&mut self.rest);
                self.rest.push(Vec::with_capacity(new));
            }
        }
        let chunk = self.rest.len();
        let last = self.rest.last_mut().unwrap_or(&mut self.first);
        let at = (chunk, last.len());
        last.extend_from_slice(&beside);
        let mut left = k.len();
        while left >= 0x80 {
            last.push(left as u8 | 0x80);
            left >>= 7;
        }
        last.push(left as u8);
        last.extend_from_slice(k);
        let entries = self.entries();
        self.len += 1;
        if let Some(new) = entries {
            self.index = vec![0; new];
        }
        if entries.is_some() || (!self.index.is_empty() && bits != self.place_bits()) {
            self.fill();
        } else if !self.index.is_empty() {
            let h = self.hash(k);
            self.enter(h, at);
        }
    }

    /// Enters every key into the index.
    fn fill(&mut self) {
        self.index.fill(0);
        let mut at = (0, 0);
        while let Some((_, k, next)) = self.read(at) {
            let h = self.hash(k);
            // `at` may be the end of the chunk before the key's.
            let n = N + length_bytes(k.len()) + k.len();
            self.enter(h, (next.0, next.1 - n));
            at = next;
        }
    }

    fn enter(&mut self, h: u64, at: Place) {
        let mask = self.index.len() - 1;
        let mut i = h as usize & mask;
        while self.index[i] != 0 {
            i = (i + 1) & mask;
        }
        let place = (at.0 << 16 | at.1) as u32 + 1;
        self.index[i] = Self::tag(h, self.place_bits()) | place;
    }
}

/// What one item more allocates in a list that [`grow_list`] grows.
pub(crate) fn list_growth<T>(list: &Vec<T>) -> Growth {
    if list.len() < list.capacity() {
        return Growth::default();
    }
    let n = list.capacity();
    Growth::of(size_of::<T>() * (2 * n).max(1), size_of::<T>() * n)
}

/// Makes room for one item more in `list`, which doubles.
pub(crate) fn grow_list<T>(list: &mut Vec<T>) {
    if list.len() == list.capacity() {
        list.reserve_exact(list.capacity().max(1));
    }
}

/// Runs of `per` items in chunks of whole runs. As [`Keys`], the first chunk
/// grows to its size and nothing else moves.
#[derive(Debug)]
struct Runs<T> {
    first: Vec<T>,
    rest: Vec<Vec<T>>,
    per: usize,
}

/// The runs of a chunk.
const RUNS: usize = 1024;

impl<T> Runs<T> {
    fn new(per: usize) -> Runs<T> {
        Runs {
            first: Vec::new(),
            rest: Vec::new(),
            per,
        }
    }

    fn at(&self, i: usize) -> (usize, Range<usize>) {
        let from = i % RUNS * self.per;
        (i / RUNS, from..from + self.per)
    }

    fn get(&self, i: usize) -> &[T] {
        let (c, r) = self.at(i);
        let chunk = c
            .checked_sub(1)
            .map_or(Some(&self.first), |c| self.rest.get(c));
        chunk.and_then(|c| c.get(r)).unwrap_or_default()
    }

    fn get_mut(&mut self, i: usize) -> &mut [T] {
        let (c, r) = self.at(i);
        let chunk = match c.checked_sub(1) {
            None => Some(&mut self.first),
            Some(c) => self.rest.get_mut(c),
        };
        chunk.and_then(|c| c.get_mut(r)).unwrap_or_default()
    }

    /// What one run more allocates.
    fn growth(&self) -> Growth {
        let last = self.rest.last().unwrap_or(&self.first);
        let full = RUNS * self.per;
        if last.len() < last.capacity() || self.per == 0 {
            Growth::default()
        } else if last.len() < full {
            let size = size_of::<T>();
            Growth::of(size * self.doubled(last.len()), size * last.capacity())
        } else {
            Growth::kept(allocated(size_of::<T>() * full)).and(list_growth(&self.rest))
        }
    }

    /// The capacity after `len` items: twice as many, in a chunk.
    fn doubled(&self, len: usize) -> usize {
        (2 * len).clamp(self.per, RUNS * self.per)
    }

    fn push(&mut self, run: impl IntoIterator<Item = T>) {
        let last = self.rest.last().unwrap_or(&self.first);
        let (len, full) = (last.len(), RUNS * self.per);
        if len == full && self.per > 0 {
            grow_list(&mut self.rest);
            self.rest.push(Vec::with_capacity(full));
        } else if len == last.capacity() {
            let new = self.doubled(len);
            let last = self.rest.last_mut().unwrap_or(&mut self.first);
            last.reserve_exact(new - len);
        }
        let last = self.rest.last_mut().unwrap_or(&mut self.first);
        last.extend(run.into_iter().take(self.per));
    }
}

/// The groups of an aggregation, in order of first appearance.
#[derive(Debug)]
pub(crate) struct Groups {
    /// Beside each key: the number of the group, and that of its values, or
    /// [`IN_KEY`].
    keys: Keys<8>,
    /// Per group, its accumulators.
    accs: Runs<Accumulator>,
    /// The key values of the groups whose key does not give them back.
    values: Runs<Value>,
    stored: usize,
    /// The bytes that the accumulators of a new group allocate.
    fresh: u64,
    /// The first byte of the encodings that hold their value: of NULL, a
    /// truth value, a node and an edge.
    tags: [u8; 4],
}

/// The number of the values of a group that its key gives back.
const IN_KEY: u32 = u32::MAX;

/// A group read from the table.
pub(crate) struct GroupAt<'a> {
    /// Its number, from 0.
    pub(crate) number: usize,
    /// The encoding of its key values.
    pub(crate) key: &'a [u8],
    /// Its key values.
    pub(crate) values: Vec<Value>,
    /// Its accumulators.
    pub(crate) accs: &'a [Accumulator],
}

impl Groups {
    /// An empty table for groups of `keys` key values and accumulators of
    /// `aggs`, each with whether it is `DISTINCT`.
    pub(crate) fn new(keys: usize, aggs: impl Iterator<Item = (AggKind, bool)>) -> Groups {
        let (mut fresh, mut n) = (0, 0);
        for (kind, distinct) in aggs {
            fresh += Accumulator::new_bytes(kind, distinct);
            n += 1;
        }
        let tag = |v| key::encode_all(&[v])[0];
        Groups {
            keys: Keys::new(),
            accs: Runs::new(n),
            values: Runs::new(keys),
            stored: 0,
            fresh,
            tags: [
                tag(Value::Null),
                tag(Value::Bool(false)),
                tag(Value::Node(0)),
                tag(Value::Edge(0)),
            ],
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.keys.len()
    }

    /// The number of the group of the key `k`.
    pub(crate) fn find(&self, k: &[u8]) -> Option<usize> {
        let [a, b, c, d, ..] = self.keys.get(k)?;
        Some(u32::from_le_bytes([a, b, c, d]) as usize)
    }

    /// The accumulators of group `i`.
    pub(crate) fn accs(&mut self, i: usize) -> &mut [Accumulator] {
        self.accs.get_mut(i)
    }

    /// Whether an encoding gives `v` back.
    fn in_key(v: &Value) -> bool {
        matches!(
            v,
            Value::Null | Value::Bool(_) | Value::Node(_) | Value::Edge(_)
        )
    }

    /// The values whose encodings are `k`, all of the kinds of
    /// [`Groups::in_key`].
    fn decode(&self, mut k: &[u8]) -> Vec<Value> {
        let [null, truth, node, edge] = self.tags;
        let mut out = Vec::with_capacity(self.values.per);
        while let Some((&tag, rest)) = k.split_first() {
            k = rest;
            if tag == null {
                out.push(Value::Null);
            } else if tag == truth {
                let (b, rest) = k.split_first().map_or((0, k), |(b, rest)| (*b, rest));
                out.push(Value::Bool(b != 0));
                k = rest;
            } else if let Some((id, rest)) = k.split_first_chunk::<8>() {
                let id = u64::from_be_bytes(*id);
                debug_assert!(tag == node || tag == edge);
                out.push(if tag == edge {
                    Value::Edge(id)
                } else {
                    Value::Node(id)
                });
                k = rest;
            }
        }
        out
    }

    /// What a new group of the key values `values`, encoded in `n` bytes,
    /// allocates.
    pub(crate) fn growth(&self, n: usize, values: &[Value]) -> Growth {
        // Numbers of 4 bytes, one of them [`IN_KEY`].
        if self.keys.len() >= IN_KEY as usize {
            return Growth::kept(u64::MAX);
        }
        let own = self.keys.growth(n).and(self.accs.growth());
        let own = own.and(Growth::kept(self.fresh));
        if values.iter().all(Groups::in_key) {
            return own;
        }
        let held = values.iter().map(heap_bytes).sum();
        own.and(self.values.growth()).and(Growth::kept(held))
    }

    /// Adds a group and returns its number.
    pub(crate) fn add(
        &mut self,
        k: &[u8],
        values: &[Value],
        accs: impl IntoIterator<Item = Accumulator>,
    ) -> usize {
        let number = self.keys.len();
        let at = if values.iter().all(Groups::in_key) {
            IN_KEY
        } else {
            self.values.push(values.iter().cloned());
            self.stored += 1;
            self.stored as u32 - 1
        };
        let mut beside = [0; 8];
        beside[..4].copy_from_slice(&(number as u32).to_le_bytes());
        beside[4..].copy_from_slice(&at.to_le_bytes());
        self.keys.add(k, beside);
        self.accs.push(accs);
        number
    }

    /// The group at `at`, and the place of the next one; the first is at
    /// `(0, 0)`.
    pub(crate) fn read(&self, at: Place) -> Option<(GroupAt<'_>, Place)> {
        let ([a, b, c, d, stored @ ..], key, next) = self.keys.read(at)?;
        let number = u32::from_le_bytes([a, b, c, d]) as usize;
        let values = match u32::from_le_bytes(stored) {
            IN_KEY => self.decode(key),
            i => self.values.get(i as usize).to_vec(),
        };
        let group = GroupAt {
            number,
            key,
            values,
            accs: self.accs.get(number),
        };
        Some((group, next))
    }
}

#[cfg(test)]
#[path = "groups_tests.rs"]
mod tests;
