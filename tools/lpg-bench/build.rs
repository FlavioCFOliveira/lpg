//! Build facts of the environment fingerprint (TS-30 Benchmark framework,
//! Environment and storage; rmp #117): the compiler, the cargo profile and
//! flags, and the `lpg` commit with `-dirty`, taken when the binary is
//! built, since they describe the binary, not the machine that runs it.

use std::path::Path;
use std::process::Command;

fn output(cmd: &mut Command) -> Option<String> {
    let out = cmd.output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    // `lpg-bench compare` builds a copy of this harness against another
    // lpg tree (a worktree of a revision, or a path) and names that tree
    // here (rmp #121); otherwise lpg is the repository around the harness.
    println!("cargo:rerun-if-env-changed=LPG_BENCH_LPG_TREE");
    let repo = match std::env::var("LPG_BENCH_LPG_TREE") {
        Ok(t) if !t.is_empty() => Path::new(&t).to_path_buf(),
        _ => Path::new(&manifest).join("../.."),
    };
    for p in ["src", "Cargo.toml"] {
        println!("cargo:rerun-if-changed={}", repo.join(p).display());
    }
    // `.git` is a file in a linked worktree, where `.git/HEAD` and
    // `.git/index` do not exist and would make every build rerun this
    // script: ask git where they are.
    for p in ["HEAD", "index"] {
        let path = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--path-format=absolute", "--git-path", p])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty())
            .map_or_else(|| repo.join(".git").join(p), std::path::PathBuf::from);
        println!("cargo:rerun-if-changed={}", path.display());
    }
    println!("cargo:rerun-if-changed=src");
    // `Storage::allows_temp_locations` (rmp #251): the wrapper forwards it
    // when the lpg tree has it, so that the harness still builds against
    // an earlier revision as a compare baseline. Found in the source, as
    // autocfg probes a compiler feature by building it.
    println!("cargo::rustc-check-cfg=cfg(lpg_temp_locations)");
    if std::fs::read_to_string(repo.join("src/storage/mod.rs"))
        .is_ok_and(|s| s.contains("fn allows_temp_locations("))
    {
        println!("cargo:rustc-cfg=lpg_temp_locations");
    }
    println!("cargo:rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");

    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let rustc_v = output(Command::new(rustc).arg("-V"))
        .unwrap_or_else(|| "unavailable: `rustc -V` failed in build.rs".to_owned());
    let commit = match output(
        Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "HEAD"]),
    ) {
        Some(c) => {
            let dirty = output(Command::new("git").arg("-C").arg(&repo).args([
                "status",
                "--porcelain",
                "--untracked-files=no",
            ]))
            .is_none_or(|s| !s.is_empty());
            if dirty { format!("{c}-dirty") } else { c }
        }
        None => "unavailable: `git rev-parse HEAD` failed in build.rs".to_owned(),
    };
    // The profile directory name is the last component before `build/` of
    // OUT_DIR (`<target>/<profile>/build/<pkg>/out`); cargo exposes no
    // custom profile name to build scripts (PROFILE is `debug` or
    // `release`).
    let out_dir = std::env::var("OUT_DIR").unwrap_or_default();
    let profile_dir = Path::new(&out_dir)
        .ancestors()
        .nth(3)
        .and_then(|p| p.file_name())
        .map_or_else(
            || "unavailable".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
    let flags = std::env::var("CARGO_ENCODED_RUSTFLAGS")
        .unwrap_or_default()
        .replace('\u{1f}', " ");
    let env = |k: &str| std::env::var(k).unwrap_or_else(|_| "unavailable".to_owned());
    println!("cargo:rustc-env=LPG_BENCH_RUSTC={rustc_v}");
    println!("cargo:rustc-env=LPG_BENCH_COMMIT={commit}");
    println!("cargo:rustc-env=LPG_BENCH_PROFILE_DIR={profile_dir}");
    println!("cargo:rustc-env=LPG_BENCH_PROFILE={}", env("PROFILE"));
    println!("cargo:rustc-env=LPG_BENCH_OPT_LEVEL={}", env("OPT_LEVEL"));
    println!("cargo:rustc-env=LPG_BENCH_DEBUG={}", env("DEBUG"));
    println!("cargo:rustc-env=LPG_BENCH_RUSTFLAGS={flags}");
}
