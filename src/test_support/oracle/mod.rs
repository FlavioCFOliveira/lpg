//! Oracles of query results (rmp #467, #468): a campaign that hunts wrong
//! data, that is a wrong row or a wrong stored value without an error.
//!
//! * [`ast`]: statements as trees, printed as GQL and as Cypher 25.
//! * [`gen`]: a seeded, typed generator of graphs and statements.
//! * [`value`], [`eval`]: a naive reference evaluator, independent of
//!   `src/query`.
//! * [`run`], [`shrink`]: a statement on lpg, the verdict, and the smallest
//!   form of a failing one.
//! * [`path`], [`path_gen`], [`path_eval`]: path patterns of every form of
//!   the grammar, and all their matches by brute force (rmp #594).
//! * [`tally`]: how many statements with each feature a run judged.
//! * [`typed`]: declared types, for `CAST` and `IS TYPED`.
//! * [`relations`], [`settings`], [`laws`]: metamorphic relations, one
//!   statement under many settings, laws of the comparisons of values.
//! * [`differential`], [`neo4j`]: the same statements on Neo4j.
//!
//! The design and the sources are in `docs/technical-spec/quality-and-testing.md`
//! (TS-30, "Statement oracles").

mod ast;
mod closed_tests;
mod differential;
mod eval;
mod r#gen;
mod laws;
mod mode_tests;
mod neo4j;
mod path;
mod path_eval;
mod path_gen;
mod path_tests;
mod planted_tests;
mod relations;
mod run;
mod settings;
mod shrink;
mod tally;
mod tests;
mod typed;
mod value;
