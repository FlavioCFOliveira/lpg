//! What a server used: the counters of its cgroup (cgroup v2, kernel
//! `Documentation/admin-guide/cgroup-v2.rst`), read by the harness at both
//! ends of a phase, and those of the block device under its data
//! (`Documentation/admin-guide/iostats.rst`). A counter that the kernel does
//! not give is reported with its reason, never as 0.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value as J, json};

/// A counter, or why there is none.
type Counter = Result<u64, String>;

/// The counters of a server and of its device at one instant.
#[derive(Debug, Clone)]
pub struct Reading {
    counters: BTreeMap<&'static str, Counter>,
}

/// Counters that grow: a phase used the difference of its two readings.
const GROWING: [&str; 9] = [
    "cpu_user_us",
    "cpu_system_us",
    "throttled_us",
    "read_bytes",
    "write_bytes",
    "device_read_bytes",
    "device_write_bytes",
    "device_reads",
    "device_writes",
];

/// A process, its cgroup and the device of its files.
#[derive(Debug, Clone)]
pub struct Probe {
    pid: u32,
    cgroup: PathBuf,
    device: (u32, u32),
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn number(text: &str) -> Counter {
    let t = text.trim();
    t.parse().map_err(|e| format!("{t:?}: {e}"))
}

/// The value of `key` in lines of `key value` (`cpu.stat`, `memory.stat`)
/// or `key: value` (`/proc/<pid>/io`).
fn keyed(text: &Result<String, String>, key: &str) -> Counter {
    text.as_ref()
        .map_err(Clone::clone)?
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(' ')?;
            (k.trim_end_matches(':') == key).then(|| number(v))
        })
        .unwrap_or_else(|| Err(format!("no {key}")))
}

/// The sum of `key=value` over the devices of an `io.stat`.
fn io_sum(text: &str, key: &str) -> u64 {
    text.split_whitespace()
        .filter_map(|f| f.strip_prefix(key)?.strip_prefix('=')?.parse::<u64>().ok())
        .sum()
}

/// `(reads, bytes read, writes, bytes written)` of a device in
/// `/proc/diskstats`, whose sectors have 512 bytes.
fn diskstats(text: &str, (major, minor): (u32, u32)) -> Option<[u64; 4]> {
    text.lines().find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 10 || f[0].parse() != Ok(major) || f[1].parse() != Ok(minor) {
            return None;
        }
        let n = |i: usize| f[i].parse::<u64>().ok();
        Some([n(3)?, n(5)? * 512, n(7)?, n(9)? * 512])
    })
}

impl Probe {
    /// The probe of the process `pid`, whose files are under `data`.
    ///
    /// # Errors
    ///
    /// The process has ended, or the host has no unified cgroup hierarchy.
    pub fn new(pid: u32, data: &Path) -> Result<Probe, String> {
        use std::os::unix::fs::MetadataExt as _;
        let text = read(Path::new(&format!("/proc/{pid}/cgroup")))?;
        let path = text
            .lines()
            .find_map(|l| l.strip_prefix("0::"))
            .ok_or("the host has no cgroup v2")?;
        let dev = std::fs::metadata(data)
            .map_err(|e| format!("{}: {e}", data.display()))?
            .dev();
        Ok(Probe {
            pid,
            cgroup: Path::new("/sys/fs/cgroup").join(path.trim_start_matches('/')),
            device: (rustix::fs::major(dev), rustix::fs::minor(dev)),
        })
    }

    /// Reads every counter.
    #[must_use]
    pub fn read(&self) -> Reading {
        let file = |name: &str| read(&self.cgroup.join(name));
        let cpu = file("cpu.stat");
        let memory = file("memory.stat");
        let mut c: BTreeMap<&'static str, Counter> = BTreeMap::from([
            ("cpu_user_us", keyed(&cpu, "user_usec")),
            ("cpu_system_us", keyed(&cpu, "system_usec")),
            // Without a CPU quota the kernel gives no such line.
            (
                "throttled_us",
                Ok(keyed(&cpu, "throttled_usec").unwrap_or(0)),
            ),
            (
                "memory_bytes",
                file("memory.current").and_then(|t| number(&t)),
            ),
            (
                "memory_peak_bytes",
                file("memory.peak").and_then(|t| number(&t)),
            ),
            ("memory_anon_bytes", keyed(&memory, "anon")),
            ("memory_file_bytes", keyed(&memory, "file")),
        ]);
        // A user's systemd delegates no io controller by default; the
        // process's own counters are the same reads and writes of the block
        // layer (`Documentation/filesystems/proc.rst`, `/proc/<pid>/io`).
        let (r, w) = match file("io.stat") {
            Ok(t) => (Ok(io_sum(&t, "rbytes")), Ok(io_sum(&t, "wbytes"))),
            Err(_) => {
                let io = read(Path::new(&format!("/proc/{}/io", self.pid)));
                (keyed(&io, "read_bytes"), keyed(&io, "write_bytes"))
            }
        };
        c.insert("read_bytes", r);
        c.insert("write_bytes", w);
        let disk = read(Path::new("/proc/diskstats")).and_then(|t| {
            diskstats(&t, self.device).ok_or_else(|| {
                format!(
                    "no device {}:{} in /proc/diskstats",
                    self.device.0, self.device.1
                )
            })
        });
        for (i, key) in [
            "device_reads",
            "device_read_bytes",
            "device_writes",
            "device_write_bytes",
        ]
        .into_iter()
        .enumerate()
        {
            c.insert(key, disk.clone().map(|d| d[i]));
        }
        Reading { counters: c }
    }

    /// Where the counters come from, for the results file.
    #[must_use]
    pub fn sources(&self) -> J {
        json!({
            "cgroup": self.cgroup,
            "io": if self.cgroup.join("io.stat").is_file() {
                "io.stat of the cgroup".to_owned()
            } else {
                format!("/proc/{}/io: the cgroup has no io controller", self.pid)
            },
            "device": format!("{}:{} in /proc/diskstats: every process", self.device.0, self.device.1),
        })
    }
}

/// What was used from `before` to `after`: the difference of the counters
/// that grow, the later value of the others.
#[must_use]
pub fn used(before: &Reading, after: &Reading) -> J {
    let mut out = Map::new();
    for (key, end) in &after.counters {
        let v = if GROWING.contains(key) {
            match (before.counters.get(key), end) {
                (Some(Ok(a)), Ok(b)) => b
                    .checked_sub(*a)
                    .ok_or_else(|| format!("the counter fell from {a} to {b}")),
                (_, Err(e)) | (Some(Err(e)), _) => Err(e.clone()),
                (None, _) => Err("not read before".to_owned()),
            }
        } else {
            end.clone()
        };
        out.insert(
            (*key).to_owned(),
            v.map_or_else(|e| json!({ "unavailable": e }), J::from),
        );
    }
    J::Object(out)
}

/// The space that the files under `dir` take on the device: the allocated
/// blocks, in all and by first-level entry.
///
/// # Errors
///
/// A directory cannot be read.
pub fn stored(dir: &Path) -> Result<(u64, BTreeMap<String, u64>), String> {
    use std::os::unix::fs::MetadataExt as _;
    fn size(path: &Path) -> Result<u64, String> {
        let at = |e: std::io::Error| format!("{}: {e}", path.display());
        let m = std::fs::symlink_metadata(path).map_err(at)?;
        let mut sum = m.blocks() * 512;
        if m.is_dir() {
            for e in std::fs::read_dir(path).map_err(at)? {
                sum += size(&e.map_err(at)?.path())?;
            }
        }
        Ok(sum)
    }
    let mut parts = BTreeMap::new();
    for e in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let e = e.map_err(|e| format!("{}: {e}", dir.display()))?;
        parts.insert(
            e.file_name().to_string_lossy().into_owned(),
            size(&e.path())?,
        );
    }
    Ok((parts.values().sum(), parts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_texts() {
        let cpu = Ok("usage_usec 9\nuser_usec 5\nsystem_usec 4\n".to_owned());
        assert_eq!(keyed(&cpu, "user_usec"), Ok(5));
        assert!(keyed(&cpu, "user").is_err());
        let io = Ok("rchar: 7\nread_bytes: 4096\n".to_owned());
        assert_eq!(keyed(&io, "read_bytes"), Ok(4096));
        let stat = "259:0 rbytes=1 wbytes=20 rios=3\n259:1 rbytes=2 wbytes=5 rios=1\n";
        assert_eq!((io_sum(stat, "rbytes"), io_sum(stat, "wbytes")), (3, 25));
        let disks = " 259 0 nvme0n1 1 2 3 4 5 6 7 8 9 10 11\n \
                     259 1 nvme0n1p1 10 0 20 0 30 0 40 0 0 0 0\n";
        assert_eq!(
            diskstats(disks, (259, 1)),
            Some([10, 20 * 512, 30, 40 * 512])
        );
        assert_eq!(diskstats(disks, (8, 0)), None);
    }

    #[test]
    fn a_missing_counter_keeps_its_reason() {
        let at = |cpu: Counter, memory: u64| Reading {
            counters: BTreeMap::from([("cpu_user_us", cpu), ("memory_bytes", Ok(memory))]),
        };
        let u = used(&at(Ok(5), 10), &at(Ok(9), 8));
        assert_eq!(u, json!({"cpu_user_us": 4, "memory_bytes": 8}));
        let u = used(&at(Ok(5), 1), &at(Err("gone".into()), 1));
        assert_eq!(u["cpu_user_us"], json!({"unavailable": "gone"}));
        assert!(used(&at(Ok(5), 1), &at(Ok(4), 1))["cpu_user_us"].is_object());
    }

    #[test]
    fn this_process_can_be_probed() {
        let p = Probe::new(std::process::id(), Path::new("/")).unwrap();
        assert!(p.read().counters["cpu_user_us"].is_ok());
    }
}
