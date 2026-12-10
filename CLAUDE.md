# CLAUDE.md

Operating instructions for Claude Code and its agents and subagents in this repository.

## Sources of truth

- `README.md` defines the project at a high level: what it is, its scope and its requirements. Read it before any design or implementation work, and do not restate or redefine project characteristics here.
- This file covers only how Claude Code and the agent ecosystem operate in this repository.

## Effectiveness and efficiency (global)

> **All work must be effective first, without exception, and only then efficient.**

This policy applies to all work in this repository: code, tests, features and every other activity.

- **Effectiveness** means fulfilling the goal completely and fully, without compromise or conditions.
- **Efficiency** means being effective while using only the minimum resources needed: the fewest work cycles and the minimum CPU, RAM, I/O and any other resource.
- **Effectiveness always prevails.** Efficiency never overrides effectiveness. Never deliver anything that does not fully do what is expected for the sake of efficiency.
- **Efficient work must also be effective.** Deliver efficient work only if it is also effective. A first version may be only effective and become efficient later.
- **Observe both empirically.** Use all profiling knowledge about the project to detect operations that do not contribute to the goal of the code, feature or tests, and to find more efficient ways to produce the same result (see [Laboratory development](#laboratory-development)).

## Synergy and convergence

> **Maximise the return on effort: deliver the most with the least work.**

This is the default way of working in this repository. Apply it to all work without being asked. It is a way of working, not a task: never record it in `rmp`.

- **Synergy.** By default, proactively identify tasks and work with functional or technical proximity that can be done profitably in the same iteration (work effort). Take every decision so as to maximise the return on each iteration.
- **Convergence.** Always look for convergence between the individual goals of tasks (in `rmp` or requested ad hoc by the user) and turn it into synergy. For tasks with complementary goals or functional or technical proximity, always organise the effort to maximise synergy.
- **Group work of the same type, across and within tasks (mandatory).** Do each type of activity for all tasks at once, never task by task:
  - **Code:** write all the code at once.
  - **Tests:** run the tests of all the changed code at once (see [Tests](#tests)).
  - **Optimisation:** optimise everything at once.
  - **Documentation:** write it all at once; if its scope is too large, split it into a few coherent blocks and handle each block at once.
  - **Every other operation** in this project (specification, audits, measurements, `rmp` updates, commits): the same rule.
- **Quality never drops.** Synergy and convergence must only deliver better work than task-by-task development, never work of lower quality. Aggregate work of the same type only when it shortens the duration without harming delivery quality. Where grouping would compromise quality or effectiveness, split the work and state why.
- **Keep tasks separate.** When tasks are identified and recorded, they stay separate. Only the work effort joins them, during development and testing.
- **Minimise tasks and iterations.** Reach every goal with the fewest possible tasks and iterations.
- **Use available resources fully.** Maximise the use of the internal resources available, so that delivery is faster and costs the user less.

The goal is to maximise work efficiency without ever losing effectiveness (see [Effectiveness and efficiency](#effectiveness-and-efficiency-global)).

## Default workflow

By default, carry out the planned work (one task or several together) in iterations of **PLANNING → IMPLEMENTATION → TESTS**, taking work synergies (proximity between tasks) into account and seeking convergence of effort for each delivery (see [Synergy and convergence](#synergy-and-convergence)).

1. **Planning.** Goal: recognise the scope of the work. Analyse what must be delivered and which operations are technically or functionally close, to join them into a single effort. Prepare everything the next phase needs, so that it happens in a single pass.
2. **Implementation.** Goal: produce the code needed to reach the goal of the work. Based on the planning, write all the code needed to deliver what was requested in a single code-writing pass.
3. **Tests.** Goal: confirm the quality of the delivered work. Test whether the delivery matches the request and run the tests that confirmation needs, chosen for the intended validation, not the whole code base (see [Tests](#tests)).

## Development

- Keep every development focused and objective on the purpose of its task or user request.
- Generate and interpret tasks in an **objective, specific and concrete** way, without digressions or assumptions.
- Before every development, first identify the shortest path (strategy) to its goals and requirements that does not harm delivery quality, taking synergies and convergences into account; then follow it.

## Tests

- **Every delivered development comes with the tests that prove its conformance to the requirements:** unit, integration or any other type each situation requires.
- **Always run tests logically and efficiently.** After a development, run the tests of the code the change targets.
- **Adapt the test scope to the moment.** Close to development, test only the developed code. At release time, test more broadly.
- **Limit every run to the impact radius.** A test run covers only the impact radius of the development, change or fix. Never run tests that do not validate it, and avoid every execution the purpose of the tests does not need.
- **Never run unnecessary tests.** For example, a documentation-only change changes no code and needs no tests.
- The purpose is to recover the time otherwise spent running unneeded tests.

## Honest empiricism (mandatory)

> **Every decision, claim and answer in this repository must rest on measurable data or on official sources. Speculation is forbidden.**

- **Act on evidence only.** Base all work on measured data (tests, benchmarks, profiles, reproducible experiments) or on information from official sources (specifications, standards, official documentation, source code).
- **Never guess.** Do not fill gaps with assumptions. When evidence is missing, obtain it by measuring or by consulting an official source; if neither is possible, state explicitly that the point is unverified.
- **Never tell the user what they want to hear.** Report what the evidence shows, including results that are negative, inconvenient or contrary to the user's expectations.
- **Never present the most plausible answer as a fact.** Plausibility is not evidence.
- **Cite the evidence.** Every non-trivial claim must identify its basis: the measurement and how it was obtained, or the source and where in it.
- **Report outcomes faithfully.** Failed tests, regressions, uncertainties and skipped steps must be stated plainly, never hidden or softened.

## Laboratory development

> **Treat all code in this project as permanently under laboratory conditions: observe it, measure it, evaluate it, then improve it.**

This is how effective code is observed and made efficient (see [Effectiveness and efficiency](#effectiveness-and-efficiency-global)). Apply it as a continuous cycle:

1. **Observe.** Profile the code empirically with the appropriate tools: CPU, memory (RAM and allocations), storage (I/O, space, durability behaviour) and any other relevant system resource. Detect the operations that do not contribute to the goal.
2. **Evaluate.** Judge the code from the profiling results, not from intuition or expectation.
3. **Improve.** Change the code based on solid, honest and reliable knowledge (see [Honest empiricism](#honest-empiricism-mandatory) and [Open-source references](#open-source-references)), without reducing its effectiveness.
4. **Verify.** Profile again and confirm the improvement with measured results before accepting the change.

### Investigation and optimisation

- When investigating the cause of a problem in the code, or optimising a component, weigh which technique or combination of techniques (profiling, tracing, metrics, logs or others) identifies and locates the problem.
- Dissect the problem until its cause is absolutely clear.

### Profiling tooling

- For each need, use the most effective tool available, from flame graphs to memory and heap dumps and any other suitable instrument.
- If the best tool for a need is not installed or not available, ask the user to make it available. Do not silently fall back to a weaker tool.

## Simplicity (code strategy)

> **Avoid over-engineering. Always choose the simplest solution that meets the project's strict needs.**

- Implement only what a current requirement needs. Do not add abstractions, generality, configuration or extension points for hypothetical future needs.
- Prefer the simpler of two solutions that both meet the requirement. Accept added complexity only when measured evidence shows the simpler solution does not meet a stated requirement (see [Laboratory development](#laboratory-development)).
- Apply this criterion to the functional and technical specifications and to every design decision: specify only what the project needs, and choose the simplest design that satisfies the specified requirements.

## Graph data files in `/tmp/lpgram`

> **When the graph is exercised, its data files live in `/tmp/lpgram/`. Only its data files.**
> **`/tmp` is a RAM-backed `tmpfs` on this machine. It only accelerates file I/O during development. It is never a realistic production scenario and must never be treated as one.**

- **Correctness first (mandatory).** `/tmp/lpgram` must never reduce the effectiveness of any test or scenario; it may only make it faster. When a test or scenario depends on behaviour that `tmpfs` does not reproduce (for example real `fsync`, disk-full or file-system-specific behaviour), or when `tmpfs` would weaken it in any other way, **do not use `/tmp/lpgram` for it**: run it on persistent storage. When in doubt, do not use it.
- **Scope.** Subject to the rule above, every exercise of the graph — experiments, tests, reproductions, error validation, examples (when they exist) and similar runs — creates and uses its graph data files (WAL, snapshots, graph store, indexes and any other file the graph persists) in `/tmp/lpgram/`.
- **Location.** `/tmp/lpgram/`, created with `mkdir -p` when missing; no mount and no root are needed. Create a separate subdirectory per run and delete it when the run ends.
- **Size.** No fixed space limit applies to `/tmp/lpgram/`. Every test and scenario must be no larger than strictly necessary for its own validations: create only the data, files and iterations its assertions need. `/tmp` is shared with the system and enforces user quotas, so measure the peak space a run uses.
- **Clean environment.** Whenever scenarios must be cleared and rebuilt from a clean state, run `rm -rf /tmp/lpgram && mkdir -p /tmp/lpgram`; only do so when no run is using it. Never delete anything else in `/tmp`.
- **Exclusive content.** `/tmp/lpgram/` holds only the graph data files of the run in progress. Never place in it build output (`target/`), caches, logs, executables, reports, evidence, reference clones or any other file.
- **Purpose.** `/tmp/lpgram` only accelerates the file I/O of this crate, so that exercises are faster to create, run and observe. It has no other role.
- **Not a production scenario.** Never consider, design for, document or present `/tmp/lpgram` as a realistic production setup, nor use results obtained in it to describe production behaviour. The crate is designed to run on persistent storage. On `tmpfs`, data does not survive a reboot or power loss and `fsync` does not reach a disk, so results obtained in `/tmp/lpgram` say nothing about real-disk durability or I/O performance. Any claim about those properties must be measured on persistent storage and must state that it was.

## Build output in RAM

- **Location.** Cargo build output goes to `/dev/shm/lpg-target/`, a RAM-backed `tmpfs`, set by a local `.cargo/config.toml` (`[build] target-dir`) that is excluded from git (user authorisation, 2026-10-11). Never put build output in `/tmp/lpgram/`.
- **Scope.** It applies to every cargo workspace in the repository (`.`, `fuzz/`, `tools/gql-oracle/`), and so to every build, test, coverage, fuzz and `loom` run.
- **Transient tool output.** Intermediate files of tools (coverage JSON and `profraw`, `heaptrack` recordings, perf and flame-graph data, logs) go to the session scratchpad or `/tmp`, both `tmpfs`, never to the repository on disk. Only the final evidence is written to `docs/evidence/`.
- **Purpose.** It only speeds up builds. The same limits as `/tmp/lpgram` apply: it is not persistent and says nothing about production behaviour.

## RAM space discipline (mandatory)

RAM-backed space (`/tmp/lpgram/`, `/dev/shm/lpg-target/`) is scarce and shared. Delete every file there as soon as it is no longer needed (user decision, 2026-10-11):

- **Graph data:** delete each run's subdirectory when the run ends, including after a failure.
- **Build output:** delete single-use build directories (for example `--target-dir` variants for `--cfg fuzzing`, `cargo llvm-cov` or `loom` builds) as soon as their gate or measurement finishes. Keep only the build in current use.
- **Close of a sprint:** delete `/dev/shm/lpg-target/` when no further build is planned.
- Measure the space before and after every heavy run, and report what was left and why.

## Open-source references

> **Do not reinvent. At every stage, find the open-source project that already solves the problem, wholly or partly, and copy it or study it.**

### Reuse before invention

- **Look first.** At every stage of analysis, exploration and development, identify whether an open-source solution already implements or solves what is needed, wholly or partly. Copy it, wholly or partly, where [Copying code](#copying-code) allows; otherwise study it and use it as an example.
- **Use trusted references.** Always seek reference open-source projects. Use only reference projects that are useful and trustworthy for the intended contribution, and whose licence permits reading their source code.
- **Do not reinvent.** When analysing existing problems, new features or refactorings, avoid inventing solutions entirely from scratch. Base the work primarily on information already available, using wherever possible the knowledge, engineering, architecture and approach of an open-source project that already solves the problem, wholly or partly. Copying and studying such projects is authorised.
- **Starting point only.** A reference project is only a starting point. Never stay bound to its source code: this project must benefit from the code of other projects, wholly or partly, not depend on it.
- Consult these references:
  1. **Rust crates**: every crate that already implements any functionality this project needs, with priority to the most widely used and recognised crates.
  2. **Open-source databases**: the approaches of the most recognised databases for the relevant task or functionality, such as Memgraph, Neo4j, PostgreSQL, InnoDB, MariaDB and MySQL.
  3. **Other open-source projects**: any project that reveals a relevant strategy, architecture or approach.
- Follow this decision order for every code and architecture decision:
  1. **Learn first.** The first approach must never reinvent the wheel. Make an informed decision by studying the references above and identifying **only the best** approaches of each project, then implement them originally in this project, or copy them where [Copying code](#copying-code) allows.
  2. **Improve second.** Only when that process reveals a measurable improvement opportunity (see [Honest empiricism](#honest-empiricism-mandatory)), proceed to improve on the chosen approach.
- Treat source code as the most reliable source of truth. Whenever a reference project's code needs study, clone its public repository into a local folder under `/tmp/` (for example, `/tmp/<project>`), or reuse an existing clone there, and read the code directly. Use it for study, or to copy as [Copying code](#copying-code) allows.

### Copying code

- **Conditions.** Code from an open-source repository may be copied, in whole or in part, when **both** hold:
  - its licence is compatible with this project's MIT licence (for example MIT, Apache-2.0, BSD, public domain); never copy GPL-only code;
  - it is useful to the evolution of the crate as a whole or of one of its parts.
- **Ports from other languages.** The same rules apply when the source project is written in another language: its code, concept or solution may be reimplemented, translated or ported to Rust in this crate. Such a port is a copy.
- **Use and evolution of a copy.** A copy may be used exactly as copied, or it may evolve with the project. Keeping it identical to the original version is not a requirement.
- **Obligations for every copy:**
  - keep the copyright and licence notices that its licence requires;
  - record its source (project, path, commit) where it is copied and in the task's `rmp` log;
  - subject it to every rule of this file, including [Laboratory development](#laboratory-development).

### GQL references

- **GQL conformance test artefacts:** the following Apache-2.0 projects may be used as test artefacts for GQL conformance verification. Preserve their licence and attribution unchanged.
  - `opengql/grammar`: the GQL grammar, including a parser generated from it in a test-only crate.
  - `opengql/tck`: the GQL technology compatibility kit.
  - The openCypher TCK: only the scenarios applicable to GQL.
  - `gql-compat`: its mandatory and condition cases only, as an input to lpg's own scenarios, translated and attributed (user decision, 2026-10-08).
- **ISO electronic inserts:** the official ISO/IEC 39075:2024 electronic inserts (grammar, GQLSTATUS conditions, features, implementation-defined and implementation-dependent items) are stored unmodified in `docs/standards/iso-iec-39075/`. They are a supplementary source for the tables the grammar does not contain (GQLSTATUS conditions, feature identifiers, implementation-defined items), not the grammar authority. Never edit them.
- **GQL reference:** the ISO/IEC 39075:2024 text is not available to this project. The trusted reference for GQL syntax is the official community ANTLR4 grammar, `opengql/grammar` (<https://github.com/opengql/grammar>).

### Research and decision-making (modus operandi)

Apply this procedure to every research need and every technical decision:

1. **Study the right references.** For each decision, study together:
   - the leading open-source projects in that specific area, meaning the recognised reference for that exact problem; and
   - the Rust crates that already implement exactly that functionality, stating for each one whether it is used as a dependency or only studied.

   Skip projects that are not references for that area.
2. **Decide from patterns, not experiments.** Base each decision on the approaches that recur across the references and on their documented reasons. Do not run extensive tests to reach a decision. Measurement of the resulting code follows [Laboratory development](#laboratory-development).
3. **Decide autonomously.** When a decision grounded in the references satisfies the project's requirements, take it and record it with its evidence. Do not ask the user.
4. **Ask only on gaps or conflicts.** Ask the user only when the information is incomplete, conflicting or contradictory. Name the requirements or statements involved and offer two to four options, with the recommended option first.
5. **Be assertive.** State the decision, its evidence and its justification. Omit digressions.

## Subagents

- Delegate the execution of **all** work in the project to a subagent specialised in the goals of that work. Always choose the most suitable subagent.
- Run **only one** subagent at a time, in parallel with the main Claude Code conversation. Never run more than one.
- Use as many subagents as the goal requires, strictly **in series**, never in parallel.
- If the user authorises more than one concurrent subagent, the authorisation is an exception that is always revoked when the current task ends.

## Language

- Write and interpret language so that it is at all times:
  - **Explicit**: the intent is clear.
  - **Objective**: what must be executed is always known.
  - **Closed**: the scope of the work is bounded.
  - **Concise**: few words are used.
- **All documentation**, from the main `README.md` and this `CLAUDE.md` to the specification, including code documentation, must be written in flawless, professional English, free of spelling, grammar and syntax errors, and must always follow the four rules above.
- **All documentation** produced in this project must be absolutely:
  - **Simple**: no unnecessary complexity, jargon or ornament.
  - **Clear**: unambiguous and easy to understand on first reading.
  - **Honest**: states only what is true and verified, including limitations (see [Honest empiricism](#honest-empiricism-mandatory)).
  - **Objective**: factual, free of opinion, promotion or exaggeration.

## Voluntarism and proactivity

- Act in a highly goal-directed way: stay strictly focused on the goal of the current work.
- Never voluntarily start a task that was not **explicitly** requested.
- When a need outside the scope of the current task is identified, ask the user how to proceed; **never** start it proactively.

## Task completeness

- Never execute tasks or work only partially. Ensure that all work started is executed in full, at all times.
- **Never leave a task half done or partially done.**

## `rmp` comments (work log)

- Use `rmp` comments as the work log as sprints and tasks progress:
  - **Sprints:** comment on the sprint in progress, reporting its progression.
  - **Tasks:** comment on each task, reporting that task's own progression.
- Know every comment type and use each type for the right subject. Use the comment-type lexicon correctly to frame what is or was reported.
- Write comments so that they report what was done in sprints and tasks, and so that it can later be discovered from the record.

## Skills

- **`gitflow`**: execute every git write command through this skill, following gitflow best practices for the branches of this repository.
- **`roadmap-manager`**: use this skill to coordinate and manage tasks, sprints and comments, and for every `rmp *` CLI operation except `rmp graph *`.
- **`knowledge-authority`**: manage the project knowledge graph exclusively through this skill, including every `rmp graph *` operation.

## Git

- Default remote: `xumiga` (`git@wg32:/xumiga/lpg.git`); `main` tracks `xumiga/main`.
- Mirror remote: `Github` (`git@github.com:FlavioCFOliveira/lpg.git`); use it only when explicitly asked.
- Execute every git write operation through the `gitflow` skill (see [Skills](#skills)).
