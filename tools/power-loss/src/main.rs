//! Power-loss verification of lpg (TS-30 Power loss; rmp #383). It runs as
//! root inside the virtual machine that `.config/power-loss.sh` starts,
//! never on the host.
//!
//! `guest` records every block-level write of a workload with the kernel's
//! `dm-log-writes` target, which logs a write only once a later flush has
//! completed (or at once when it bypasses the device cache, FUA), so each
//! prefix of the log that ends at a flush is what a power cut at that moment
//! must leave on the device. It then rebuilds the device flush by flush and
//! at each one mounts a snapshot of it and runs `verify` in a new process.
//! For each flush it also verifies a torn state: that prefix with a random
//! subset of the writes that were waiting for the next flush.
//!
//! The method is that of the xfstests cases built on `dm-log-writes`
//! (`generic/455`, `generic/457`, `generic/482`) and of the kernel's
//! `Documentation/admin-guide/device-mapper/log-writes.rst`. The log's
//! format is documented there; the reader below is written from it.

mod log;
mod workload;

use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use log::{Entry, Log};

/// What a step that must not fail reports.
type Res<T> = Result<T, String>;

const DATA: &str = "/dev/vda";
const LOG: &str = "/dev/vdb";
const REPLAY: &str = "/dev/vdc";
const COW: &str = "/dev/vdd";
const MOUNT: &str = "/mnt/work";
const CHECK: &str = "/mnt/check";
/// The most time one verification may take; a longer one is a hang.
const VERIFY_LIMIT: Duration = Duration::from_secs(180);
/// Failing points reported in full; the rest are only counted.
const SHOWN: usize = 5;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args[1..] {
        ["guest", fs, name, seed] => seed
            .parse()
            .map_err(|e| format!("seed: {e}"))
            .and_then(|seed| guest(fs, name, seed)),
        ["verify", name, dir, acks] => workload::verify(name, Path::new(dir), acks),
        _ => Err("usage: power-loss guest FS WORKLOAD SEED | verify WORKLOAD DIR ACKS".into()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("FAILED: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(program: &str, args: &[&str]) -> Res<()> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "{program} {}: {}: {}",
        args.join(" "),
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// Writes `text` as a mark of the write log. The kernel logs it at once,
/// after every write that a flush already completed.
pub(crate) fn mark(text: &str) -> Res<()> {
    run("dmsetup", &["message", "logged", "0", "mark", text])
}

fn sectors(device: &str) -> Res<u64> {
    let name = device.trim_start_matches("/dev/");
    std::fs::read_to_string(format!("/sys/class/block/{name}/size"))
        .map_err(|e| format!("size of {device}: {e}"))?
        .trim()
        .parse()
        .map_err(|e| format!("size of {device}: {e}"))
}

fn guest(fs: &str, name: &str, seed: u64) -> Res<()> {
    let size = sectors(DATA)?;
    let logged = "/dev/mapper/logged";
    let table = format!("0 {size} log-writes {DATA} {LOG}");
    run("dmsetup", &["create", "logged", "--table", &table])?;
    match fs {
        "ext4" => run("mkfs.ext4", &["-q", "-E", "nodiscard", logged])?,
        "xfs" => run("mkfs.xfs", &["-q", "-f", "-K", logged])?,
        other => return Err(format!("no file system {other}")),
    }
    run("mount", &["-t", fs, logged, MOUNT])?;
    let start = Instant::now();
    workload::run(name, Path::new(MOUNT), seed)?;
    let ran = start.elapsed();
    run("umount", &[MOUNT])?;
    run("dmsetup", &["remove", "logged"])?;
    replay(fs, name, seed, size, ran)
}

/// The counts of a replay.
#[derive(Default)]
struct Tally {
    flushes: usize,
    verified: usize,
    torn: usize,
    failed: usize,
}

fn replay(fs: &str, name: &str, seed: u64, size: u64, ran: Duration) -> Res<()> {
    let start = Instant::now();
    let mut log = Log::open(LOG, REPLAY)?;
    let mut rng = Rng(seed);
    let mut tally = Tally::default();
    // The acknowledgements of the last mark; none before the database's
    // creation returned, when a power cut may leave no database.
    let mut acks: Option<String> = None;
    let entries = log.entries()?;
    let total = entries.len();
    let mut at = 0;
    let mut changed = false;
    while at < total {
        // One batch: the writes up to and including the next flush point.
        let end = entries[at..]
            .iter()
            .position(Entry::is_durable_point)
            .map_or(total, |n| at + n + 1);
        let batch = &entries[at..end];
        // A power cut between the two flushes: any subset of the writes
        // that the second flush makes durable, without the write that
        // carries that flush. The acknowledgements are those before them.
        if let Some(acked) = &acks {
            let waiting: Vec<&Entry> = batch.iter().filter(|e| e.is_plain_write()).collect();
            if !waiting.is_empty() {
                let kept: Vec<&Entry> = waiting.iter().copied().filter(|_| rng.coin()).collect();
                tally.torn += 1;
                check(
                    fs, name, size, acked, &mut log, &kept, &mut tally, end, "torn",
                )?;
            }
        }
        for e in batch {
            if let Some(text) = &e.mark {
                if let Some(a) = text.strip_prefix("acks:") {
                    acks = Some(a.to_owned());
                }
            } else {
                changed |= e.sectors > 0;
                log.apply(e)?;
            }
        }
        at = end;
        if acks.is_some() && batch.last().is_some_and(Entry::is_durable_point) {
            tally.flushes += 1;
            // A flush with no write since the last one leaves the same
            // device; a newer acknowledgement still has to hold on it.
            if changed || batch.iter().any(|e| e.mark.is_some()) {
                changed = false;
                tally.verified += 1;
                let acked = acks.clone().unwrap_or_default();
                check(
                    fs,
                    name,
                    size,
                    &acked,
                    &mut log,
                    &[],
                    &mut tally,
                    end,
                    "flush",
                )?;
            }
        }
    }
    let marks = entries.iter().filter(|e| e.mark.is_some()).count();
    println!(
        "RESULT fs={fs} workload={name} seed={seed} entries={total} marks={marks} \
         flushes={} verified={} torn={} failed={} acks={} workload_s={:.1} replay_s={:.1}",
        tally.flushes,
        tally.verified,
        tally.torn,
        tally.failed,
        acks.as_deref().unwrap_or("none"),
        ran.as_secs_f64(),
        start.elapsed().as_secs_f64(),
    );
    if tally.verified == 0 {
        return Err("no point was verified".into());
    }
    if tally.failed > 0 {
        return Err(format!("{} points failed", tally.failed));
    }
    Ok(())
}

/// Mounts a snapshot of the rebuilt device, with the writes `extra` added,
/// and verifies the database on it in a new process. The snapshot takes
/// every write, so the rebuilt device stays as the log says.
#[allow(clippy::too_many_arguments)]
fn check(
    fs: &str,
    name: &str,
    size: u64,
    acks: &str,
    log: &mut Log,
    extra: &[&Entry],
    tally: &mut Tally,
    at: usize,
    kind: &str,
) -> Res<()> {
    log.settle()?;
    // `N`: the exceptions live in memory, so the device needs no header.
    let table = format!("0 {size} snapshot {REPLAY} {COW} N 8");
    run("dmsetup", &["create", "cut", "--table", &table])?;
    if !extra.is_empty() {
        log.apply_to("/dev/mapper/cut", extra)?;
    }
    let mounted = run("mount", &["-t", fs, "/dev/mapper/cut", CHECK]);
    let failure = match &mounted {
        Err(e) => Some(format!("the file system does not mount: {e}")),
        Ok(()) => verify_in_child(name, acks)?,
    };
    if mounted.is_ok() {
        run("umount", &[CHECK])?;
    }
    run("dmsetup", &["remove", "cut"])?;
    if let Some(e) = failure {
        tally.failed += 1;
        if tally.failed <= SHOWN {
            println!("POINT {kind} entry={at} acks={acks}: {e}");
        }
    }
    Ok(())
}

/// What the verification reports wrong, or `None`.
fn verify_in_child(name: &str, acks: &str) -> Res<Option<String>> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let out = std::fs::File::create("/tmp/verify.out").map_err(|e| e.to_string())?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut child = Command::new(exe)
        .args(["verify", name, CHECK, acks])
        .stdout(out)
        .stderr(err)
        .spawn()
        .map_err(|e| e.to_string())?;
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break Some(s);
        }
        if start.elapsed() > VERIFY_LIMIT {
            child.kill().map_err(|e| e.to_string())?;
            child.wait().map_err(|e| e.to_string())?;
            break None;
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    let said = || {
        let text = std::fs::read_to_string("/tmp/verify.out").unwrap_or_default();
        text.trim().chars().take(600).collect::<String>()
    };
    Ok(match status {
        Some(s) if s.success() => None,
        Some(s) => Some(format!("{s}: {}", said())),
        None => Some(format!("no end in {VERIFY_LIMIT:?}: {}", said())),
    })
}

/// `SplitMix64` (Steele, Lea and Flood, 2014; public domain): the seed
/// alone decides which waiting writes a torn state keeps.
struct Rng(u64);

impl Rng {
    fn coin(&mut self) -> bool {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) & 1 == 1
    }
}
