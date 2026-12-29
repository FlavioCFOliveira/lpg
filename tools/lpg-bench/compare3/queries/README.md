# Query sets of the three-database comparison

* `interactive/cypher/`: the reference Cypher of LDBC SNB Interactive v1, **copied unchanged** from [ldbc/ldbc_snb_interactive_v1_impls](https://github.com/ldbc/ldbc_snb_interactive_v1_impls) at commit `11db98cc2ba14c33492f6c0c34e68c8be7e22e5f`, `cypher/queries/`. Copyright Linked Data Benchmark Council, Apache License 2.0 (`LICENSE-APACHE` at the root of this repository). `interactive-complex-<n>.cypher` is `IC<n>.cypher`, `interactive-short-<n>.cypher` is `IS<n>.cypher` and `interactive-update-<n>.cypher` is `IU<n>.cypher`.
* `interactive/memgraph/`: the statements that Memgraph 3.15.0 needs in another form. They are changed copies of the files above, under the same licence; the first lines of each file state the change and its cause. Memgraph runs the reference text of every other query.
* `micro/cypher/`: the project's layout micro-workloads L1 to L5 (`src/micro/queries.rs`) in Cypher.
* `bi/memgraph/`: the same as `interactive/memgraph/` for LDBC SNB Business Intelligence, changed from [ldbc/ldbc_snb_bi](https://github.com/ldbc/ldbc_snb_bi) at commit `47dd38b40844ecdb0e42e5a610c369535304786d`, `neo4j/queries/` (Apache License 2.0, same copyright holder). The reference Cypher itself is in `algs/ldbc-bi/cypher/`. `precompute/` holds the statements that BI19 and BI20 need before they run.

The GQL of lpg is not here: `algs/ldbc-snb/snb.tasks`, `algs/ldbc-bi/bi.tasks` and `src/micro/queries.rs` hold it.
