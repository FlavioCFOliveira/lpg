# Bolt behaviour, driven by the official drivers

One list of scenarios runs on a Bolt server through the official Neo4j drivers for Python (6.4.1) and Go (6.4.0), and a raw client covers what the drivers hide. The results of Neo4j are recorded in `records/`; lpg's Bolt server must give the same results, except for the differences that a requirement decides (`allowed-gql.json`). Origin: rmp #514.

## Run

    .config/bolt-drivers.sh                         # a Neo4j against its own record
    .config/bolt-drivers.sh --all-versions          # also with each Bolt version forced on the drivers
    LPG_BOLT_SERVER=127.0.0.1:7687 LPG_BOLT_NOAUTH_SERVER=127.0.0.1:7688 .config/bolt-drivers.sh
    .config/bolt-drivers.sh record neo4j            # or memgraph: writes the record

- The run needs docker, Python 3 with `venv` and `pip`, Go and `jq`. The first run downloads the drivers, at the versions and hashes in `python/requirements.txt` and `go/go.sum`.
- The run prints `LPG_TEST_SEED` first and last. The same seed gives the same generated values and graph; `LPG_TEST_MULTIPLIER` scales their number.
- Exit status: 0 when every result is equal to the record or differs only as a rule allows; 1 otherwise; 2 for a wrong argument.

### The server under test

`LPG_BOLT_SERVER` and `LPG_BOLT_NOAUTH_SERVER` name two endpoints, with and without authentication. **The run deletes all their data.** The host of the first must:

- accept the basic credentials of `LPG_BOLT_USER` (default `neo4j`) and `LPG_BOLT_PASSWORD` (default `lpg-bolt-drivers`), and refuse all others;
- advertise the address of `LPG_BOLT_SERVER`, so that `neo4j://` works;
- have a uniqueness constraint on `(:U {k})`, because GQL has no statement for it.

`LPG_BOLT_DATABASE` (default `/public/lpg`) is the database named in `db`, and `LPG_BOLT_DIALECT` (default `gql`) chooses the texts in `queries.json`.

## Files

| File | Content |
|---|---|
| `scenarios.json` | The identifier and purpose of each driver scenario. A suite that has another set fails. |
| `queries.json` | The statements. One text where GQL and Cypher agree, otherwise one per dialect, with the reason. |
| `values.json` | The fixed values that each driver sends and reads back. |
| `generate.py` | Writes the generated values and graph of one seed to one file, which both drivers read. |
| `python/`, `go/` | The two suites. `norm.py` and `norm.go` give the same JSON for the same behaviour. |
| `raw/` | The raw client, built on `tools/expected-values/bolt.py`, and `proxy.py`, which forces a version on a driver. |
| `compare.py` | Writes records and compares results. |
| `allowed-gql.json` | The differences allowed to lpg, or required of it, each with its requirement. |
| `driver-differences.json` | Where the two drivers show the same server differently. |
| `records/<server>/` | The results, and `record.json`: image, digest, driver versions, date, counts, unstable parts. |

## Results

- A value is JSON with its type, such as `{"int": "1"}`. An error has its code, GQLSTATUS, causes and text.
- Identifiers, times, addresses, transaction numbers and connection names become placeholders such as `<int>`. A part that still differs between the two runs of a recording is written as `<unstable>` and not compared.
- `<driver>@<version>.json` holds only the scenarios whose result with that version differs from `<driver>.json`.
- **Fixed scenarios** are compared with the record. **Generated scenarios** (`generated.*`) are not recorded: they are compared with a Neo4j of the same run.
- Memgraph is a second reference, for information. It never overrides Neo4j.

## Change

- New scenario: add it to `scenarios.json` and to both suites, then record both servers. If a driver cannot do it, give the reason under `not_possible`.
- New difference of lpg: add a rule to `allowed-gql.json` only when a requirement decides it. Prefer `expect`, which checks lpg's own value, to `paths`, which only allows the difference.
- New Neo4j or driver version: change the image in the runner, or the pinned versions, record again, and read the diff of `records/`.
