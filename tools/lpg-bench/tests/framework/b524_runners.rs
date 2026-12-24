//! rmp #524: the runners of `.config/`. Two worktrees do not share a build
//! directory, an explicit one wins and the main checkout keeps its own;
//! `gates.sh` fails when a gate of `tools/lpg-bench` does; `beast.sh` builds
//! with its options. The scripts run in a small repository of their own, with
//! a `cargo` that writes down its calls and answers `metadata` truly.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::support::Scratch;

/// The repository, with a build directory configured for all its worktrees.
struct Repo {
    work: Scratch,
    path: String,
}

/// A call of `cargo`: its directory, `CARGO_TARGET_DIR` and the arguments.
struct Call {
    dir: String,
    target: String,
    args: String,
}

/// `cmd` must succeed; its output.
fn output(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{cmd:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn config() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.config")
}

impl Repo {
    fn new(name: &str) -> Repo {
        let work = Scratch::results(name);
        let main = work.path().join("main");
        for dir in [
            ".config",
            ".cargo",
            "src",
            "tools/lpg-bench/src",
            "tests/datasets",
        ] {
            std::fs::create_dir_all(main.join(dir)).unwrap();
        }
        for f in std::fs::read_dir(config()).unwrap() {
            let f = f.unwrap();
            std::fs::copy(f.path(), main.join(".config").join(f.file_name())).unwrap();
        }
        // Gates of files that this repository does not have.
        for name in ["datasets.sh", "standards.sh"] {
            executable(&main.join(".config").join(name), "#!/bin/sh\n");
        }
        let write = |file: &str, text: &str| std::fs::write(main.join(file), text).unwrap();
        let target = work.path().join("shared");
        write(
            ".cargo/config.toml",
            &format!("[build]\ntarget-dir = {target:?}\n"),
        );
        write(
            "Cargo.toml",
            "[package]\nname = \"lpg\"\nedition = \"2024\"\n",
        );
        write("src/lib.rs", "");
        write(
            "tools/lpg-bench/Cargo.toml",
            "[package]\nname = \"lpg-bench\"\nedition = \"2024\"\n[workspace]\n",
        );
        write("tools/lpg-bench/src/lib.rs", "");
        write("tools/lpg-bench/a.alg", "");
        write("tests/datasets/catalogue.json", "{\"files\": []}");
        let git = |args: &[&str]| {
            output(
                Command::new("git")
                    .args(["-c", "user.name=test", "-c", "user.email=test@invalid"])
                    .args(args)
                    .current_dir(&main),
            );
        };
        git(&["init", "-q"]);
        // As this repository: the cargo configuration is not versioned.
        git(&[
            "add",
            "--",
            ".config",
            "Cargo.toml",
            "src",
            "tools",
            "tests",
        ]);
        git(&["commit", "-q", "-m", "test"]);
        for tree in ["one", "two"] {
            let dir = format!("trees/{tree}");
            git(&["worktree", "add", "-q", "-b", tree, &dir]);
        }
        let cargo = output(Command::new("bash").args(["-c", "command -v cargo"]));
        let bin = work.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let log = work.path().join("calls");
        executable(
            &bin.join("cargo"),
            &format!(
                "#!/usr/bin/env bash\n\
                 [[ $1 == metadata ]] && exec {cargo} \"$@\"\n\
                 echo \"$PWD|${{CARGO_TARGET_DIR:-}}|$*\" >>{}\n\
                 [[ -n ${{FAIL:-}} && \"$PWD $*\" =~ $FAIL ]] && exit ${{FAIL_CODE:-1}}\n\
                 exit 0\n",
                log.display()
            ),
        );
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        Repo { work, path }
    }

    fn tree(&self, name: &str) -> PathBuf {
        let main = self.work.path().join("main");
        match name {
            "main" => main,
            name => main.join("trees").join(name),
        }
    }

    fn shared(&self) -> String {
        self.work.path().join("shared").display().to_string()
    }

    /// Runs a script of `.config` in `tree`: its exit code, its output, and
    /// its calls of cargo.
    fn run(&self, tree: &str, line: &str, env: &[(&str, &str)]) -> (i32, String, Vec<Call>) {
        let log = self.work.path().join("calls");
        let _ = std::fs::remove_file(&log);
        let mut words = line.split(' ');
        let script = format!(".config/{}", words.next().unwrap());
        let out = Command::new("bash")
            .arg(script)
            .args(words)
            .current_dir(self.tree(tree))
            .env("PATH", &self.path)
            .env("LPG_GATE_LOGS", self.work.path().join("logs"))
            // No container: a server that is already there.
            .env("LPG_ORACLE_NEO4J", "127.0.0.1:1")
            .env("LPG_BENCH_WORK_DIR", self.work.path())
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("LPG_GATE_TARGET")
            .envs(env.iter().copied())
            .output()
            .unwrap();
        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        let calls = calls
            .lines()
            .map(|l| {
                let mut parts = l.splitn(3, '|').map(str::to_owned);
                let mut next = || parts.next().unwrap();
                Call {
                    dir: next(),
                    target: next(),
                    args: next(),
                }
            })
            .collect();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        (out.status.code().unwrap(), text, calls)
    }
}

/// The runners that build, as they are called.
const RUNNERS: [&str; 7] = [
    "gates.sh",
    "beast.sh test(x) 1",
    "nightly.sh",
    "differential.sh",
    "datasets-run.sh quick",
    "bench.sh run a.alg",
    "compare3.sh build",
];

/// Every directory that `calls` build in: `--target-dir`, or
/// `CARGO_TARGET_DIR`, or `configured`.
fn directories(calls: &[Call], configured: &str) -> Vec<String> {
    calls
        .iter()
        .filter(|c| !c.args.starts_with("fmt"))
        .map(|c| {
            let mut words = c.args.split(' ');
            if words.any(|w| w == "--target-dir") {
                return words.next().unwrap().to_owned();
            }
            let set = !c.target.is_empty();
            if set {
                c.target.clone()
            } else {
                configured.to_owned()
            }
        })
        .collect()
}

#[test]
fn two_worktrees_do_not_share_a_build_directory() {
    let repo = Repo::new("b524-trees");
    let shared = repo.shared();
    let within = |dir: &str, root: &str| Path::new(dir).starts_with(root);
    for runner in RUNNERS {
        let of = |tree: &str, env: &[(&str, &str)]| {
            let calls = repo.run(tree, runner, env).2;
            assert!(!calls.is_empty(), "{runner} calls no cargo");
            directories(&calls, &shared)
        };
        for tree in ["one", "two"] {
            let own = format!("{shared}/wt-{tree}");
            for dir in of(tree, &[]) {
                assert!(within(&dir, &own), "{runner} in {tree}: {dir}");
            }
        }
        for dir in of("main", &[]) {
            assert!(within(&dir, &shared), "{runner}: {dir}");
            assert!(!dir.contains("/wt-"), "{runner}: {dir}");
        }
        // The caller's choice wins.
        for name in ["CARGO_TARGET_DIR", "LPG_GATE_TARGET"] {
            let own = repo.work.path().join("own").display().to_string();
            for dir in of("one", &[(name, &own)]) {
                assert!(within(&dir, &own), "{runner} with {name}: {dir}");
            }
        }
    }
    // `lpg-bench compare` asks the same script.
    for (tree, want) in [("one", "/wt-one"), ("two", "/wt-two"), ("main", "")] {
        let harness = repo.tree(tree).join("tools/lpg-bench");
        let mut ask = Command::new("bash");
        ask.arg(harness.join("../../.config/target-dir.sh"))
            .arg(harness.join("Cargo.toml"))
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("LPG_GATE_TARGET");
        assert_eq!(output(&mut ask), format!("{shared}{want}"));
    }
}

/// A new script that builds takes its directory from the same place.
#[test]
fn every_runner_that_builds_asks_for_the_directory() {
    let mut building = Vec::new();
    for f in std::fs::read_dir(config()).unwrap() {
        let f = f.unwrap();
        let name = f.file_name().into_string().unwrap();
        if !name.ends_with(".sh") || name == "target-dir.sh" {
            continue;
        }
        let text = std::fs::read_to_string(f.path()).unwrap();
        let builds = text.lines().filter(|l| !l.trim_start().starts_with('#'));
        let builds = builds.into_iter().any(|l| {
            ["nextest", "build", "clippy", "test", "run"]
                .iter()
                .any(|c| l.contains(&format!("cargo {c}")))
        });
        if builds {
            assert!(text.contains(".config/target-dir.sh"), "{name}");
            building.push(name);
        }
    }
    assert!(building.len() >= 8, "{building:?}");
}

#[test]
fn the_gates_hold_the_benchmark_framework() {
    let repo = Repo::new("b524-gates");
    let (code, text, calls) = repo.run("one", "gates.sh", &[]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains(" 0 failed"), "{text}");
    let bench: Vec<_> = calls
        .iter()
        .filter(|c| c.dir.ends_with("tools/lpg-bench"))
        .collect();
    assert_eq!(bench.len(), 4, "fmt, clippy, build, tests");
    // Each gate is seen to fail, and the others still run.
    for (fail, gate) in [
        ("tools/lpg-bench fmt", "bench-fmt"),
        ("tools/lpg-bench clippy", "bench-clippy"),
        ("tools/lpg-bench nextest.*--no-run", "bench-build"),
        ("tools/lpg-bench nextest.*--no-fail-fast", "bench-tests"),
        ("clippy.*--features bench,bolt", "clippy-bench"),
    ] {
        let (code, text, again) = repo.run("one", "gates.sh", &[("FAIL", fail)]);
        assert_eq!(code, 1, "{fail}: {text}");
        assert!(text.contains(&format!("FAILED: {gate} ")), "{text}");
        assert!(text.contains(" 1 failed"), "{text}");
        assert_eq!(again.len(), calls.len(), "{fail}");
    }
}

#[test]
fn the_beast_builds_what_it_is_asked_for() {
    let repo = Repo::new("b524-beast");
    let line = "beast.sh test(x) 3 --features bolt --cargo-profile release -j 1";
    let (code, text, calls) = repo.run("one", line, &[]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(calls.len(), 3);
    for c in &calls {
        let want = "nextest run -p lpg -E test(x) --features bolt --cargo-profile release -j 1";
        assert_eq!(c.args, want);
    }
    for (rc, says) in [
        ("100", "run 1 of 3 FAILED with LPG_TEST_SEED="),
        ("101", "run 1 of 3 did not run: nextest exit 101"),
    ] {
        let env = [("FAIL", "nextest"), ("FAIL_CODE", rc)];
        let (code, text, calls) = repo.run("one", line, &env);
        assert_eq!((code, calls.len()), (1, 1), "{text}");
        assert!(text.contains(says), "{text}");
    }
}
