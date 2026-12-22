//! Reads the log of the kernel's `dm-log-writes` target and applies its
//! writes to a device. The format, little-endian: a superblock sector
//! (magic, version, number of entries, sector size), then per entry one
//! sector (first sector, sectors, flags, length of a mark's text, the
//! text) followed by the data written
//! (`Documentation/admin-guide/device-mapper/log-writes.rst`).

use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;

use crate::Res;

const MAGIC: u64 = 0x006a_7366_7773_6872;
const FLUSH: u64 = 1;
const FUA: u64 = 1 << 1;
const DISCARD: u64 = 1 << 2;
const MARK: u64 = 1 << 3;
/// The piece in which data is copied.
const PIECE: usize = 1 << 20;

/// One entry of the log.
pub(crate) struct Entry {
    first: u64,
    pub(crate) sectors: u64,
    flags: u64,
    /// Where its data starts in the log, in bytes.
    data: u64,
    pub(crate) mark: Option<String>,
}

impl Entry {
    /// Whether a power cut right after this entry keeps everything up to
    /// it: a flush, or a write that bypassed the device cache.
    pub(crate) fn is_durable_point(&self) -> bool {
        self.flags & (FLUSH | FUA) != 0
    }

    /// Whether it is a write that still waits for a flush.
    pub(crate) fn is_plain_write(&self) -> bool {
        self.mark.is_none() && self.sectors > 0 && !self.is_durable_point()
    }
}

/// The log and the device rebuilt from it.
pub(crate) struct Log {
    log: File,
    out: File,
    entries: u64,
    sector: u64,
}

fn word(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}

impl Log {
    pub(crate) fn open(log: &str, out: &str) -> Res<Log> {
        let f = File::open(log).map_err(|e| format!("{log}: {e}"))?;
        let mut head = [0u8; 28];
        f.read_exact_at(&mut head, 0)
            .map_err(|e| format!("{log}: {e}"))?;
        if word(&head, 0) != MAGIC || word(&head, 8) != 1 {
            return Err(format!("{log} holds no write log of version 1"));
        }
        let sector = u64::from(u32::from_le_bytes(
            head[24..28].try_into().expect("4 bytes"),
        ));
        Ok(Log {
            log: f,
            out: writable(out)?,
            entries: word(&head, 16),
            sector,
        })
    }

    pub(crate) fn entries(&self) -> Res<Vec<Entry>> {
        let mut v = Vec::new();
        let mut at = self.sector;
        let mut head = vec![0u8; usize::try_from(self.sector).map_err(|e| e.to_string())?];
        for n in 0..self.entries {
            self.log
                .read_exact_at(&mut head, at)
                .map_err(|e| format!("entry {n}: {e}"))?;
            let (first, sectors, flags) = (word(&head, 0), word(&head, 8), word(&head, 16));
            let len = usize::try_from(word(&head, 24)).map_err(|e| e.to_string())?;
            let mark = (flags & MARK != 0)
                .then(|| String::from_utf8_lossy(&head[32..32 + len]).into_owned());
            at += self.sector;
            v.push(Entry {
                first,
                sectors,
                flags,
                data: at,
                mark,
            });
            if flags & DISCARD == 0 {
                at += sectors * self.sector;
            }
        }
        Ok(v)
    }

    /// Applies `e` to the rebuilt device.
    pub(crate) fn apply(&mut self, e: &Entry) -> Res<()> {
        copy(&self.log, &self.out, e, self.sector)
    }

    /// Makes what was applied visible to the devices stacked on it.
    pub(crate) fn settle(&self) -> Res<()> {
        self.out.sync_all().map_err(|e| e.to_string())
    }

    /// Applies `entries` to `device` alone.
    pub(crate) fn apply_to(&self, device: &str, entries: &[&Entry]) -> Res<()> {
        let out = writable(device)?;
        for e in entries {
            copy(&self.log, &out, e, self.sector)?;
        }
        out.sync_all().map_err(|e| e.to_string())
    }
}

fn writable(device: &str) -> Res<File> {
    OpenOptions::new()
        .write(true)
        .open(device)
        .map_err(|e| format!("{device}: {e}"))
}

fn copy(log: &File, out: &File, e: &Entry, sector: u64) -> Res<()> {
    if e.flags & DISCARD != 0 {
        // The runner's file systems are made and mounted without discard.
        return Err("unexpected discard in the write log".into());
    }
    let mut left = e.sectors * sector;
    let (mut from, mut to) = (e.data, e.first * sector);
    let mut buf = vec![0u8; PIECE.min(usize::try_from(left).unwrap_or(PIECE))];
    while left > 0 {
        let n = buf.len().min(usize::try_from(left).unwrap_or(PIECE));
        log.read_exact_at(&mut buf[..n], from)
            .and_then(|()| out.write_all_at(&buf[..n], to))
            .map_err(|e| format!("replay: {e}"))?;
        let n = n as u64;
        (left, from, to) = (left - n, from + n, to + n);
    }
    Ok(())
}
