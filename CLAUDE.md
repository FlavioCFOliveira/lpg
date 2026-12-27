# CLAUDE.md

How Claude Code and its subagents work in this repository. `README.md` defines the project (including where the specifications are) and is imported below. Change the project's definition there or in the specifications, never in this file. Only the user decides what this file contains: an agent never edits it on its own initiative; when a change seems pertinent, it proposes the text and waits for the user's approval. Settings that depend on one machine (RAM disks, memory caps, lab file systems) are in `CLAUDE.local.md`, which is not versioned.

@README.md

## Commands

- Format: `cargo fmt --all -- --check`.
- Lint: `cargo clippy --all-targets -- -D warnings`, and `RUSTFLAGS="--cfg fuzzing" cargo clippy --lib --target-dir <build-dir>/cfgfuzz -- -D warnings`.
- Tests: `cargo nextest run -p lpg`, restricted to the impact radius with test names or `-E` filtersets.
- Model checkers: `RUSTFLAGS="--cfg loom" cargo test -p lpg --lib --release --target-dir <build-dir>/loom loom_` and `RUSTFLAGS="--cfg shuttle" cargo test -p lpg --lib --target-dir <build-dir>/shuttle shuttle_`. Every `--cfg` build uses its own target directory, so that it does not rebuild over the main one; `<build-dir>` is the cargo target directory.
- Stress profile: `cargo nextest run -p lpg --profile stress`.
- All gates at once: `.config/gates.sh` (`docs/technical-spec/quality-and-testing.md`, "Gate runner").
- Long profiles: `.config/nightly.sh`, `.config/beast.sh`, `.config/datasets-run.sh`.
- Licences and advisories: `cargo deny check`.
- Cargo workspaces: `.`, `fuzz/`, `tools/gql-oracle/`, `tools/lpg-bench/`.
- Test variables: `LPG_TEST_SEED` reproduces a run. `LPG_LAB_EXT4` and `LPG_LAB_XFS` name directories on real ext4 and XFS file systems for the suites that need a real `fsync` (`src/suites/mod.rs`). The full list is in `docs/technical-spec/quality-and-testing.md`.
- On this machine, heavy commands run through a memory-capped wrapper: see `CLAUDE.local.md`, "Heavy runs".

## Working principles

- **Effective first, then efficient.** Deliver the whole goal. Then use the fewest work cycles and the least CPU, RAM and I/O that still deliver it. Efficiency never justifies an incomplete result.
- **Evidence.** Base every decision and claim on a measurement or an official source (specification, standard, official documentation, source code) and cite it. Say plainly when a point is unverified. Report failures, regressions and negative results as they are.
- **Simplicity.** Implement and specify only what a current requirement needs. Of two solutions that meet it, choose the simpler. Add complexity only when a measurement shows the simpler one does not meet a stated requirement.
- **Investigation.** When finding the cause of a defect, combine the techniques that locate it (tests, tracing, profiling, metrics, logs) until the cause is clear before changing code.
- **Wrong data first.** Every defect (error or bug) related to a data failure, whether in storing, updating, deleting, querying, producing, projecting or returning data, is a bug of the highest severity and priority: its rmp task has type `BUG`, priority 9 and severity 9.
- **Correctness first.** Profile or measure the product's performance only when a task's acceptance criteria or the user ask for it. Test-suite duration is not product performance (see Tests). Then follow observe, evaluate, improve, verify: profile with the most effective tool (CPU, allocations, I/O), change the code, and confirm the gain by profiling again. If that tool is not installed, ask the user for it rather than use a weaker one.
- **Defaults.** For a database default or behaviour, adopt Neo4j's (Memgraph's where Neo4j has none), cited from official documentation or source. Earlier user decisions and project rules take precedence. Ask the user only about product decisions.
- **Scope.** Finish every task started; never leave one half done. A closely related task (same code area or same sprint) may be added to the current effort when it costs little; report it. Ask the user before starting any other work. A problem found outside the current sprint's scope becomes an rmp backlog task that holds all the context its resolution needs (evidence, reproduction, code location, approach, acceptance criteria). Reach every goal with the fewest tasks and iterations.

## Workflow

- **IMPLEMENT → TEST.** Tasks arrive specified. Read the tasks and the code, write all the code of the iteration in one pass, then test it once. There is no separate analysis phase. If a task is not specified well enough to implement, raise it with the user; a subagent reports it to the coordinator instead.
- **Group work of the same type** across the tasks of an iteration: all code at once, all tests at once, all optimisation at once, all documentation, specification and audit work at once, all measurements at once, all rmp updates and commits at once. Split only when grouping would lower quality, and say why. Tasks stay separate records; only the effort is joined.
- **Commits.** Tasks closed together get one `gitflow` close-task commit with a `Refs #<id>` footer per task, unless review needs separate commits.
- **Long runs last.** Full dataset tiers, LDBC SNB SF1, and the nightly, beast and whole-suite profiles run once, after all the sprint's code is committed. While code is still changing, run only impact-radius tests.

## Tests

- Every change ships with the tests that prove it meets its requirements (unit, integration or other).
- While developing, run only the tests in the change's impact radius. Run broader suites at release time. A documentation-only change needs no tests.
- Keep tests as fast as possible without losing what they prove: measure durations with nextest and remove waste (oversized data, needless syncs, quadratic helpers). Never weaken an assertion for speed.
- Graph data of every test, experiment or reproduction goes under `src/test_support`'s `GRAPH_DIR`, one subdirectory per run, deleted when the run ends (also after a failure), and no larger than its assertions need. The next rule is the exception.
- Durability, `fsync`, disk-full and file-system behaviour, and any test that a RAM-backed file system would weaken in another way, run only on real file systems (`LPG_LAB_EXT4`, `LPG_LAB_XFS`). When in doubt, use a real file system. Results obtained on a RAM-backed file system never describe production durability or I/O performance; a claim about those must say on which persistent storage it was measured.

## Quality frameworks

Two frameworks keep `lpg` at the highest quality. Both follow the architecture, principles and strategies of Apache Lucene, adapted to `lpg`, and both use the same datasets: one proves that `lpg` works correctly, the other measures how fast it is and shows where it can improve. Their design is in `docs/technical-spec/quality-and-testing.md` (TS-30).

- **Test framework** (`src/test_support/`, `src/suites/`, the `.config/` runners; TS-30 "Test framework"). It proves, deterministically, that `lpg` and each of its components behave as specified. It follows Lucene's test framework (`LuceneTestCase` on randomizedtesting): every random choice derives from one seed, so any failure reproduces from `LPG_TEST_SEED`. Write every new test with it.
- **Benchmark framework** (`tools/lpg-bench/`; TS-30 "Benchmark framework"; reporting rules in `tools/lpg-bench/CLAUDE.md`). It is a high-precision measurement and profiling tool for the real performance (CPU, RAM, I/O and other resources) of `lpg` and of each of its components, alone and together. It follows Lucene's benchmark module and luceneutil, and reports empirical data as it is.
- **Shared datasets.** One catalogue, `tests/datasets/catalogue.json`, fetched with `.config/datasets.sh` into `LPG_DATASETS_DIR`, outside the repository. Both frameworks read the same files; no dataset content enters the repository.
- Prove correctness with the test framework and measure performance with the benchmark framework.

## Open-source references

- Before designing or implementing a component, find the open-source project or Rust crate that already solves the problem and study its source; copy it where the licence allows. Follow `.claude/open-source-references.md` for the procedure and the reference lists.
- Use only trustworthy references whose licence allows reading their source. Decide from the patterns that recur across them, then verify the result with tests, and with measurements where the acceptance criteria require them. Experiment first only when the references do not settle the question.
- Copy only MIT-compatible code (MIT, Apache-2.0, BSD, public domain). Keep its notices and record its source (project, path, commit) in the code and in the task's rmp log. A port from another language is a copy.
- GPL projects (Neo4j, MySQL, MariaDB, InnoDB) are study-only. A mechanism first seen in one of them is implemented only with a cited non-GPL origin.
- GQL syntax authority: `opengql/grammar`. Never edit `docs/standards/iso-iec-39075/`.

## Subagents

- Delegate self-contained work to the most suitable specialised subagent: implementation, audits, profiling, long investigations. Keep coordination, short reads, small fixes, rmp updates and git work in the main session.
- Rust work: `rust-elite-developer` does engineering (design, concurrency, defects whose cause is not evident, optimisation, security-sensitive code); `rust-junior-developer` (Sonnet) does routine, fully specified work (documentation, builds, test runs, formatting and lints, mechanical edits). Do not pass a `model` when launching them.
- Run one subagent at a time. Before launching one, check that no other subagent, and no background work of an earlier one (shells, monitors), is still running. Parallel subagents need the user's authorisation, which ends with the current task; parallel subagents work in separate worktrees and never discard worktree work when resuming.
- Subagents follow every rule of this file, Workflow included. A subagent receives a block of related tasks (same code area or same type of work) and does them in one effort; it never works task by task. When parallel subagents are authorised, the work is split into blocks that do not conflict (disjoint files and build directories), one block per subagent.
- A subagent receives this file but not the coordinator's memory or conversation. Its brief states the tasks, the acceptance criteria, the references to study (project and file) and every relevant user decision from the conversation.
- An implementation subagent reports, for each critical decision, the references studied, the shared pattern, the rejected options and the confirming evidence, and records them as rmp DECISION comments.
- Wait for background jobs by PID (`while kill -0 "$pid"`) or on a file the job writes, always with a `timeout`. Never wait with `until ! pgrep -f <name>`: it matches its own command line. Stop your own loops before finishing.
- Web requests use a neutral User-Agent, such as `lpg (https://github.com/FlavioCFOliveira/lpg)`, never a personal e-mail address.

## Roadmap and skills

- `roadmap-manager` skill: every `rmp` operation. The roadmap is named in the local `.rmp` file.
- Register every identified piece of work: whenever a bug, defect, failure or any other kind of task is found, record it in `rmp` by default, before work on it starts. Classify it (type, priority, severity). State exactly what must be done or corrected, and include the specific context that an agent needs to execute it (for a defect: evidence, reproduction, code location, expected result) and the acceptance criteria. This also holds for work that is corrected at once or handed to a subagent.
- Task states: DOING when work on the task starts (`--commit-open <base commit>`), TESTING once its code is complete and its impact-radius tests pass; make the `gitflow` close-task commit at that point (for tasks closed together, one commit with a `Refs #<id>` footer per task, as in Workflow). Set COMPLETED with `--commit-close <commit>` only when every acceptance test, long runs included, passed and its blockers are completed; `<commit>` is the last commit with the task's code, including any fix made after a long run failed. Keep a task whose criteria are unverified in TESTING, and say why.
- Work log: comment on the sprint about its progress and on each task about its own, using each comment type for its subject: PROGRESS, DECISION, FINDING and UPDATE on both; TEST, HYPOTHESIS and NOTE on tasks only. Record user decisions as sprint DECISION comments.
- Checkpoints: an agent that changes code posts a PROGRESS comment at the start, after each work phase and at least every 20 minutes, stating what is done (files, symbols, branch), the last command and its result, the exact next step and the open points. DECISION, TEST and FINDING comments are written when they happen. When resuming a task, read its comments first.
- `gitflow` skill: every git write operation.
- Do not use the `knowledge-authority` skill or `rmp graph` in this project.

## Git

- Default remote: `xumiga` (`git@wg32:/xumiga/lpg.git`); `main` tracks `xumiga/main`.
- Mirror remote: `Github` (`git@github.com:FlavioCFOliveira/lpg.git`).
- Keep both remotes identical: every push goes to `xumiga` and `Github` in the same step. Pushes are fast-forward only; if either remote rejects one, stop and report.

## Documentation

- All documentation (README, this file, specifications, code documentation) is in correct, professional English: explicit, objective, bounded in scope and concise; simple, clear, honest and free of promotion.

## Toolchain

- The Rust toolchain and every development, test and profiling tool are kept at their latest releases by the user. Never run `rustup update` or update tools yourself; when a tool is outdated or missing, ask the user. Record the versions used in any evidence.
- The MSRV (`rust-version` in `Cargo.toml`) changes only through the technical specification.
