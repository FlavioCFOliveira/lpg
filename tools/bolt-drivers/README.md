# Bolt behaviour, driven by the official drivers

One list of scenarios runs on a Bolt server through the official Neo4j drivers for Python (6.4.1), Go (6.4.0), Java (6.5.0), JavaScript (6.3.2) and .NET (6.5.1), and a raw client covers what the drivers hide. The results of Neo4j are recorded in `records/`; lpg's Bolt server must give the same results, except for the differences that a requirement decides (`allowed-gql.json`). Origin: rmp #514.

## Run

    .config/bolt-drivers.sh                         # a Neo4j against its own record
    .config/bolt-drivers.sh --all-versions          # also with each Bolt version forced on the drivers
    LPG_BOLT_SERVER=127.0.0.1:7687 LPG_BOLT_NOAUTH_SERVER=127.0.0.1:7688 .config/bolt-drivers.sh
    .config/bolt-drivers.sh --drivers java,raw      # only these suites (first option)
    .config/bolt-drivers.sh record neo4j            # or memgraph: writes the record

- The suites are `python`, `go`, `java`, `javascript`, `dotnet` and `raw`; without `--drivers` all run. With `record`, the suites that are not chosen keep their record.
- Every run needs docker, curl, `jq` and Python 3 with `venv` and `pip`. The other suites need Go, Java 22 or later with the module `jdk.compiler` (the JDK compiles the suite when it starts), Node.js 18 or later with npm, and the .NET SDK 8.
- The run downloads the drivers to its temporary directory, where the caches of pip, npm, NuGet and Go are too, at the versions and hashes in `python/requirements.txt`, `go/go.sum`, `java/jars.sha256`, `javascript/package-lock.json` and `dotnet/packages.lock.json`.
- The run prints `LPG_TEST_SEED` first and last. The same seed gives the same generated values and graph; `LPG_TEST_MULTIPLIER` scales their number.
- Exit status: 0 when every result is equal to the record or differs only as a rule allows; 1 otherwise; 2 for a wrong argument.

### The server under test

`LPG_BOLT_SERVER` and `LPG_BOLT_NOAUTH_SERVER` name two endpoints, with and without authentication. **The run deletes all their data.** The host of the first must:

- accept the basic credentials of `LPG_BOLT_USER` (default `neo4j`) and `LPG_BOLT_PASSWORD` (default `lpg-bolt-drivers`), and refuse all others;
- advertise the address of `LPG_BOLT_SERVER`, so that `neo4j://` works;
- have a uniqueness constraint on `(:U {k})`, because GQL has no statement for it.

`LPG_BOLT_DATABASE` (default `/public/lpg`) is the database named in `db`, and `LPG_BOLT_DIALECT` (default `gql`) chooses the texts in `queries.json`.

### Limits of the drivers with lpg

- Java: `Driver.verifyAuthentication` gives an error (DatabaseNotFound) even with the right credentials, because the driver runs the Cypher statement `SHOW DEFAULT DATABASE` on the database `system`, and lpg accepts GQL only. To check credentials, call `verifyConnectivity()` on a driver that has them, or run a statement in a session that has them.

## Files

| File | Content |
|---|---|
| `scenarios.json` | The identifier and purpose of each driver scenario. A suite that has another set fails. |
| `queries.json` | The statements. One text where GQL and Cypher agree, otherwise one per dialect, with the reason. |
| `values.json` | The fixed values that each driver sends and reads back. |
| `generate.py` | Writes the generated values and graph of one seed to one file, which all drivers read. |
| `python/`, `go/`, `java/`, `javascript/`, `dotnet/` | The suites of the drivers. The `norm` file of each gives the same JSON for the same behaviour; `python/norm.py` has the rules. |
| `raw/` | The raw client, built on `tools/expected-values/bolt.py`, and `proxy.py`, which forces a version on a driver. |
| `compare.py` | Writes records and compares results. |
| `allowed-gql.json` | The differences allowed to lpg, or required of it, each with its requirement. |
| `driver-differences.json` | Where another driver shows the same server differently than the Python driver, with the cause. |
| `records/<server>/` | The results, and `record.json`: image, digest, driver versions, date, counts, unstable parts. |

## Results

- A value is JSON with its type, such as `{"int": "1"}`. An error has its code, GQLSTATUS, causes and text.
- Identifiers, times, addresses, transaction numbers and connection names become placeholders such as `<int>`. A part that still differs between the two runs of a recording is written as `<unstable>` and not compared.
- `<driver>@<version>.json` holds only the scenarios whose result with that version differs from `<driver>.json`.
- **Fixed scenarios** are compared with the record. **Generated scenarios** (`generated.*`) are not recorded: they are compared with a Neo4j of the same run.
- Memgraph is a second reference, for information. It never overrides Neo4j.

## Change

- New scenario: add it to `scenarios.json` and to every suite, then record both servers. If a driver cannot do it, give the reason under `not_possible`, with the name of its suite.
- New difference of lpg: add a rule to `allowed-gql.json` only when a requirement decides it. Prefer `expect`, which checks lpg's own value and which no `paths` relaxes, to `paths`, which only allows the difference. In `suites`, write `java` and `java@*`: the pattern `java*` also matches `javascript`.
- New Neo4j or driver version: change the image in the runner, or the pinned versions (for Java the SHA-256 of the jar, for .NET and JavaScript the lock file that their tools write), record again, and read the diff of `records/`.
