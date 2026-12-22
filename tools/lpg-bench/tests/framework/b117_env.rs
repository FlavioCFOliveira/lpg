//! rmp #117: the environment fingerprint, each noise rule with stubbed
//! sources, and the tmpfs marking of a run.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use lpg_bench::config::Config;
use lpg_bench::env::{Environment, Host};

use crate::support::Scratch;

/// A host whose sources are given in maps; anything else is missing.
#[derive(Clone, Default)]
struct Stub {
    files: BTreeMap<String, String>,
    dirs: BTreeMap<String, Vec<String>>,
    cmds: BTreeMap<String, String>,
    cpus: Option<Vec<usize>>,
}

impl Host for Stub {
    fn read(&self, path: &str) -> Result<String, String> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| format!("read {path}: missing"))
    }
    fn list(&self, dir: &str) -> Result<Vec<String>, String> {
        self.dirs
            .get(dir)
            .cloned()
            .ok_or_else(|| format!("list {dir}: missing"))
    }
    fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
        self.cmds
            .get(program)
            .cloned()
            .ok_or_else(|| format!("run {program} {}: missing", args.join(" ")))
    }
    fn affinity(&self) -> Result<Vec<usize>, String> {
        self.cpus
            .clone()
            .ok_or_else(|| "sched_getaffinity: missing".to_owned())
    }
}

/// A quiet machine: performance governor, no boost, idle, no swap used,
/// ext4 on a device.
fn quiet() -> Stub {
    let mut s = Stub::default();
    let f = &mut s.files;
    f.insert(
        "/proc/cpuinfo".into(),
        "processor\t: 0\nmodel name\t: Test CPU\nphysical id\t: 0\ncore id\t: 0\n\n\
         processor\t: 1\nmodel name\t: Test CPU\nphysical id\t: 0\ncore id\t: 0\n\n\
         processor\t: 2\nmodel name\t: Test CPU\nphysical id\t: 0\ncore id\t: 1\n"
            .into(),
    );
    f.insert(
        "/proc/meminfo".into(),
        "MemTotal: 1000 kB\nSwapTotal: 500 kB\nSwapFree: 500 kB\n".into(),
    );
    f.insert("/proc/loadavg".into(), "0.10 0.20 0.30 1/100 42\n".into());
    f.insert("/sys/devices/system/cpu/cpufreq/boost".into(), "0\n".into());
    f.insert(
        "/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor".into(),
        "performance\n".into(),
    );
    f.insert(
        "/sys/devices/system/cpu/cpu1/cpufreq/scaling_governor".into(),
        "performance\n".into(),
    );
    f.insert(
        "/sys/devices/system/clocksource/clocksource0/current_clocksource".into(),
        "tsc\n".into(),
    );
    f.insert("/proc/sys/kernel/osrelease".into(), "7.0.0\n".into());
    f.insert("/proc/sys/kernel/version".into(), "#1 SMP\n".into());
    f.insert(
        "/sys/block/nvme0n1/device/model".into(),
        "Test SSD  \n".into(),
    );
    s.dirs.insert(
        "/sys/devices/system/cpu".into(),
        vec![
            "cpu0".into(),
            "cpu1".into(),
            "cpufreq".into(),
            "cpuidle".into(),
        ],
    );
    s.cmds.insert(
        "findmnt".into(),
        r#"{"filesystems": [{"fstype": "ext4", "source": "/dev/nvme0n1p1"}]}"#.into(),
    );
    s.cmds.insert("lsblk".into(), "nvme0n1\n".into());
    s.cpus = Some(vec![0, 1, 2]);
    s
}

fn env_of(h: &Stub) -> Environment {
    let cfg = Config::from_properties([("memory.cap".to_owned(), "64M".to_owned())]).unwrap();
    Environment::collect(h, &cfg, Some(Path::new("/w")))
}

#[test]
fn quiet_host_has_no_warning_and_every_field() {
    let e = env_of(&quiet());
    assert!(e.warnings().is_empty(), "{:?}", e.warnings());
    let f = &e.fingerprint;
    assert_eq!(f.cpu_model.as_deref(), Ok("Test CPU"));
    assert_eq!((f.cores.clone(), f.threads.clone()), (Ok(2), Ok(3)));
    assert_eq!(f.clock_source.as_deref(), Ok("tsc"));
    assert_eq!(f.kernel.as_deref(), Ok("7.0.0 #1 SMP"));
    assert_eq!(f.ram_kib, Ok(1000));
    assert_eq!(f.swap_kib, Ok((500, 500)));
    assert_eq!(f.load_avg, Ok([0.1, 0.2, 0.3]));
    assert_eq!(f.boost, Ok(false));
    assert_eq!(f.fs, Ok(("ext4".into(), "/dev/nvme0n1p1".into())));
    assert_eq!(f.device_model.as_deref(), Ok("Test SSD"));
    assert_eq!(
        f.database_options.get("memory.cap").map(String::as_str),
        Some("64M")
    );
    assert!(!e.tmpfs());
    assert!(!f.rustc.is_empty() && !f.commit.is_empty());
}

#[test]
fn each_noise_rule() {
    type Change = Box<dyn Fn(&mut Stub)>;
    let cases: Vec<(&str, Change, &str)> = vec![
        (
            "governor",
            Box::new(|s| {
                s.files.insert(
                    "/sys/devices/system/cpu/cpu1/cpufreq/scaling_governor".into(),
                    "powersave".into(),
                );
            }),
            "governor is not `performance`: performance, powersave",
        ),
        (
            "boost",
            Box::new(|s| {
                s.files
                    .insert("/sys/devices/system/cpu/cpufreq/boost".into(), "1".into());
            }),
            "CPU boost is on",
        ),
        (
            "intel no_turbo",
            Box::new(|s| {
                s.files.remove("/sys/devices/system/cpu/cpufreq/boost");
                s.files.insert(
                    "/sys/devices/system/cpu/intel_pstate/no_turbo".into(),
                    "0".into(),
                );
            }),
            "CPU boost is on",
        ),
        (
            "load",
            Box::new(|s| {
                s.files
                    .insert("/proc/loadavg".into(), "0.51 0.2 0.3 1/1 1".into());
            }),
            "load average 0.51 is above 0.5",
        ),
        (
            "swap",
            Box::new(|s| {
                s.files.insert(
                    "/proc/meminfo".into(),
                    "MemTotal: 1 kB\nSwapTotal: 500 kB\nSwapFree: 400 kB\n".into(),
                );
            }),
            "swap in use: 100 KiB",
        ),
        (
            "tmpfs",
            Box::new(|s| {
                s.cmds.insert(
                    "findmnt".into(),
                    r#"{"filesystems": [{"fstype": "tmpfs", "source": "tmpfs"}]}"#.into(),
                );
            }),
            "work directory on tmpfs",
        ),
        (
            "missing governor",
            Box::new(|s| {
                s.dirs.remove("/sys/devices/system/cpu");
            }),
            "governor not checked",
        ),
        (
            "missing boost",
            Box::new(|s| {
                s.files.remove("/sys/devices/system/cpu/cpufreq/boost");
            }),
            "boost not checked",
        ),
        (
            "missing loadavg",
            Box::new(|s| {
                s.files.remove("/proc/loadavg");
            }),
            "load average not checked",
        ),
        (
            "missing findmnt",
            Box::new(|s| {
                s.cmds.remove("findmnt");
            }),
            "work directory file system not checked",
        ),
    ];
    for (name, change, want) in cases {
        let mut h = quiet();
        change(&mut h);
        let e = env_of(&h);
        assert_eq!(e.warnings().len(), 1, "{name}: {:?}", e.warnings());
        assert!(e.warnings()[0].contains(want), "{name}: {:?}", e.warnings());
    }
    // Load exactly 0.5 is not above 0.5.
    let mut h = quiet();
    h.files
        .insert("/proc/loadavg".into(), "0.50 0 0 1/1 1".into());
    assert!(env_of(&h).warnings().is_empty());
    let mut h = quiet();
    h.cmds.insert(
        "findmnt".into(),
        r#"{"filesystems": [{"fstype": "tmpfs", "source": "tmpfs"}]}"#.into(),
    );
    let e = env_of(&h);
    assert!(e.tmpfs());
    assert_eq!(e.json()["tmpfs_not_representative"], true);
    assert!(
        e.json()["device_model"]["unavailable"]
            .as_str()
            .unwrap()
            .contains("not a block device")
    );
}

const FIELDS: [&str; 17] = [
    "cpu_model",
    "cores",
    "threads",
    "governors",
    "boost",
    "clock_source",
    "kernel",
    "ram_kib",
    "swap_kib",
    "load_avg",
    "rustc",
    "cargo_profile",
    "lpg_commit",
    "work_dir",
    "work_dir_fs",
    "device_model",
    "database_options",
];

/// A real run stores every fingerprint field in its results file; with
/// its work directory under `/tmp/lpgram` its I/O and durability columns
/// are marked "tmpfs: not representative" in every report.
#[test]
fn run_stores_fingerprint_and_marks_tmpfs() {
    let work = Scratch::ram("env-run");
    let results = Scratch::results("env-run");
    let alg = results.path().join("tiny.alg");
    std::fs::write(&alg, "log.step=0\nWait(0.01)\nRepSumByName\nRepAll\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_lpg-bench"))
        .args(["run", alg.to_str().unwrap()])
        .env("LPG_BENCH_WORK_DIR", work.path())
        .env("LPG_BENCH_RESULTS_DIR", results.path())
        .env("LPG_BENCH_SEED", "0x2a")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let seed = lpg_bench::seeds::format_seed(0x2a);
    assert!(
        stdout.contains(&format!("LPG_BENCH_SEED={seed}")),
        "{stdout}"
    );
    assert!(
        stdout.contains("NOISE: work directory on tmpfs"),
        "{stdout}"
    );
    let reports: Vec<&str> = stdout.split("------------> Report").skip(1).collect();
    assert_eq!(reports.len(), 2);
    for r in &reports {
        assert!(
            r.contains("read_bytes[B]*") && r.contains("st.syncs[#]*"),
            "{r}"
        );
        assert!(r.contains("tmpfs: not representative"), "{r}");
        assert!(!r.contains("alloc[B]*"), "CPU columns are not marked");
    }
    let path = stdout
        .lines()
        .find_map(|l| l.strip_prefix("results: "))
        .unwrap();
    let lines = lpg_bench::results::read(Path::new(path.trim())).unwrap();
    let env = &lines[0]["environment"];
    for k in FIELDS {
        assert!(env.get(k).is_some(), "missing {k} in {env}");
    }
    assert_eq!(env["work_dir_fs"]["type"], "tmpfs");
    assert_eq!(env["tmpfs_not_representative"], true);
    assert!(env["lpg_commit"].as_str().unwrap().len() >= 7);
    assert!(env["rustc"].as_str().unwrap().starts_with("rustc "));
    assert_eq!(lines[0]["seed"], seed);
    assert!(lines[0]["calibration"]["timer_pair_ns"].as_u64().unwrap() > 0);
}

/// On this host the real sources give every machine field (ext4 on a
/// device for persistent storage).
#[test]
fn real_host_fingerprint() {
    let dir = Scratch::disk("env-real");
    let cfg = Config::from_properties([]).unwrap();
    let e = Environment::collect(&lpg_bench::env::RealHost, &cfg, Some(dir.path()));
    let j = e.json();
    println!("{j:#}");
    for k in [
        "cpu_model",
        "cores",
        "threads",
        "clock_source",
        "kernel",
        "ram_kib",
        "swap_kib",
        "load_avg",
    ] {
        assert!(j[k].get("unavailable").is_none(), "{k}: {}", j[k]);
    }
    assert_eq!(j["work_dir_fs"]["type"], "ext4");
    assert!(!e.tmpfs());
    for k in ["governors", "boost", "device_model"] {
        // Present: a value, or the exact reason.
        assert!(!j[k].is_null(), "{k}");
    }
}
