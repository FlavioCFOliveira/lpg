//! Every site of a declared type takes a value by one rule (rmp #567, #581).

use super::*;
use crate::test_support::env::Suppress;
use crate::test_support::lpg_test;
use crate::{ExportScope, Format, ImportRequest, ImportTarget};

/// A type, a value and what a site of the type holds of it.
const VALUES: [(&str, &str, &str); 21] = [
    ("STRING(1)", "'a  '", "'a'"),
    ("STRING(1)", "'ab'", "!22001"),
    ("STRING(2, 3)", "'abc '", "'abc'"),
    ("STRING(2, 3)", "'a'", "!22G03"),
    ("CHAR(3)", "'é'", "'é  '"),
    ("BYTES(1)", "X'010000'", "X'01'"),
    ("BYTES(1)", "X'0102'", "!22001"),
    ("BINARY(2)", "X'01'", "X'0100'"),
    ("DECIMAL(3, 1)", "1.25", "1.3"),
    ("DECIMAL(3, 1)", "7", "7.0"),
    ("DECIMAL(3, 1)", "100", "!22003"),
    ("FLOAT32", "0.1E0", "0.10000000149011612"),
    // The binary16 number nearest to 0.1 is 1638 x 2^-14.
    ("FLOAT16", "0.1E0", "0.0999755859375"),
    ("INT8", "127", "127"),
    ("INT8", "128", "!22G03"),
    ("INT", "'1'", "!22G03"),
    ("FLOAT", "1", "!22G03"),
    ("STRING(1)", "NULL", "NULL"),
    ("INT | STRING(1)", "'a '", "'a'"),
    ("LIST<STRING(1)>", "['a ', 'b']", "['a', 'b']"),
    ("INT NOT NULL", "NULL", "!22004"),
];

/// The sites, `#T` for the type and `#V` for the value: each gives the value
/// that it holds.
const SITES: [(&str, &str); 14] = [
    ("variable", "LET VALUE x :: #T = #V RETURN x"),
    ("definition", "VALUE x :: #T = #V RETURN x"),
    ("record", "VALUE r :: RECORD {a #T} = {a: #V} RETURN r.a"),
    ("list", "VALUE l :: LIST<#T> = [#V] FOR x IN l RETURN x"),
    (
        "table",
        "TABLE t :: TABLE {a #T} = { RETURN #V AS a } FOR r IN t RETURN r.a",
    ),
    (
        "table of two columns, in another order",
        "TABLE t :: TABLE {a #T, b INT} = { RETURN 1 AS b, #V AS a } FOR r IN t RETURN r.a",
    ),
    (
        "list in a table",
        "TABLE t :: TABLE {a LIST<#T>} = { RETURN [#V] AS a } FOR r IN t FOR x IN r.a RETURN x",
    ),
    (
        "table in a record",
        "VALUE r :: RECORD {t TABLE {a #T}} = {t: TABLE { RETURN #V AS a }} \
         FOR q IN r.t RETURN q.a",
    ),
    (
        "table in a table",
        "TABLE t :: TABLE {u TABLE {a #T}} = { RETURN TABLE { RETURN #V AS a } AS u } \
         FOR r IN t FOR q IN r.u RETURN q.a",
    ),
    (
        "value parameter",
        "SESSION SET VALUE $p :: #T = #V ;; RETURN $p",
    ),
    (
        "record parameter",
        "SESSION SET VALUE $p :: RECORD {a #T} = {a: #V} ;; RETURN $p.a",
    ),
    (
        "table parameter",
        "SESSION SET TABLE $p :: TABLE {a #T} = { RETURN #V AS a } ;; FOR r IN $p RETURN r.a",
    ),
    (
        "INSERT",
        "CREATE GRAPH c {(:P {a #T})} ;; USE c INSERT (p:P {a: #V}) RETURN p.a",
    ),
    (
        "SET",
        "CREATE GRAPH c {(:P {a #T})} ;; USE c INSERT (p:P) SET p.a = #V RETURN p.a",
    ),
];

/// What `site` gives for value `v` of type `t` when a variable holds `held`.
///
/// A nested NULL makes the whole value one of another type. The graph type
/// refuses a property of another type; a string that is too short fails
/// before, where it is assigned.
fn expected<'a>(site: &str, t: &str, held: &'a str) -> &'a str {
    match (site, held) {
        ("variable" | "definition" | "value parameter", _) => held,
        ("INSERT" | "SET" | "import", "!22G03") if t != "STRING(2, 3)" => "!G2000",
        ("INSERT" | "SET" | "import", "!22004") => "!G2000",
        (_, "!22004") => "!22G03",
        _ => held,
    }
}

lpg_test! {
    /// Each value at each kind of site.
    async fn every_site_takes_a_value_by_one_rule(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let dir = ctx.temp_dir().join("files");
        std::fs::create_dir(&dir).unwrap();
        let mut wrong = Vec::new();
        let mut note = |site: &str, (t, v, held): (&str, &str, &str), got: &str| {
            let want = expected(site, t, held);
            if got != want {
                wrong.push(format!("{site}, {v} to {t}: got {got}, want {want}"));
            }
        };
        for (i, case) in VALUES.into_iter().enumerate() {
            let (t, v, _) = case;
            // The parameters of a session outlive the transaction.
            let s = session(&db, OWNER).await;
            for (site, text) in SITES {
                let text = text.replace("#T", t).replace("#V", v);
                note(site, case, &outcome(&s, &text, &Parameters::new()).await);
            }
            let (from, to) = (format!("/public/from{i}"), format!("/public/to{i}"));
            rows(&s, &format!("CREATE GRAPH {from} ANY")).await;
            rows(&s, &format!("USE {from} INSERT (:P {{a: {v}}})")).await;
            rows(&s, &format!("CREATE GRAPH {to} {{(:P {{a {t}}})}}")).await;
            let file = format!("f{i}");
            s.export(ExportScope::Graph(from), Format::JsonLines, &dir, &[&file])
                .await
                .unwrap();
            let target = ImportTarget::Graph(to.clone());
            let req = ImportRequest::new(Format::JsonLines, target, &dir, &file, &format!("r{i}"));
            let got = match s.import(req).await {
                Ok(_) => shown(&rows(&s, &format!("USE {to} MATCH (p) RETURN p.a")).await),
                Err(e) => format!("!{}", e.code()),
            };
            note("import", case, &got);
        }
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    }
}
