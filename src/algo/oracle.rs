//! The stream-output oracle of the algorithm entries (rmp #94 acceptance:
//! every entry gives the rows the code before the disk projection gave).
//!
//! Every stream-mode run under test is reduced to a key and a digest:
//!
//! * **Key.** FNV-1a over the entry's stream name, its parameter record
//!   without `concurrency` and `readConcurrency` (every value of either
//!   must give the same rows, FR-ALG-006, FR-ALG-008), its positional arguments and the fingerprint of the
//!   projection it ran on (node identifiers, forward rows and targets,
//!   edge identifiers, property bits, orientation).
//! * **Digest.** FNV-1a over the `Debug` text of the rows, which prints
//!   every float with the shortest digits that read back to the same
//!   value, so equal digests mean bit-equal rows (NaN payloads aside), in
//!   the same order; or over the error's GQLSTATUS.
//!
//! The digests in `testdata/expected/stream_digests.txt` were recorded by
//! the code of commit `57c9f23` (the in-memory projection), with
//! `LPG_ALGO_ORACLE_RECORD=<dir>` set for the algorithm suites, one file
//! per test process, then merged ([`merge`]). A run whose key is in the
//! file must give the same digest; a run whose key is not in it is not
//! checked.

use std::collections::HashMap;
use std::io::Write;
use std::sync::LazyLock;

use crate::types::Value;

/// FNV-1a, 64 bits.
#[derive(Clone, Copy)]
pub(crate) struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    pub(crate) fn bytes(&mut self, b: &[u8]) {
        for x in b {
            self.0 ^= u64::from(*x);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }

    pub(crate) fn u64(&mut self, x: u64) {
        self.bytes(&x.to_le_bytes());
    }

    pub(crate) fn finish(self) -> u64 {
        self.0
    }
}

/// The file of recorded digests.
fn file() -> std::path::PathBuf {
    crate::test_support::algo::expected_dir().join("stream_digests.txt")
}

/// The recorded digests by key: (digest, rows).
static RECORDED: LazyLock<HashMap<u64, (u64, usize)>> = LazyLock::new(|| {
    let Ok(text) = std::fs::read_to_string(file()) else {
        return HashMap::new();
    };
    text.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let k = u64::from_str_radix(it.next()?, 16).ok()?;
            let d = u64::from_str_radix(it.next()?, 16).ok()?;
            let n = it.next()?.parse().ok()?;
            Some((k, (d, n)))
        })
        .collect()
});

/// The key of a run (module documentation).
pub(crate) fn key(stream: &str, config: &Value, args: &[Value], fingerprint: u64) -> u64 {
    let mut h = Fnv::default();
    h.bytes(stream.as_bytes());
    if let Value::Record(fields) = config {
        for (k, v) in fields.iter() {
            if &**k != "concurrency" && &**k != "readConcurrency" {
                h.bytes(format!("{k}={v:?};").as_bytes());
            }
        }
    }
    h.bytes(format!("{args:?}").as_bytes());
    h.u64(fingerprint);
    h.finish()
}

/// Records or checks the outcome of the run of key `key` (module
/// documentation): `Ok(rows)` or `Err(GQLSTATUS)`.
///
/// # Panics
///
/// When the digest differs from the recorded one.
pub(crate) fn check(stream: &str, key: u64, outcome: Result<&[Vec<Value>], &str>) {
    // A memory refusal or a stopped statement depends on the cap, the
    // transaction's limit or a timer, which the key does not hold.
    if let Err(code) = outcome
        && (code.starts_with("51N7") || code.starts_with("25N"))
    {
        return;
    }
    let mut h = Fnv::default();
    let n = match outcome {
        Ok(rows) => {
            h.bytes(format!("{rows:?}").as_bytes());
            rows.len()
        }
        Err(code) => {
            h.bytes(b"error ");
            h.bytes(code.as_bytes());
            usize::MAX
        }
    };
    let digest = h.finish();
    if let Some(dir) = std::env::var_os("LPG_ALGO_ORACLE_RECORD") {
        let path = std::path::Path::new(&dir).join(format!("{}.txt", std::process::id()));
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("the oracle record file");
        writeln!(f, "{key:016x} {digest:016x} {n} {stream}").expect("an oracle record");
        return;
    }
    if let Some((want, rows)) = RECORDED.get(&key) {
        assert!(
            *want == digest,
            "{stream}: the rows differ from the recorded rows (key {key:016x}: {n} rows, \
             recorded {rows})"
        );
    }
}

/// Merges the record files of `dir` into the digest file, sorted by key.
///
/// # Panics
///
/// When one key was recorded with two digests (a nondeterministic run).
pub(crate) fn merge(dir: &std::path::Path) {
    let mut all: std::collections::BTreeMap<u64, (u64, String)> = Default::default();
    for e in std::fs::read_dir(dir).expect("the record directory") {
        let text = std::fs::read_to_string(e.expect("an entry").path()).expect("a record file");
        for l in text.lines() {
            let mut it = l.splitn(3, ' ');
            let k = u64::from_str_radix(it.next().expect("key"), 16).expect("key");
            let d = u64::from_str_radix(it.next().expect("digest"), 16).expect("digest");
            let rest = it.next().expect("rest").to_string();
            if let Some((d0, r0)) = all.get(&k) {
                assert!(*d0 == d, "key {k:016x} recorded twice: {r0} / {rest}");
            }
            all.insert(k, (d, rest));
        }
    }
    let mut out = String::new();
    for (k, (d, rest)) in all {
        out.push_str(&format!("{k:016x} {d:016x} {rest}\n"));
    }
    std::fs::write(file(), out).expect("the digest file");
}

/// Merges `LPG_ALGO_ORACLE_MERGE=<dir>` into the digest file (run once,
/// after the recording runs).
#[test]
fn merge_recorded_digests() {
    if let Some(dir) = std::env::var_os("LPG_ALGO_ORACLE_MERGE") {
        merge(std::path::Path::new(&dir));
    }
}
