//! rmp #119: the database, ingestion and maintenance tasks on a synthetic
//! graph of 10^5 nodes; the cold/warm I/O criterion on persistent
//! storage; `Recover`.

use crate::support::{self, Scratch, bin};

const DIGEST: &str = "graph digest after loading ";

fn digests(r: &support::BinRun) -> Vec<String> {
    r.log_lines(DIGEST)
        .into_iter()
        .map(|l| {
            l.split_once("unmeasured): ")
                .map(|x| x.1.to_owned())
                .unwrap_or(l)
        })
        .collect()
}

fn ok_runs(r: &support::BinRun, name: &str) -> Vec<serde_json::Value> {
    let s = r.stats(name);
    for x in &s {
        assert_eq!(x["outcome"], "ok", "{name}: {x}\n{}", r.all());
    }
    s
}

/// One `.alg` creates, bulk-loads, closes, evicts, reopens, warms,
/// checkpoints, backs up, restores and checks integrity; the digests
/// after `BulkImport` and after `TxImport(K)` for K = 1, 2, 4, 8 are
/// equal (and a digest taken after the restore equals them).
#[test]
fn lifecycle_and_load_digests_on_1e5_nodes() {
    let work = Scratch::ram("b119-life");
    let mut text = support::synthetic(100_000, 100_000) + "tx.size=1000\n";
    text.push_str(
        "ResetSystemErase\nCreateDatabase\nBulkImport\nCloseDatabase\nEvictOsCache\nOpenDatabase\n\
         Warm\nCheckpoint\nBackup\nRestore\nCheckIntegrity\nGraphDigest\n",
    );
    // TxImport creates no key index (load and index are separate tasks,
    // DECISION 1608); its edge batches match endpoints by `id`, so the
    // index is built first, on the empty graph. Node parts of 5 000 rows
    // keep 8 concurrent transactional imports under the 64 MiB cap.
    for k in [1, 2, 4, 8] {
        text.push_str(&format!(
            "ResetSystemErase\nCreateDatabase\nCreateIndex(range, node, N, id)\n{{ \"Tx{k}\" TxImport({k}, node_batch=5000) }}\nCheckIntegrity\nCloseDatabase\n"
        ));
    }
    text.push_str("RepSumByName\n");
    let r = bin("life", &text, work.path(), &[], &[]);
    assert!(r.ok, "{}", r.all());
    let d = digests(&r);
    assert_eq!(d.len(), 5, "one BulkImport and four TxImport loads: {d:?}");
    assert!(d.iter().all(|x| x == &d[0]), "{d:#?}");
    assert!(d[0].contains("nodes=100000 edges=100000"), "{}", d[0]);
    for name in [
        "ResetSystemErase",
        "CreateDatabase",
        "BulkImport",
        "CloseDatabase",
        "EvictOsCache",
        "OpenDatabase",
        "Warm",
        "Checkpoint",
        "Backup",
        "Restore",
        "CheckIntegrity",
        "GraphDigest",
    ] {
        assert!(!ok_runs(&r, name).is_empty(), "{name} did not run");
    }
    assert_eq!(ok_runs(&r, "BulkImport")[0]["records"], 200_000);
    assert_eq!(
        ok_runs(&r, "Warm")[0]["records"],
        200_000,
        "Warm scans every node and edge"
    );
    for k in [1, 2, 4, 8] {
        assert_eq!(
            ok_runs(&r, &format!("TxImport({k}, node_batch=5000)"))[0]["records"],
            200_000,
            "K={k}"
        );
    }
    assert_eq!(ok_runs(&r, "CheckIntegrity").len(), 5);
    // The digest after the restore is the loaded graph's.
    let gd = r
        .lines
        .iter()
        .find(|l| {
            l["type"] == "check"
                && l["key"]
                    .as_str()
                    .unwrap()
                    .starts_with("graph digest at line")
        })
        .expect("GraphDigest check");
    let load = r
        .lines
        .iter()
        .find(|l| l["type"] == "check" && l["key"].as_str().unwrap().starts_with(DIGEST))
        .unwrap();
    assert_eq!(
        gd["value"], load["value"],
        "the restored graph is the loaded graph"
    );
    // Space after a task is recorded (outside the measured interval).
    let space = &ok_runs(&r, "BulkImport")[0]["resources"]["space_bytes"];
    assert!(space.as_u64().unwrap() > 0, "{space}");
}

/// On persistent storage a scan after `EvictOsCache` reads from the disk
/// (`read_bytes` > 0) and the same scan after `Warm` reads less (rmp
/// #119); the cold scan is `disk-bound`, the warm one `cached`, with the
/// rule and figures; residency is printed before and after (rmp #192).
#[test]
fn cold_scan_reads_disk_and_warm_scan_does_not() {
    let work = Scratch::disk("b119-cold");
    let mut text = support::synthetic(100_000, 100_000);
    text.push_str(
        "cache.residency=true\n\
         CreateDatabase\nBulkImport\nEvictOsCache\n{ \"ScanCold\" ScanLabel(label=N) }\n\
         Warm\n{ \"ScanWarm\" ScanLabel(label=N) }\nCloseDatabase\nRepSumByName\n",
    );
    let r = bin("cold", &text, work.path(), &[], &[]);
    assert!(r.ok, "{}", r.all());
    let rb = |name: &str| {
        let s = &ok_runs(&r, name)[0];
        s["resources"]["io"]["read_bytes"].as_u64().unwrap()
    };
    let (cold, warm) = (rb("ScanCold"), rb("ScanWarm"));
    println!("read_bytes cold {cold} warm {warm}");
    assert!(cold > 0, "cold scan read_bytes {cold}");
    assert!(warm < cold, "warm {warm} >= cold {cold}");
    assert!(
        !r.stdout.contains("tmpfs: not representative"),
        "persistent storage"
    );
    let diag = r
        .stdout
        .split("------------> Cache diagnosis")
        .nth(1)
        .expect("cache diagnosis");
    let line = |name: &str| {
        diag.lines()
            .find(|l| l.trim_start().starts_with(&format!("{name}:")))
            .unwrap_or_else(|| panic!("{name} not in {diag}"))
            .to_owned()
    };
    let c = line("ScanCold");
    let w = line("ScanWarm");
    println!("{c}\n{w}");
    assert!(c.contains("disk-bound"), "{c}");
    assert!(w.contains("cached"), "{w}");
    // Every verdict names its rule and figures.
    for l in [&c, &w] {
        assert!(l.contains("hit ratio") || l.contains("rule"), "{l}");
    }
    assert!(diag.contains("residency"), "{diag}");
}

/// `Recover(N)` measures the open after a writer with N unflushed commits
/// was killed; `CheckIntegrity` passes afterwards.
#[test]
fn recover_after_kill_then_integrity() {
    let work = Scratch::disk("b119-recover");
    let mut text = support::synthetic(2_000, 2_000);
    text.push_str(
        "tuning.checkpoint_commits=1000000\ntuning.checkpoint_interval=1h\ntuning.checkpoint_wal_bytes=4G\n\
         CreateDatabase\nBulkImport\nRecover(50)\nCheckIntegrity\nGraphDigest\nCloseDatabase\n",
    );
    let r = bin("recover", &text, work.path(), &[], &[]);
    assert!(r.ok, "{}", r.all());
    let rec = ok_runs(&r, "Recover(50)");
    assert_eq!((rec.len(), rec[0]["records"].as_u64()), (1, Some(1)));
    assert!(rec[0]["elapsed_ns"].as_u64().unwrap() > 0);
    assert_eq!(ok_runs(&r, "CheckIntegrity").len(), 1);
    // The 50 committed nodes survived the kill: the digest counts them.
    let gd = r
        .lines
        .iter()
        .find(|l| {
            l["type"] == "check"
                && l["key"]
                    .as_str()
                    .unwrap()
                    .starts_with("graph digest at line")
        })
        .unwrap_or_else(|| panic!("no GraphDigest check\n{}", r.all()));
    assert!(
        gd["value"].as_str().unwrap().contains("LpgBenchRecover:50"),
        "{gd}"
    );
}

/// Regression (rmp #119 FINDING): a load that fails (here 8 concurrent
/// transactional imports of 12 500-node parts refused at a 64 MiB cap,
/// 51N72) is recorded as failed; the digest of its partial graph is not
/// checked against the complete load, so the run continues.
#[test]
fn failed_load_is_recorded_not_checked() {
    let work = Scratch::ram("b119-failed-load");
    let text = support::synthetic(100_000, 1_000)
        + "tx.size=1000\nCreateDatabase\nBulkImport\nResetSystemErase\nCreateDatabase\n\
           CreateIndex(range, node, N, id)\nTxImport(8)\nCloseDatabase\n";
    let r = bin("failed-load", &text, work.path(), &[], &[]);
    assert!(r.ok, "{}", r.all());
    let t = &r.stats("TxImport(8)")[0];
    match t["outcome"].as_str().unwrap() {
        "refused" | "failed" => {
            assert_eq!(
                digests(&r).len(),
                1,
                "no digest of the partial load\n{}",
                r.all()
            );
        }
        "ok" => {
            let d = digests(&r);
            assert!(d.len() == 2 && d[0] == d[1], "{d:?}");
        }
        o => panic!("{o}: {t}"),
    }
}

/// `PortalBaseOracle(digest)` after a load that did not complete fails
/// instead of comparing an earlier load's digest (long-run step 3:
/// `portal-base/load-parallel.alg` round K = 8, `TxImport` refused with
/// 51N72, then the oracle passed on the partial graph with round K = 4's
/// digest). Here the second load is refused by a 2 MiB cap.
#[test]
#[ignore = "needs the prepared Portal BASE quick tier (`.config/datasets-run.sh quick`)"]
fn portal_digest_oracle_refuses_an_incomplete_load() {
    let work = crate::support::Scratch::ram("b119-oracle");
    let text = "print.props=false\nlog.step=0\ngraph.source=portal-base:quick\n\
                memory.cap=256M\nbatch.size=1000\ntx.size=128\n\
                ResetSystemErase\nCreateDatabase\nBulkImport\nPortalBaseOracle(digest)\nCloseDatabase\n\
                SetProp(memory.cap, 2M)\nResetSystemErase\nCreateDatabase\nTxImport(4)\n\
                PortalBaseOracle(digest)\nCloseDatabase\n";
    let r = crate::support::bin("oracle", text, work.path(), &[], &[]);
    let out = r.all();
    assert!(
        out.contains("51N72"),
        "the second load was not refused:\n{out}"
    );
    assert!(
        out.contains("the latest load of portal-base:quick did not complete"),
        "the oracle did not refuse the incomplete load:\n{out}"
    );
}
