//! No result depends on how many rows, edges, bytes or items the engine
//! handles at once: batches, chunks, buffers, inline sizes and caches. Each
//! case runs with a size just below such a constant, at it and just above it,
//! and its answer is a formula of the size.

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::{
    Entity, ExportScope, Format, ImportMode, ImportRequest, ImportTarget, IndexKind, OnInvalid,
};

/// The sizes around each of `limits`.
fn around(limits: &[i64]) -> Vec<i64> {
    let mut out: Vec<i64> = limits.iter().flat_map(|n| [n - 1, *n, n + 1]).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The list 1 to `n` as `$ns`, `n` as `$n` and `n` - 1 as `$m`.
fn up_to(n: i64) -> Parameters {
    let mut p = param("n", Value::Int(n));
    p.insert("m".into(), Value::Int(n - 1));
    p.insert("ns".into(), Value::List((1..=n).map(Value::Int).collect()));
    p
}

lpg_test! {
    /// `n` rows, and a node with `n` edges, through each operator that reads
    /// or writes in parts.
    async fn a_number_of_rows_or_edges_changes_no_answer(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        let mut wrong = Vec::new();
        for n in around(&[8, 16, 32, 64, 128, 256, 512, 1024, 4096]) {
            let (t, two) = (n * (n + 1) / 2, 2 * n);
            rows(&s, &format!("CREATE GRAPH h{n} ANY")).await;
            rows(&s, &format!("SESSION SET GRAPH /public/h{n}")).await;
            let hub = "INSERT (h:H) FOR i IN $ns INSERT (h)-[:E {w: i}]->(:S {i: i})";
            rows_with(&s, hub, up_to(n)).await.unwrap();
            let nt = format!("{n}, {t}");
            for (text, want) in [
                ("MATCH (s:S) RETURN COUNT(*), SUM(s.i)", nt.clone()),
                ("MATCH (:H)-[e:E]->(s) RETURN COUNT(s), SUM(e.w)", nt.clone()),
                ("MATCH (s)<-[e]-(:H) RETURN COUNT(s), SUM(e.w)", nt.clone()),
                ("MATCH (h:H)-[e]-(s) RETURN COUNT(s), SUM(e.w)", nt.clone()),
                ("MATCH ALL TRAIL (h:H)-[e]-{1,2}(s) RETURN COUNT(*)", format!("{n}")),
                ("MATCH ALL TRAIL (a:S)-[e]-{2}(b:S {i: 1}) RETURN COUNT(*)", format!("{}", n - 1)),
                ("MATCH ANY SHORTEST (:H)-[e]->{1,3}(s:S {i: $n}) RETURN COUNT(*)", "1".into()),
                ("MATCH (h:H)-[e]->(s) |+| (h:H)-[e]->(s) RETURN COUNT(*), SUM(s.i)", format!("{two}, {}", 2 * t)),
                ("MATCH (h:H)-[e]->(s) | (h:H)-[e]->(s) RETURN COUNT(*), SUM(s.i)", nt.clone()),
                ("MATCH (h:H) MATCH (h)-[e {w: $n}]->(s) RETURN s.i", format!("{n}")),
                ("MATCH (s:S) RETURN s.i AS i ORDER BY i DESC LIMIT 1", format!("{n}")),
                ("MATCH (s:S) RETURN s.i AS i ORDER BY i OFFSET $m", format!("{n}")),
                ("MATCH (s:S) RETURN s.i AS i ORDER BY i DESC OFFSET 1 LIMIT $n NEXT RETURN COUNT(*), SUM(i)", format!("{}, {}", n - 1, t - n)),
                ("MATCH (s:S) RETURN DISTINCT s.i AS i NEXT RETURN COUNT(*), SUM(i)", nt.clone()),
                ("MATCH (s:S) RETURN MOD(s.i, 7) AS m, s.i AS i GROUP BY m, i NEXT RETURN COUNT(*), SUM(i)", nt.clone()),
                ("MATCH (s:S) RETURN COUNT(DISTINCT s.i), MAX(s.i), PERCENTILE_DISC(s.i, 1.0)", format!("{n}, {n}, {n}")),
                ("MATCH (s:S) RETURN s.i AS i UNION ALL MATCH (s:S) RETURN s.i AS i NEXT RETURN COUNT(*), SUM(i)", format!("{two}, {}", 2 * t)),
                ("MATCH (s:S) RETURN s.i AS i UNION MATCH (s:S) RETURN s.i AS i NEXT RETURN COUNT(*), SUM(i)", nt.clone()),
                ("MATCH (s:S) RETURN s.i AS i EXCEPT ALL FOR i IN $ns RETURN i NEXT RETURN COUNT(*)", "0".into()),
                ("FOR i IN $ns RETURN i INTERSECT ALL MATCH (s:S) RETURN s.i AS i NEXT RETURN COUNT(*), SUM(i)", nt.clone()),
                ("MATCH (s:S) RETURN COLLECT_LIST(s) AS l NEXT RETURN CARDINALITY(l)", format!("{n}")),
                ("MATCH (s:S) OPTIONAL { MATCH (s)-[]->(x) } RETURN COUNT(*), COUNT(x)", format!("{n}, 0")),
                ("MATCH (s:S) WHERE EXISTS { MATCH (s)<-[]-(:H) } RETURN COUNT(*)", format!("{n}")),
                ("MATCH (s:S) CALL (s) { RETURN 2 * s.i AS d } RETURN COUNT(*), SUM(d)", format!("{n}, {}", 2 * t)),
                ("MATCH (s:S) SET s.i = s.i + 1 ;; MATCH (s:S) RETURN COUNT(*), SUM(s.i)", format!("{n}, {}", t + n)),
                ("MATCH (h:H), (s:S) SET h.last = 1, s.i = s.i + 1 ;; MATCH (s:S) RETURN COUNT(*), SUM(s.i)", format!("{n}, {}", t + n)),
                ("MATCH (s:S) CALL (s) { INSERT (s)-[:F]->(:N {i: s.i}) } ;; MATCH (:S)-[:F]->(x) RETURN COUNT(*), SUM(x.i)", nt.clone()),
                ("MATCH (s:S) INSERT (:S {i: s.i}) ;; MATCH (s:S) RETURN COUNT(*), SUM(s.i)", format!("{two}, {}", 2 * t)),
                ("MATCH (h:H) DETACH DELETE h ;; MATCH (s:S) RETURN COUNT(*) UNION ALL MATCH (a)-[]-(b) RETURN COUNT(*)", format!("{n}; 0")),
                ("MATCH (h:H)-[e]->() DELETE e ;; MATCH (s) RETURN COUNT(*) UNION ALL MATCH (a)-[]-(b) RETURN COUNT(*)", format!("{}; 0", n + 1)),
                ("MATCH (s:S) DETACH DELETE s ;; MATCH (h) RETURN COUNT(*) UNION ALL MATCH (a)-[]-(b) RETURN COUNT(*)", "1; 0".into()),
                ("MATCH (:H)-[e {w: $n}]->() DELETE e ;; MATCH (:H)-[e]->() RETURN COUNT(e), SUM(e.w)", format!("{}, {}", n - 1, t - n)),
                ("CALL gds.wcc.stream(RECORD {}) YIELD componentId RETURN COUNT(*), COUNT(DISTINCT componentId)", format!("{}, 1", n + 1)),
                ("CREATE GRAPH c ANY AS COPY OF CURRENT_GRAPH ;; USE c MATCH (:H)-[e]->(s) RETURN COUNT(s), SUM(e.w)", nt.clone()),
            ] {
                let got = outcome(&s, text, &up_to(n)).await;
                if got != want {
                    wrong.push(format!("{n}: {text}\n  got  {got}\n  want {want}"));
                }
            }
            if n < 300 {
                // The work grows with the square of `n`.
                for text in [
                    "FOR i IN $ns MATCH (b:S {i: i}) RETURN COUNT(*), SUM(b.i)",
                    "MATCH (a:S), (b:S) WHERE a.i = b.i RETURN COUNT(*), SUM(b.i)",
                    "MATCH (s:S) RETURN COLLECT_LIST(s) AS l NEXT FOR x IN l MATCH (x)<-[e]-(h) RETURN COUNT(*), SUM(e.w)",
                ] {
                    let got = outcome(&s, text, &up_to(n)).await;
                    if got != nt {
                        wrong.push(format!("{n}: {text}\n  got  {got}\n  want {nt}"));
                    }
                }
            }
            // The edges of a node whose labels change are read in parts: one
            // that no type describes is found, wherever it is.
            rows(&s, &format!("CREATE GRAPH t{n} {{(:H), (:H&G), (:S {{i INT, w INT}}), (:H)-[:E {{w INT}}]->(:S), (:H&G)-[:E {{w INT NOT NULL}}]->(:S)}}")).await;
            rows(&s, &format!("SESSION SET GRAPH /public/t{n}")).await;
            rows_with(&s, hub, up_to(n)).await.unwrap();
            for (text, want) in [
                ("MATCH (h:H) SET h:G ;; MATCH (h:G)-[e]->() RETURN COUNT(*)", format!("{n}")),
                ("MATCH ()-[e {w: $n}]->() SET e.w = NULL ;; MATCH (h:H) SET h:G", "!G2000".into()),
                ("MATCH ()-[e {w: 1}]->() SET e.w = NULL ;; MATCH (h:H) SET h:G", "!G2000".into()),
                ("MATCH (s:S) SET s.i = CASE WHEN s.i = $n THEN 'x' ELSE 0 END", "!G2000".into()),
            ] {
                let got = outcome(&s, text, &up_to(n)).await;
                if got != want {
                    wrong.push(format!("{n}: {text}\n  got  {got}\n  want {want}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
    }
}

lpg_test! {
    /// Stored data: `n` edges of a node, `n` entries of an index, and `n`
    /// records of an exported file.
    async fn a_number_of_stored_elements_changes_no_answer(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        let sizes = around(&[8, 16, 32, 64, 128, 256, 512, 1024, 4096]);
        let index = s.create_index("/public/lpg", IndexKind::Range, Entity::Node, "I", &["i"]).await.unwrap();
        db.engine_handle().wait_index(index).unwrap();
        rows_with(&s, "FOR i IN $ns INSERT (:I {i: i})", up_to(4100)).await.unwrap();
        for &n in &sizes {
            rows_with(&s, "INSERT (:H {n: $n})", up_to(n)).await.unwrap();
            rows_with(&s, "MATCH (h:H {n: $n}) FOR i IN $ns INSERT (h)-[:E {w: i}]->(:S {n: $n})", up_to(n)).await.unwrap();
        }
        let mut wrong = Vec::new();
        for &n in &sizes {
            let t = n * (n + 1) / 2;
            for (text, want) in [
                ("MATCH (h:H {n: $n})-[e]->() RETURN COUNT(*), SUM(e.w)", format!("{n}, {t}")),
                ("MATCH (h:H {n: $n})-[:E]->() RETURN COUNT(*)", format!("{n}")),
                ("MATCH (h:H {n: $n})-[e {w: 1}]->() DELETE e ;; MATCH (h:H {n: $n})-[:E]->() RETURN COUNT(*)", format!("{}", n - 1)),
                ("MATCH (h:H {n: $n}) INSERT (h)-[:E {w: 0}]->(:S) ;; MATCH (h:H {n: $n})-[:E]->() RETURN COUNT(*)", format!("{}", n + 1)),
                ("MATCH (h:H {n: $n}) DETACH DELETE h ;; MATCH (:H {n: $n})-[:E]->() RETURN COUNT(*)", "0".into()),
                ("MATCH (x:I) WHERE x.i <= $n RETURN COUNT(*), SUM(x.i)", format!("{n}, {t}")),
                ("MATCH (x:I) WHERE x.i <= $n RETURN x.i AS i ORDER BY i DESC LIMIT 1", format!("{n}")),
                ("MATCH (x:I) RETURN x.i AS i ORDER BY i LIMIT $n NEXT RETURN COUNT(*), SUM(i)", format!("{n}, {t}")),
                ("MATCH (x:I) WHERE x.i <= $n DELETE x ;; MATCH (x:I) RETURN COUNT(*), MIN(x.i)", format!("{}, {}", 4100 - n, n + 1)),
                ("MATCH (x:I) WHERE x.i <= $n SET x.i = x.i + 10000 ;; MATCH (x:I) WHERE x.i > 10000 RETURN COUNT(*), SUM(x.i)", format!("{n}, {}", t + 10000 * n)),
            ] {
                let got = outcome(&s, text, &up_to(n)).await;
                if got != want {
                    wrong.push(format!("{n}: {text}\n  got  {got}\n  want {want}"));
                }
            }
        }
        // Files. The strings cross the buffers of the readers and writers.
        let dir = ctx.temp_dir().join("files");
        std::fs::create_dir(&dir).unwrap();
        let mut k = 0;
        for n in around(&[64, 512, 1024]) {
            for len in [1, 500, 8 << 10] {
                if n * len > 1 << 20 {
                    continue;
                }
                k += 1;
                rows(&s, &format!("CREATE GRAPH f{k} ANY")).await;
                let mut p = up_to(n);
                p.insert("t".into(), string(&"x".repeat(usize::try_from(len).unwrap())));
                rows_with(&s, &format!("USE f{k} INSERT (h:H) FOR i IN $ns INSERT (h)-[:E {{w: i}}]->(:S {{i: i, t: $t || CAST(i AS STRING)}})"), p).await.unwrap();
                let read = "MATCH ()-[e:E]->(s:S) RETURN COUNT(DISTINCT s.t), SUM(s.i), SUM(e.w), MIN(CHAR_LENGTH(s.t))";
                let want = shown(&rows(&s, &format!("USE f{k} {read}")).await);
                let t = n * (n + 1) / 2;
                assert_eq!(want, format!("{n}, {t}, {t}, {}", len + 1));
                for (format, name) in [(Format::Dump, "dump"), (Format::JsonLines, "jsonl"), (Format::GraphMl, "graphml")] {
                    let file = format!("{k}.{name}");
                    let scope = ExportScope::Graph(format!("/public/f{k}"));
                    s.export(scope, format, &dir, &[file.as_str()]).await.unwrap();
                    for (mode, m) in [(ImportMode::FastLoad, "a"), (ImportMode::Transactional, "b")] {
                        let graph = format!("/public/{name}{m}{k}");
                        rows(&s, &format!("CREATE GRAPH {graph} ANY")).await;
                        let mut req = ImportRequest::new(format, ImportTarget::Graph(graph.clone()), &dir, file.as_str(), format!("{name}{m}{k}").as_str());
                        req.mode = mode;
                        req.on_invalid = OnInvalid::Abort;
                        if let Err(e) = s.import(req).await {
                            wrong.push(format!("import {file} {m} of {n} by {len}: {e}"));
                            continue;
                        }
                        let got = shown(&rows(&s, &format!("USE {graph} {read}")).await);
                        if got != want {
                            wrong.push(format!("import {file} {m} of {n} by {len}\n  got  {got}\n  want {want}"));
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
        assert!(db.check_integrity().await.unwrap().is_ok());
    }
}

lpg_test! {
    /// Strings of `n` bytes, two of which differ only in their last byte, as
    /// values, keys of every kind and names.
    async fn a_number_of_bytes_changes_no_answer(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        let index = s.create_index("/public/lpg", IndexKind::Range, Entity::Node, "I", &["k"]).await.unwrap();
        db.engine_handle().wait_index(index).unwrap();
        let mut wrong = Vec::new();
        let mut sizes = around(&[8, 16, 480, 512, 1000, 1014, 1024, 2048, 4096, 8192, 65536]);
        sizes.extend(970..=1000);
        for n in sizes {
            let x = "x".repeat(usize::try_from(n).unwrap() - 1);
            let mut p = up_to(n);
            p.insert("l".into(), Value::List([format!("{x}a"), format!("{x}b"), x.clone(), format!("{x}ab")].iter().map(|t| string(t)).collect()));
            let all = "FOR k IN $l WITH ORDINALITY o INSERT (:A {k: k, o: o}) ;; ";
            let len = format!("{n}, {n}, {}, {}", n - 1, n + 1);
            for (text, want) in [
                ("MATCH (a:A) RETURN CHAR_LENGTH(a.k) AS l ORDER BY a.o", len.replace(", ", "; ")),
                ("MATCH (a:A) RETURN a.o ORDER BY a.k", "3; 1; 4; 2".into()),
                ("MATCH (a:A) RETURN a.o ORDER BY a.k DESC", "2; 4; 1; 3".into()),
                ("MATCH (a:A) RETURN a.o ORDER BY a.k LIMIT 2", "3; 1".into()),
                ("MATCH (a:A) RETURN DISTINCT a.k AS k NEXT RETURN COUNT(*)", "4".into()),
                ("MATCH (a:A) RETURN a.k AS k, COUNT(*) AS c GROUP BY k NEXT RETURN COUNT(*), SUM(c)", "4, 4".into()),
                ("MATCH (a:A) RETURN COUNT(DISTINCT a.k)", "4".into()),
                ("MATCH (a:A), (b:A) WHERE a.k = b.k RETURN COUNT(*), SUM(a.o * b.o)", "4, 30".into()),
                ("MATCH (a:A) FOR k IN $l FILTER a.k = k RETURN COUNT(*)", "4".into()),
                ("FOR k IN $l RETURN k UNION FOR k IN $l RETURN k NEXT RETURN COUNT(*)", "4".into()),
                ("FOR k IN $l RETURN k EXCEPT MATCH (a:A) WHERE a.o > 1 RETURN a.k AS k NEXT RETURN COUNT(*)", "1".into()),
                ("FOR k IN $l RETURN k INTERSECT MATCH (a:A) WHERE a.o > 1 RETURN a.k AS k NEXT RETURN COUNT(*)", "3".into()),
                ("MATCH (a:A {o: 1}) SET a.k = a.k || 'c' ;; MATCH (a:A {o: 1}) RETURN CHAR_LENGTH(a.k), COUNT(*)", format!("{}, 1", n + 1)),
                ("CREATE GRAPH c ANY AS COPY OF CURRENT_GRAPH ;; USE c MATCH (a:A) RETURN a.o ORDER BY a.k", "3; 1; 4; 2".into()),
                ("MATCH (a:A), (b:A) FILTER a.o < b.o INSERT (a)-[:R {k: a.k}]->(b) ;; MATCH ()-[r:R]->() RETURN COUNT(*), COUNT(DISTINCT r.k)", "6, 3".into()),
            ] {
                let got = outcome(&s, &format!("{all}{text}"), &p).await;
                if got != want {
                    wrong.push(format!("{n}: {text}\n  got  {got}\n  want {want}"));
                }
            }
            // An index refuses a long key, or finds it.
            for (text, want) in [
                ("FOR k IN $l MATCH (i:I {k: k}) RETURN COUNT(*)", "4"),
                ("FOR k IN $l WITH ORDINALITY o FILTER o = 1 MATCH (i:I) WHERE i.k >= k RETURN COUNT(*)", "3"),
                ("MATCH (i:I) RETURN i.o ORDER BY i.k", "3; 1; 4; 2"),
            ] {
                let got = outcome(&s, &format!("FOR k IN $l WITH ORDINALITY o INSERT (:I {{k: k, o: o}}) ;; {text}"), &p).await;
                let long = got.starts_with('!') && n > 970;
                if got != want && !long {
                    wrong.push(format!("{n}: {text}\n  got  {got}\n  want {want}"));
                }
            }
            // Two names that differ in the last byte.
            if (479..=16_382).contains(&n) {
                let text = format!(
                    "INSERT (:{x}a {{{x}a: 1}})-[:{x}a]->(:{x}b {{{x}b: 2}})-[:{x}b]->(:{x}a&{x}b {{{x}a: 4, {x}b: 8}}) ;; \
                     MATCH (n:{x}a) RETURN COUNT(*) AS c, SUM(n.{x}a) AS s UNION ALL MATCH (n:{x}b) RETURN COUNT(*) AS c, SUM(n.{x}b) AS s \
                     UNION ALL MATCH ()-[e:{x}b]->(n) RETURN COUNT(*) AS c, SUM(n.{x}a) AS s"
                );
                let got = outcome(&s, &text, &p).await;
                if got != "2, 5; 2, 10; 1, 4" {
                    wrong.push(format!("names of {n}: {got}"));
                }
                let text = format!("CREATE GRAPH {x}a ANY ;; CREATE GRAPH {x}b ANY ;; USE {x}a INSERT (:A) ;; USE {x}b MATCH (n) RETURN COUNT(*)");
                let got = outcome(&s, &text, &p).await;
                if got != "0" {
                    wrong.push(format!("graph names of {n}: {got}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
    }
}

lpg_test! {
    /// `n` parts of one text: properties, labels, items, operands, patterns,
    /// and decisions that the parser takes back.
    async fn a_number_of_parts_of_a_statement_changes_no_answer(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = session(&db, OWNER).await;
        rows_with(&s, "INSERT (:C {i: 0})", Parameters::new()).await.unwrap();
        for i in 1..=70 {
            rows(&s, &format!("MATCH (c:C {{i: {}}}) INSERT (c)-[:T {{w: {i}}}]->(:C {{i: {i}}})", i - 1)).await;
        }
        let join = |n: i64, sep: &str, f: &dyn Fn(i64) -> String| (1..=n).map(f).collect::<Vec<_>>().join(sep);
        let mut wrong = Vec::new();
        for n in around(&[8, 16, 32, 64, 128, 256, 512, 1024]) {
            let t = n * (n + 1) / 2;
            let props = join(n, ", ", &|i| format!("p{i}: {i}"));
            let mut cases = vec![
                (format!("INSERT (:A {{{props}}}) ;; MATCH (a:A) REMOVE a.p{n} ;; MATCH (a:A) RETURN a.p1, a.p{}, a.p{n}", n - 1), format!("1, {}, NULL", n - 1)),
                (format!("INSERT (:A) ;; MATCH (a:A) SET {} ;; MATCH (a:A) RETURN a.p1, a.p{n}", join(n, ", ", &|i| format!("a.p{i} = {i}"))), format!("1, {n}")),
                (format!("INSERT (:{}) ;; MATCH (a:L1&L{n}) RETURN COUNT(*)", join(n, "&", &|i| format!("L{i}"))), "1".into()),
                (format!("INSERT {} ;; MATCH (a:A) RETURN COUNT(*), SUM(a.i)", join(n, ", ", &|i| format!("(:A {{i: {i}}})"))), format!("{n}, {t}")),
                (format!("RETURN CARDINALITY([{}])", join(n, ", ", &|i| i.to_string())), format!("{n}")),
                (format!("FOR x IN [{}] RETURN SUM(x)", join(n, ", ", &|i| i.to_string())), format!("{t}")),
                (format!("RETURN 1 AS x {} NEXT RETURN COUNT(*)", join(n, " ", &|_| "UNION ALL RETURN 1 AS x".into())), format!("{}", n + 1)),
                // `<` opens the brackets of the type first, and is then taken
                // back to be a comparison (rmp #620).
                (format!("FOR x IN [{}] RETURN COUNT(*)", join(n, ", ", &|_| "1 IS TYPED ANY < TRUE".into())), format!("{n}")),
                (format!("LET graph = 1 FOR x IN [{}] RETURN SUM(x)", join(n, ", ", &|_| "graph".into())), format!("{n}")),
                (format!("LET table = 1 FOR x IN [{}] RETURN SUM(x)", join(n, ", ", &|_| "table".into())), format!("{n}")),
                (format!("CREATE GRAPH g {{{}}} ;; USE g INSERT (:T{n}) ;; USE g MATCH (n) RETURN COUNT(*)", join(n, ", ", &|i| format!("NODE TYPE N{i} LABEL T{i}"))), "1".into()),
            ];
            if n <= 65 {
                let chain = join(n, "", &|i| format!("-[e{i}]->(c{i})"));
                cases.push((format!("MATCH (c0:C {{i: 1}}){chain} RETURN c{n}.i"), format!("{}", n + 1)));
                cases.push((format!("MATCH (c0:C)-[e]->{{{n}}}(c) RETURN COUNT(*)"), format!("{}", 71 - n)));
                cases.push((format!("MATCH ANY SHORTEST (c0:C {{i: 1}})-[e]->*(c:C {{i: {}}}) RETURN CARDINALITY(e)", n + 1), format!("{n}")));
                let nodes = join(n, ", ", &|i| format!("(c{i}:C {{i: {i}}})"));
                cases.push((format!("MATCH {nodes} RETURN {}", join(n, " + ", &|i| format!("c{i}.i"))), format!("{t}")));
                cases.push((format!("MATCH {nodes} SET {} ;; MATCH (c:C) RETURN COUNT(c.z), SUM(c.z)", join(n, ", ", &|i| format!("c{i}.z = c{i}.i"))), format!("{n}, {t}")));
                cases.push((format!("MATCH {nodes} DETACH DELETE {} ;; MATCH (c:C) RETURN COUNT(*)", join(n, ", ", &|i| format!("c{i}"))), format!("{}", 71 - n)));
            }
            for (text, want) in cases {
                let got = outcome(&s, &text, &Parameters::new()).await;
                if got != want {
                    let text: String = text.chars().take(160).collect();
                    wrong.push(format!("{n}: {text}\n  got  {got}\n  want {want}"));
                }
            }
        }
        let items = join(4096, ", ", &|_| "1 IS TYPED ANY < TRUE".into());
        assert_eq!(int(&s, &format!("FOR x IN [{items}] RETURN COUNT(*)")).await, 4096);
        assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
    }
}
