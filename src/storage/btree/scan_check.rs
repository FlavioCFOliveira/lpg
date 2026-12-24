//! Scan checks (tests, rmp #102; TS-30 Asserting and cranky wrappers):
//! every entry a B+tree scan passes to its caller is checked against the
//! scan's documented contract, as Lucene's `AssertingLeafReader` checks
//! the order of the points it returns ("point values are out of order",
//! `index/AssertingLeafReader.java:1746-1755` @ `3d903e3`).
//!
//! - Keys strictly increase: a scan passes "every entry ... in key order"
//!   and a key "exactly once" ([`super::Store::scan_prefix`]); version
//!   entries have their own keys (TS-06 Version entries), and the snapshot
//!   scan passes at most one entry per base key (TS-06 Scans,
//!   [`super::Store::scan_range_visible`]), reported under the base key.
//! - Keys lie inside the requested bounds: they start with the prefix
//!   ([`super::Store::scan_prefix_stamped`], [`super::Store::scan_prefix_all`]),
//!   or `lo <= k` and `k < hi` ([`super::Store::scan_range_stamped`],
//!   [`super::Store::scan_range_visible`]).
//!
//! A violation panics with a message naming the scan. The last key is kept
//! in a fixed buffer, so the check allocates nothing: the heap tests that
//! count a thread's allocations see no difference.

use super::Stamps;
use super::node::MAX_KEY;

/// The longest key a scan passes: a version entry's, a base key and an
/// 8-byte suffix (TS-06 Version entries).
const LONGEST: usize = MAX_KEY + 8;

/// The bounds a scan was asked for.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Bounds<'a> {
    /// Keys starting with this prefix.
    Prefix(&'a [u8]),
    /// Keys `k` with `lo <= k` and, if given, `k < hi`.
    Range(&'a [u8], Option<&'a [u8]>),
}

impl Bounds<'_> {
    fn contains(&self, k: &[u8]) -> bool {
        match *self {
            Bounds::Prefix(p) => k.starts_with(p),
            Bounds::Range(lo, hi) => k >= lo && hi.is_none_or(|h| k < h),
        }
    }
}

/// The checks of one scan.
pub(crate) struct ScanCheck<'a> {
    scan: &'static str,
    bounds: Bounds<'a>,
    last: [u8; LONGEST],
    /// The length of the last key, `None` before the first.
    len: Option<usize>,
}

impl<'a> ScanCheck<'a> {
    /// The checks of the scan `scan` (its function name) over `bounds`.
    pub(crate) fn new(scan: &'static str, bounds: Bounds<'a>) -> ScanCheck<'a> {
        ScanCheck {
            scan,
            bounds,
            last: [0; LONGEST],
            len: None,
        }
    }

    /// Checks the next key the scan passes, unless [`suspend`]ed.
    ///
    /// # Panics
    ///
    /// If `k` is outside the bounds, not above the previous key, or longer
    /// than any tree key.
    pub(crate) fn check(&mut self, k: &[u8]) {
        if SUSPENDED.load(std::sync::atomic::Ordering::SeqCst) != 0 {
            return;
        }
        assert!(
            self.bounds.contains(k),
            "scan check: {} passed the key {k:02x?} outside its bounds {:02x?}",
            self.scan,
            self.bounds
        );
        if let Some(len) = self.len {
            let last = &self.last[..len];
            assert!(
                k > last,
                "scan check: {} passed keys out of order: {k:02x?} after {last:02x?}; keys \
                 strictly increase",
                self.scan
            );
        }
        assert!(
            k.len() <= LONGEST,
            "scan check: {} passed a key of {} bytes, longer than any tree key",
            self.scan,
            k.len()
        );
        self.last[..k.len()].copy_from_slice(k);
        self.len = Some(k.len());
    }
}

/// How many [`suspend`] guards live.
static SUSPENDED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Suspends the checks of every scan of the process until it is dropped:
/// for a test of files damaged under a valid checksum, whose scans break
/// the contract as they do in a release build (rmp #469).
pub(crate) struct Suspended(());

/// Suspends the scan checks ([`Suspended`]).
pub(crate) fn suspend() -> Suspended {
    SUSPENDED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    Suspended(())
}

impl Drop for Suspended {
    fn drop(&mut self) {
        SUSPENDED.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// `f`, the callback of the scan `scan` over `bounds`, with every key it
/// receives checked first.
pub(crate) fn checked<'a, F>(
    scan: &'static str,
    bounds: Bounds<'a>,
    mut f: F,
) -> impl FnMut(&[u8], &[u8], Stamps) -> bool + 'a
where
    F: FnMut(&[u8], &[u8], Stamps) -> bool + 'a,
{
    let mut check = ScanCheck::new(scan, bounds);
    move |k, v, st| {
        check.check(k);
        f(k, v, st)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scan double: passes `keys` to the checked callback of a scan
    /// named `scan_prefix_stamped` over `bounds`, as a scan would.
    fn double(bounds: Bounds<'_>, keys: &[&[u8]]) -> Result<usize, String> {
        let mut seen = 0;
        let mut f = checked("scan_prefix_stamped", bounds, |_, _, _| {
            seen += 1;
            true
        });
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for k in keys {
                f(k, b"", Stamps::default());
            }
        }));
        drop(f);
        r.map(|()| seen)
            .map_err(|p| crate::test_support::lifecycle::payload_text(&*p))
    }

    /// A scan double that passes keys out of order, a key twice, or a key
    /// outside its prefix or range fails with a message naming the scan;
    /// keys in order and in bounds pass.
    #[test]
    fn out_of_order_repeated_and_out_of_bounds_keys_fail_with_a_named_message() {
        let p = Bounds::Prefix(b"a");
        assert_eq!(double(p, &[b"a".as_slice(), b"a\x00", b"ab"]), Ok(3));
        let e = double(p, &[b"ab".as_slice(), b"aa"]).unwrap_err();
        assert!(
            e.contains("scan check: scan_prefix_stamped passed keys out of order"),
            "{e}"
        );
        let e = double(p, &[b"ab".as_slice(), b"ab"]).unwrap_err();
        assert!(e.contains("out of order"), "{e}");
        let e = double(p, &[b"ab".as_slice(), b"b"]).unwrap_err();
        assert!(e.contains("outside its bounds"), "{e}");
        let e = double(p, &[b"".as_slice()]).unwrap_err();
        assert!(e.contains("outside its bounds"), "{e}");
        let r = Bounds::Range(b"b", Some(b"d"));
        assert_eq!(double(r, &[b"b".as_slice(), b"c", b"cz"]), Ok(3));
        assert!(
            double(r, &[b"a".as_slice()])
                .unwrap_err()
                .contains("outside its bounds")
        );
        let e = double(r, &[b"c".as_slice(), b"d"]).unwrap_err();
        assert!(e.contains("outside its bounds"), "{e}");
        assert_eq!(
            double(Bounds::Range(b"", None), &[b"".as_slice(), b"\xff"]),
            Ok(2)
        );
        let long = vec![b'a'; LONGEST];
        assert_eq!(double(p, &[&long]), Ok(1));
    }
}
