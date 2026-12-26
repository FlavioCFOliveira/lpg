# Cost of the new GQL features

**Status: skeleton. Nothing is measured yet.** The full run waits for the final code of sprint 14 (rmp #601). A cell marked "—" has no figure yet.

This report answers two questions:

1. What does each new GQL feature cost?
2. Did the sprint make the existing workloads slower?

No figure is a pass or fail gate (NFR-PERF-001).

## Summary

To be written from the results. Regressions stand here as prominently as gains.

## Setup

* **Hardware:** two machines, `wg80` and `wg1`. Both sides of a comparison ran on the same machine, alone on it. Each table names the machine; figures of different machines are not compared. wg80: —. wg1: —.
* **Noise:** — (for each machine: governor, boost, load before each run, swap, and one file compared with itself)
* **Code:** baseline `8037bce`, candidate —
* **Tools:** rustc —, perf —, kernel —
* **Data:** LDBC SNB Interactive SF0.1, Portal BASE `dev`, and the framework's synthetic graphs. Databases on ext4.
* **Seeds:** —

## Method

* **New features:** `.config/bench.sh run` on the final tree. The statements have no counterpart at `8037bce`, so they have no baseline there.
* **Existing workloads:** `.config/bench.sh compare`, `8037bce` against the final commit, with the harness of `8037bce` on both sides.
  * The harness of the final tree does not compile against `8037bce`: it uses types that the sprint added.
  * The harness of `8037bce` needs [harness-8037bce.patch](harness-8037bce.patch). It adds one arm to one `match`, without which it does not compile against the final tree (no statement of these suites reaches it), and the rule for reads beside several writers below.
  * Both sides therefore run the same categories and the same query texts. The LDBC texts are those of `8037bce`; the texts that rmp #600 changed are measured on the final tree only.
* **Statistics:** each mean with its standard deviation, *n* and coefficient of variation; each comparison with its *p*-value. "No significant difference" when *p* > 0.05.
* **"No significant difference" does not mean "equal".** Each comparison states the smallest difference that it could detect: the one that a two-sided test at 0.05 finds in 80 % of the runs. With *n* processes a side and the pooled cv it is 1.33 × cv for *n* = 10 and 2.38 × cv for *n* = 4 (`micro/btree`). A smaller difference can exist and not show.
* **Results:** a checksum that differs between the sides voids the run and is a defect.
  * **Exception, `engine/mixed`:** several threads write at once there, in an order that differs from process to process, so two processes hold different data at the same data version. The reads of that data are checked within each process and are not compared between processes; the comparison states their number. The proof of equal results is `engine/mixed-serial`, the same tasks in one order, all of whose reads are compared.
* **Ratio of a new feature:** the suite checks a statement against another one of the same meaning (`# same as:`) but does not time that one. [pairs.py](pairs.py) writes task files that time both in one run: `python3 docs/evidence/gql-features/pairs.py tools/lpg-bench/algs/gql <output directory>`. A category whose expected result is computed in Rust, and every category of `catalog.alg`, has no such statement and so no ratio.

## New features

One line for each of the categories of `algs/gql/`, and for each benchmark of `algs/micro/numeric.alg` and `path.alg` and each category that the sprint added to `codec.alg`, `gql.alg` and `btree.alg`.

| Category | Machine | Median | sd | *n* | cv | Same result written another way | Ratio |
|---|---|---|---|---|---|---|---|
| — | — | — | — | — | — | — | — |

### Profiles of the ten slowest

By the ratio to the statement of the same meaning (`# same as:` in the task file).

## Existing workloads

One table for each file: `engine/mixed`, `micro/codec`, `micro/gql`, `micro/btree`, `micro/queries`, `portal-base/queries`, `ldbc-snb/short`, `ldbc-snb/complex`, `bolt/reads` (state the transport). `engine/mixed-serial` has no figure: it proves equal results.

| Task | Machine | Baseline | Candidate | Difference | *p* | *n* | cv, both sides | Smallest detectable difference |
|---|---|---|---|---|---|---|---|---|
| — | — | — | — | — | — | — | — | — |

### Changed LDBC texts

Final tree only, against the old texts on the same tree. The queries are compared by meaning, not by text.

## Regressions and opportunities

Each regression with *p* ≤ 0.05, and each opportunity that a profile shows, with its backlog task; or the statement that there is none.

## Unavailable figures and dropped runs

Each with its reason.

## Reproduce

The commands, the order and the expected duration are in the comments of rmp #601 until the run is made. The commands that were run replace this line.
