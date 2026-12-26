//! Tests of the generators (rmp #103 acceptance): each gives the same
//! bytes for the same seed, and the fixed seeds 0 to 999
//! ([`super::COVERAGE_SEEDS`]) cover every variant it declares; generated
//! GQL statements are accepted, or fail with their intended GQLSTATUS;
//! generated schemas are created on their graph; generated B+tree entries
//! are stored and read back.

use rand::SeedableRng;
use rand::rngs::ChaCha8Rng;

use super::{COVERAGE_SEEDS, Coverage, btree, gql, graph, import, names, schema, values};
use crate::test_support::lpg_test;
use crate::types::Value;
use crate::types::lexical::TypeName;

fn rng(seed: u64) -> ChaCha8Rng {
    ChaCha8Rng::seed_from_u64(seed)
}

/// The record encoding of `values`: equal bytes mean equal values, floats
/// by bits.
fn bytes_of(values: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    crate::types::record::encode_row(values, &mut out).expect("a small row");
    out
}

/// The bytes of a generated graph: labels, types, endpoints and the
/// record encoding of every property.
fn graph_bytes(g: &graph::Graph) -> Vec<u8> {
    let mut out = Vec::new();
    for n in &g.0 {
        out.extend(format!("{:?}|", n.labels).bytes());
        for (k, v) in &n.props {
            out.extend(k.bytes());
            out.extend(bytes_of(std::slice::from_ref(v)));
        }
    }
    for e in &g.1 {
        out.extend(format!("{}>{}:{}:{}|", e.src, e.dst, e.ty, e.directed).bytes());
        for (k, v) in &e.props {
            out.extend(k.bytes());
            out.extend(bytes_of(std::slice::from_ref(v)));
        }
    }
    out
}

/// The variants of one runtime value, its elements included.
fn value_variants(v: &Value, depth: u32, cov: &mut Coverage) {
    let t = match TypeName::of(v) {
        TypeName::List(_) => "LIST".to_owned(),
        t => t.to_string(),
    };
    cov.add(format!("type {t}"));
    match v {
        Value::Int(i) if *i == i64::MIN || *i == i64::MAX => cov.add("integer extreme"),
        Value::Float(x) if x.is_nan() => cov.add("NaN"),
        Value::Float(x) if *x == f64::INFINITY => cov.add("+infinity"),
        Value::Float(x) if *x == f64::NEG_INFINITY => cov.add("-infinity"),
        Value::Float(x) if x.to_bits() == (-0.0f64).to_bits() => cov.add("-0.0"),
        Value::Float(x) if x.is_subnormal() => cov.add("subnormal"),
        Value::String(s) if s.is_empty() => cov.add("empty string"),
        Value::String(s) if s.chars().any(|c| c < ' ') => cov.add("control character"),
        Value::String(s) if s.contains('\u{FFFF}') || s.contains('\u{FFFE}') => {
            cov.add("noncharacter");
        }
        Value::ZonedDateTime(z) => cov.add(if z.named {
            "named-zone date-time"
        } else {
            "offset-only zoned date-time"
        }),
        Value::Point(p) => cov.add(format!("point {:?}", p.srid())),
        Value::List(items) => {
            if depth > 0 {
                cov.add("nested list or record");
            }
            for i in items.iter() {
                value_variants(i, depth + 1, cov);
            }
        }
        Value::Record(fields) => {
            if depth > 0 {
                cov.add("nested list or record");
            }
            for (_, i) in fields.iter() {
                value_variants(i, depth + 1, cov);
            }
        }
        _ => {}
    }
}

/// Every variant [`value_variants`] reports: the 22 names of runtime types and the
/// edge cases of `values.rs`'s module documentation.
const VALUE_VARIANTS: [&str; 37] = [
    "type NULL",
    "type BOOLEAN",
    "type INTEGER",
    "type FLOAT",
    "type DECIMAL",
    "type FLOAT128",
    "type FLOAT256",
    "type NODE",
    "type RELATIONSHIP",
    "type DATE",
    "type LOCAL TIME",
    "type LOCAL DATETIME",
    "type ZONED TIME",
    "type ZONED DATETIME",
    "type DURATION",
    "type STRING",
    "type BYTES",
    "type PATH",
    "type POINT",
    "type LIST",
    "type RECORD",
    "integer extreme",
    "NaN",
    "+infinity",
    "-infinity",
    "-0.0",
    "subnormal",
    "empty string",
    "control character",
    "noncharacter",
    "offset-only zoned date-time",
    "named-zone date-time",
    "point Cartesian2D",
    "point Wgs84_2D",
    "point Cartesian3D",
    "point Wgs84_3D",
    "nested list or record",
];

lpg_test! {
    /// Values: byte-equal per seed; over the fixed seeds 0 to 999 every
    /// runtime type and edge case occurs, and every property kind gives
    /// a property value (IV011).
    fn values_are_seeded_and_cover_every_variant(_ctx) {
        let draw = |seed: u64| -> Vec<Value> {
            let mut r = rng(seed);
            let mut out: Vec<Value> = (0..12).map(|_| values::random_value(&mut r, 0)).collect();
            out.push(values::mixed_property_value(&mut r));
            for k in 0..values::PROPERTY_KINDS {
                out.push(values::property_value(&mut r, k));
            }
            out
        };
        let mut cov = Coverage::default();
        for seed in COVERAGE_SEEDS {
            let a = draw(seed);
            assert_eq!(bytes_of(&a), bytes_of(&draw(seed)), "seed {seed}");
            for v in &a[..12] {
                value_variants(v, 0, &mut cov);
            }
            for v in &a[12..] {
                assert!(crate::types::lexical::is_property_value(v), "seed {seed}: {v:?}");
            }
        }
        // The type names `TypeName` prints, checked once so a renamed type
        // fails here rather than as a missing variant.
        let mut walk = Coverage::default();
        value_variants(&Value::Null, 0, &mut walk);
        assert!(format!("{walk:?}").contains("type NULL"), "{walk:?}");
        cov.assert_covers("values", &VALUE_VARIANTS);
    }
}

lpg_test! {
    /// Names: byte-equal per seed; every class occurs over the fixed
    /// seeds, each name is non-empty, free of control characters and of
    /// the class `name_of` was asked for.
    fn names_are_seeded_and_cover_every_class(_ctx) {
        let mut cov = Coverage::default();
        for seed in COVERAGE_SEEDS {
            let draw = |seed: u64| -> Vec<String> {
                let mut r = rng(seed);
                (0..4).map(|_| names::name(&mut r)).collect()
            };
            let a = draw(seed);
            assert_eq!(a, draw(seed), "seed {seed}");
            for n in &a {
                assert!(!n.is_empty() && !n.chars().any(char::is_control), "seed {seed}: {n:?}");
                cov.add(names::classify(n).name());
            }
            let mut r = rng(seed);
            for c in names::NameClass::ALL {
                let n = names::name_of(&mut r, c);
                assert_eq!(names::classify(&n), c, "seed {seed}: {n:?}");
            }
        }
        let all: Vec<&str> = names::NameClass::ALL.iter().map(|c| c.name()).collect();
        cov.assert_covers("names", &all);
    }
}

lpg_test! {
    /// Graphs: byte-equal per seed; both degrees, empty graphs,
    /// unlabelled and multi-label nodes, self-loops, parallel and
    /// anti-parallel edges, mixed-type properties and generated labels
    /// occur over the fixed seeds.
    fn graphs_are_seeded_and_cover_every_variant(_ctx) {
        let mut cov = Coverage::default();
        for seed in COVERAGE_SEEDS {
            let draw = |seed: u64| {
                let mut r = rng(seed);
                let spec = graph::GraphSpec::random(&mut r, 30, 50);
                (spec, graph::graph(&mut r, &spec))
            };
            let (spec, g) = draw(seed);
            assert_eq!(graph_bytes(&g), graph_bytes(&draw(seed).1), "seed {seed}");
            assert_eq!((g.0.len(), g.1.len()), (spec.nodes, spec.edges), "seed {seed}");
            assert!(g.1.iter().all(|e| e.src < g.0.len() && e.dst < g.0.len()));
            for v in graph::variants(&spec, &g) {
                cov.add(v);
            }
        }
        cov.assert_covers("graphs", &graph::VARIANTS);
    }
}

lpg_test! {
    /// Schemas: byte-equal per seed; every index kind and constraint kind
    /// on nodes and edges occurs over the fixed seeds.
    fn schemas_are_seeded_and_cover_every_kind(_ctx) {
        let mut cov = Coverage::default();
        for seed in COVERAGE_SEEDS {
            let draw = |seed: u64| {
                let mut r = rng(seed);
                let spec = graph::GraphSpec::random(&mut r, 12, 16);
                let g = graph::graph(&mut r, &spec);
                schema::schema(&mut r, &g, 6)
            };
            let a = draw(seed);
            assert_eq!(a, draw(seed), "seed {seed}");
            for s in &a {
                cov.add(s.variant());
            }
        }
        cov.assert_covers("schemas", &schema::VARIANTS);
    }
}

lpg_test! {
    /// Statements: byte-equal per seed (text and parameters); every
    /// statement kind occurs over the fixed seeds.
    fn statements_are_seeded_and_cover_every_kind(_ctx) {
        let mut cov = Coverage::default();
        for seed in COVERAGE_SEEDS {
            let draw = |seed: u64| {
                let mut r = rng(seed);
                let mut s = gql::GqlSchema::random(&mut r);
                (0..8).map(|_| gql::statement(&mut r, &mut s)).collect::<Vec<_>>()
            };
            let (a, b) = (draw(seed), draw(seed));
            for (x, y) in a.iter().zip(&b) {
                assert_eq!(x.text, y.text, "seed {seed}");
                let params = |s: &gql::Statement| bytes_of(&s.params.values().cloned().collect::<Vec<_>>());
                assert_eq!(params(x), params(y), "seed {seed}");
                cov.add(x.effect.variant());
            }
        }
        cov.assert_covers("statements", &gql::VARIANTS);
    }
}

lpg_test! {
    /// rmp #194, #195, #198 to #205: the statements of the fixed seeds
    /// draw every spelling of the sprint 10 GQL features the generator
    /// writes (the random workload runs these statements against its
    /// model).
    fn statements_draw_every_sprint_10_spelling(_ctx) {
        let spellings = [
            "DETACH DELETE n",
            "NODETACH DELETE n",
            "DELETE VALUE {",
            "DELETE e",
            "FILTER",
            " SET n:",
            " SET n IS ",
            " REMOVE n:",
            " REMOVE n IS ",
            "RETURN VALUE {",
            "CARDINALITY(COLLECT_LIST(n))",
            " NEXT RETURN count(n)",
            " NEXT YIELD u AS uid",
            " LET v = n.",
            "]->{1}()",
            "){1,1} RETURN",
            "MATCH ALL ()-[",
            "MATCH ALL SHORTEST ()-[",
            "MATCH p = ()-[",
            "MATCH ()<-[",
            "epochMillis",
        ];
        let mut seen = vec![0u32; spellings.len()];
        for seed in COVERAGE_SEEDS {
            let mut r = rng(seed);
            let mut s = gql::GqlSchema::random(&mut r);
            for _ in 0..8 {
                let st = gql::statement(&mut r, &mut s);
                for (i, x) in spellings.iter().enumerate() {
                    if st.text.contains(x) {
                        seen[i] += 1;
                    }
                }
            }
        }
        let missing: Vec<&str> = spellings
            .iter()
            .zip(&seen)
            .filter(|(_, n)| **n == 0)
            .map(|(x, _)| *x)
            .collect();
        assert!(missing.is_empty(), "never drawn: {missing:?}");
    }
}

lpg_test! {
    /// rmp #103 acceptance: every statement generated over the fixed
    /// seeds 0 to 999 (eight per seed, each over the seed's schema and
    /// state) runs through lpg's parser, binder and executor in a
    /// transaction of its own and commits, or is an intended error and
    /// fails with its GQLSTATUS. Graphs a seed created are dropped after
    /// it, so the next seed's names are free.
    fn generated_statements_run_or_fail_with_their_intended_gqlstatus(ctx) {
        use crate::query::binder::SessionCtx;
        use crate::query::exec::{Params, collect, run};
        // Statements must succeed: no refused memory reservation, and a
        // cap above the 753 664 bytes a `CREATE GRAPH` reserves (51N72
        // at the smallest cap, 475 136 bytes, measured 2026-12-11).
        ctx.env()
            .suppress(crate::test_support::env::Suppress::Cranky)
            .suppress(crate::test_support::env::Suppress::ExtremeCap);
        let e = ctx.new_engine();
        let session = SessionCtx::new(crate::test_support::OWNER);
        let exec = |text: &str, params: &Params| {
            let mut tx = e.begin(crate::tx::Isolation::Serializable).unwrap();
            let r = run(text, &mut tx, &session, params).and_then(|mut c| collect(&mut c, &mut tx));
            match r {
                Ok(_) => tx.commit().map(|_| ()).map_err(crate::error::Error::from),
                Err(err) => Err(err),
            }
        };
        let (mut ran, mut failed) = (0u32, 0u32);
        for seed in COVERAGE_SEEDS {
            let mut r = rng(seed);
            let mut s = gql::GqlSchema::random(&mut r);
            for _ in 0..8 {
                let st = gql::statement(&mut r, &mut s);
                match (exec(&st.text, &st.params), &st.effect) {
                    (Err(err), gql::Effect::Error { code }) => {
                        assert_eq!(err.code(), *code, "seed {seed}: {}: {err}", st.text);
                        failed += 1;
                    }
                    (Ok(()), gql::Effect::Error { code }) => {
                        panic!("seed {seed}: {} ran; expected {code}", st.text)
                    }
                    // Without a model, a NODETACH delete may meet a node
                    // with edges: the one refusal the generator cannot
                    // predict (`GraphModel::refusal`).
                    (
                        Err(err),
                        gql::Effect::DeleteNode {
                            detach: false, ..
                        },
                    ) if err.code() == gql::EDGES_STILL_EXIST => failed += 1,
                    (Err(err), _) => panic!("seed {seed}: {}: {err}", st.text),
                    (Ok(()), _) => ran += 1,
                }
            }
            for g in std::mem::take(&mut s.graphs) {
                exec(&format!("DROP GRAPH {}", names::quote(&g)), &Params::new())
                    .unwrap_or_else(|err| panic!("seed {seed}: drop {g}: {err}"));
            }
        }
        assert_eq!(ran + failed, 8000);
        assert!(failed > 0 && ran > 0, "ran {ran}, failed {failed}");
        let p = e.check_integrity().unwrap();
        assert!(p.is_empty(), "{p:?}");
        e.close().unwrap();
    }
}

lpg_test! {
    /// Import files: byte-equal per seed in every format; every kind of
    /// invalid record occurs over the fixed seeds, each with its position
    /// and GQLSTATUS. That the files import and the invalid records are
    /// reported is `format_conformance!`'s acceptance
    /// (`src/test_support/conformance/`).
    fn import_files_are_seeded_and_cover_every_invalid_kind(_ctx) {
        let mut cov = Coverage::default();
        for seed in COVERAGE_SEEDS {
            for format in import::FORMATS {
                let draw = |seed: u64| {
                    let mut r = rng(seed);
                    let spec = graph::GraphSpec::random(&mut r, 6, 8);
                    let g = graph::graph(&mut r, &spec);
                    import::import_files(&mut r, format, &g, "f", 3)
                };
                let a = draw(seed);
                assert_eq!(a.files, draw(seed).files, "seed {seed} {format:?}");
                assert_eq!(a.invalid.len(), 3);
                for i in &a.invalid {
                    cov.add(format!("{format:?} {}", i.kind.name()));
                }
            }
        }
        let mut declared = Vec::new();
        for format in import::FORMATS {
            declared.push(format!("{format:?} duplicate identifier"));
            declared.push(format!("{format:?} unknown endpoint"));
            declared.push(format!("{format:?} malformed record"));
        }
        declared.push("Csv bad integer field".to_owned());
        let declared: Vec<&str> = declared.iter().map(String::as_str).collect();
        cov.assert_covers("import files", &declared);
    }
}

lpg_test! {
    /// B+tree entries: byte-equal per seed; every key and value variant
    /// occurs over the fixed seeds.
    fn btree_entries_are_seeded_and_cover_every_variant(_ctx) {
        use crate::storage::btree::MAX_STAMPED_KEY;
        let mut cov = Coverage::default();
        for seed in COVERAGE_SEEDS {
            let draw = |seed: u64| {
                let mut r = rng(seed);
                let keys = btree::keys(&mut r, 24, MAX_STAMPED_KEY);
                let values: Vec<Vec<u8>> = (0..keys.len()).map(|_| btree::value(&mut r)).collect();
                (keys, values)
            };
            let (k, v) = draw(seed);
            assert_eq!((&k, &v), (&draw(seed).0, &draw(seed).1), "seed {seed}");
            assert!(k.windows(2).all(|w| w[0] < w[1]) && k.iter().all(|k| k.len() <= MAX_STAMPED_KEY));
            for x in btree::variants(&k, &v, MAX_STAMPED_KEY) {
                cov.add(x);
            }
        }
        cov.assert_covers("btree entries", &btree::VARIANTS);
    }
}

lpg_test! {
    /// Generated B+tree entries are valid: those of 20 seeds of the test's
    /// seed chain are put into a new tree of a transaction, committed, and
    /// read back equal from a new snapshot, and a scan returns them in
    /// order.
    fn generated_btree_entries_are_stored_and_read_back(ctx) {
        use crate::storage::btree::{Keys, MAX_STAMPED_KEY};
        // A write set of overflow values over three pages exceeds the
        // smallest cap (`MemoryLimit` of 258 214 bytes at 475 136,
        // measured 2026-12-11).
        ctx.env()
            .suppress(crate::test_support::env::Suppress::Cranky)
            .suppress(crate::test_support::env::Suppress::ExtremeCap);
        let e = ctx.new_engine();
        let mut trees = Vec::new();
        for _ in 0..20 {
            let keys = btree::keys(ctx.rng(), 40, MAX_STAMPED_KEY);
            let values: Vec<Vec<u8>> = (0..keys.len()).map(|_| btree::value(ctx.rng())).collect();
            let mut tx = e.begin(crate::tx::Isolation::Serializable).unwrap();
            let tree = tx.create_tree(Keys::Prefix).unwrap();
            trees.push(tree.id());
            for (k, v) in keys.iter().zip(&values) {
                tx.put(tree, k, v).unwrap();
            }
            tx.commit().unwrap();
            let mut tx = e.begin(crate::tx::Isolation::Snapshot).unwrap();
            let tree = tx.tree(tree.id()).unwrap();
            for (k, v) in keys.iter().zip(&values) {
                assert_eq!(tx.get(tree, k).unwrap().as_ref(), Some(v), "key {k:?}");
            }
            tx.abort();
        }
        // The trees are raw: no catalog definition names them.
        let p = e.check_integrity_except(&trees).unwrap();
        assert!(p.is_empty(), "{p:?}");
        let location = e.core().location.clone();
        e.close().unwrap();
        ctx.raw_trees_on_close(&location, &trees);
    }
}

lpg_test! {
    /// rmp #103 acceptance (schemas): every index and constraint generated
    /// for a graph is created on it. Eight graphs of the seed chain are
    /// imported, each into a graph of its own, and their schemas (up to
    /// six specs each) created through the session API.
    async fn generated_schemas_are_created_on_their_graph(ctx) {
        use crate::test_support::r#gen::schema::SchemaObject;
        // As `generated_statements_run_or_fail_with_their_intended_gqlstatus`:
        // a `CREATE GRAPH` needs more than the smallest cap.
        ctx.env()
            .suppress(crate::test_support::env::Suppress::Cranky)
            .suppress(crate::test_support::env::Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let session = db.session(crate::test_support::OWNER, None, None).await.unwrap();
        let dir = ctx.temp_dir().join("files");
        std::fs::create_dir(&dir).unwrap();
        let mut created = 0;
        for i in 0..8 {
            let spec = graph::GraphSpec::random(ctx.rng(), 12, 16);
            let g = graph::graph(ctx.rng(), &spec);
            let specs = schema::schema(ctx.rng(), &g, 6);
            let files = import::import_files(ctx.rng(), crate::ops::bulk::Format::JsonLines, &g, &format!("g{i}"), 0);
            files.write_to(&dir);
            let path = format!("/public/s{i}");
            session
                .execute(&format!("CREATE GRAPH s{i} ANY"), crate::api::Parameters::new())
                .await
                .unwrap();
            let s = session.import(files.request(&path, &dir, &format!("r{i}"))).await.unwrap();
            assert_eq!((s.nodes, s.edges, s.invalid), (files.nodes, files.edges, 0));
            for sp in &specs {
                let props: Vec<&str> = sp.properties.iter().map(String::as_str).collect();
                let r = match &sp.object {
                    SchemaObject::Index(k) => {
                        session.create_index(&path, *k, sp.entity, &sp.label, &props).await
                    }
                    SchemaObject::Constraint(k) => {
                        session.create_constraint(&path, k.clone(), sp.entity, &sp.label, &props).await
                    }
                };
                r.unwrap_or_else(|err| panic!("graph {i}: {sp:?}: {err}"));
                created += 1;
            }
        }
        assert!(created > 0);
        drop(session);
        db.close().await.unwrap();
    }
}

#[cfg(feature = "bolt")]
mod bolt {
    //! The generators of Bolt input (rmp #511).

    use super::super::bolt;
    use super::{COVERAGE_SEEDS, Coverage, rng};
    use crate::bolt::Version;

    #[test]
    fn bolt_values_repeat_and_cover_every_variant() {
        let mut cov = Coverage::default();
        for seed in COVERAGE_SEEDS {
            let run = || {
                let (mut r, mut bytes) = (rng(seed), Vec::new());
                let sent = bolt::sent(&mut r, &mut bytes, Version::new(6, 1), 3);
                let (mut chunks, mut damaged) = (Vec::new(), bytes.clone());
                bolt::chunks(&mut r, &bytes, &mut chunks);
                bolt::damage(&mut r, &mut damaged);
                (sent, bytes, chunks, damaged)
            };
            let first = run();
            assert!(first.1 == run().1 && first.2 == run().2 && first.3 == run().3);
            bolt::variants(&first.0, &mut cov);
        }
        cov.assert_covers("bolt values", bolt::VARIANTS);
    }
}
