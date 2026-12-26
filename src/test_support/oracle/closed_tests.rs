//! Generated writes under declared types and a uniqueness constraint, where
//! the elements that one row changes are many (rmp #594, #617), and copies of
//! an open graph into a closed one (#618). The model holds the few types of
//! the graph and says which records fit, and how a value is stored.

use std::collections::BTreeSet;

use rand::RngExt;
use rand::rngs::ChaCha8Rng;
use rand::seq::SliceRandom;

use super::tests::rounds;
use crate::api::{Parameters, Session, TransactionOptions};
use crate::test_support::env::Suppress;
use crate::test_support::{OWNER, lpg_test};
use crate::types::Value;
use crate::{ConstraintKind, Entity, Error};

/// The declared types of the nodes: `s` has at most 3 characters without the
/// label `B` and at most 9 with it, which needs `b`.
const TYPES: &str = "{(:A {i INT, k INT, c CHAR(3), s STRING(3)}), \
                      (:A&B {i INT, k INT, c CHAR(3), s STRING(9), b INT NOT NULL})}";

/// The values of `s`, those of at most 3 characters first. Spaces at the end
/// may be cut to fit.
const TEXTS: [&str; 6] = ["x", "abc", "ab   ", "", "abcd", "abcdefghi"];

/// What a node of the label `A` holds.
#[derive(Debug, Clone, PartialEq)]
struct Record {
    b_label: bool,
    k: Option<i64>,
    c: Option<&'static str>,
    s: Option<&'static str>,
    b: Option<i64>,
}

impl Record {
    fn draw(rng: &mut ChaCha8Rng, k: i64) -> Record {
        let b_label = rng.random_range(0..3) == 0;
        let texts = if b_label { &TEXTS[..] } else { &TEXTS[..4] };
        Record {
            b_label,
            k: (rng.random_range(0..5) > 0).then_some(k),
            c: [None, Some("a"), Some("abc")][rng.random_range(0..3)],
            s: (rng.random_range(0..5) > 0).then(|| texts[rng.random_range(0..texts.len())]),
            b: b_label.then(|| rng.random_range(0..4)),
        }
    }

    /// One change that a type may refuse.
    fn spoil(&mut self, rng: &mut ChaCha8Rng) {
        match rng.random_range(0..4) {
            0 => self.b = None,
            1 => self.b = Some(1),
            2 => self.s = Some("abcd"),
            _ => self.c = Some("abcd"),
        }
    }

    /// The codes with which a type may refuse it; none when it fits.
    fn refusals(&self) -> Vec<&'static str> {
        let most = if self.b_label { 9 } else { 3 };
        let long = |t: Option<&str>, n: usize| t.is_some_and(|t| t.trim_end_matches(' ').len() > n);
        let mut out = Vec::new();
        if self.b.is_some() != self.b_label {
            out.push("G2000");
        }
        if long(self.s, most) || long(self.c, 3) {
            out.push("22001");
        }
        out
    }

    /// Its row `labels, k, c, s, b` as the graph gives it.
    fn stored(&self, i: usize) -> Vec<Value> {
        let int = |x: Option<i64>| x.map_or(Value::Null, Value::Int);
        let most = if self.b_label { 9 } else { 3 };
        vec![
            Value::Int(i as i64),
            Value::Bool(self.b_label),
            int(self.k),
            self.c
                .map_or(Value::Null, |c| Value::string(&format!("{c:3}"))),
            (self.s).map_or(Value::Null, |s| Value::string(&s[..s.len().min(most)])),
            int(self.b),
        ]
    }

    /// Its properties with their literals, and NULL for those that it lacks.
    fn items(&self) -> [(&'static str, String); 4] {
        let int = |x: Option<i64>| x.map_or("NULL".to_owned(), |x| x.to_string());
        let text = |x: Option<&str>| x.map_or("NULL".to_owned(), |x| format!("'{x}'"));
        [
            ("k", int(self.k)),
            ("c", text(self.c)),
            ("s", text(self.s)),
            ("b", int(self.b)),
        ]
    }

    fn insert(&self, i: usize) -> String {
        let items: Vec<String> = (self.items().iter())
            .filter(|(_, v)| v != "NULL")
            .map(|(p, v)| format!(", {p}: {v}"))
            .collect();
        let labels = if self.b_label { "A&B" } else { "A" };
        format!("(:{labels} {{i: {i}{}}})", items.concat())
    }
}

/// The keys of `n` records, all different.
fn keys(rng: &mut ChaCha8Rng, n: usize) -> Vec<i64> {
    let mut keys: Vec<i64> = (0..n as i64 + 3).collect();
    keys.shuffle(rng);
    keys.truncate(n);
    keys
}

/// The rows of the last of `texts`, all in one transaction that is committed.
async fn commit(s: &Session, texts: &[String]) -> Result<Vec<Vec<Value>>, Error> {
    let tx = s.begin(TransactionOptions::default()).await?;
    let run = async {
        let mut rows = Vec::new();
        for text in texts {
            rows.clear();
            let mut stream = tx.execute(text, Parameters::new()).await?;
            while let Some(r) = stream.next().await? {
                rows.push(r);
            }
        }
        Ok(rows)
    };
    match run.await {
        Ok(rows) => tx.commit().await.map(|_| rows),
        Err(e) => {
            tx.rollback().await?;
            Err(e)
        }
    }
}

fn read(graph: &str) -> String {
    format!("USE {graph} MATCH (n) RETURN n.i AS i, n:B AS b, n.k, n.c, n.s, n.b ORDER BY i")
}

fn stored(all: &[Record]) -> Vec<Vec<Value>> {
    (all.iter().enumerate()).map(|(i, r)| r.stored(i)).collect()
}

fn insert(graph: &str, all: &[Record]) -> String {
    let nodes: Vec<String> = (all.iter().enumerate()).map(|(i, r)| r.insert(i)).collect();
    format!("USE {graph} INSERT {}", nodes.join(", "))
}

lpg_test! {
    /// A `SET` of 9 to 12 nodes in one row leaves every record that it says,
    /// or fails when one of the finished records does not fit a type or
    /// repeats a key that another node has when it is written.
    async fn a_set_of_many_elements_is_one_change(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = db.session(OWNER, None, None).await.unwrap();
        commit(&s, &[format!("CREATE GRAPH c {TYPES}")]).await.unwrap();
        s.create_constraint("/public/c", ConstraintKind::Unique, Entity::Node, "A", &["k"]).await.unwrap();
        let (mut kept, mut refused) = (0, BTreeSet::new());
        for _ in 0..rounds(ctx, 40) {
            let rng = ctx.rng();
            let n = rng.random_range(9..13);
            let draw = |rng: &mut ChaCha8Rng| -> Vec<Record> {
                let keys = keys(rng, n);
                keys.into_iter().map(|k| Record::draw(rng, k)).collect()
            };
            let mut before = draw(rng);
            let mut after = draw(rng);
            // Mostly new keys: one that a node of the row still has refuses
            // the statement.
            for r in &mut after {
                r.k = r.k.map(|k| if rng.random_range(0..40) == 0 { k } else { k + 100 });
            }
            // No item takes the label away.
            for (b, a) in before.iter_mut().zip(&after) {
                if b.b_label && !a.b_label {
                    *b = Record { k: b.k, ..a.clone() };
                }
            }
            match rng.random_range(0..6) {
                0 => after[rng.random_range(0..n)].spoil(rng),
                1 => after[rng.random_range(0..n)].k = after[rng.random_range(0..n)].k,
                _ => {}
            }
            let mut items: Vec<(usize, String)> = Vec::new();
            for (i, a) in after.iter().enumerate() {
                items.extend(a.items().iter().map(|(p, v)| (i, format!("n{i}.{p} = {v}"))));
                if a.b_label {
                    items.push((i, format!("n{i}:B")));
                }
            }
            items.shuffle(rng);
            // The records are written in the order of their first items.
            let mut order: Vec<usize> = Vec::new();
            for (i, _) in &items {
                if !order.contains(i) {
                    order.push(*i);
                }
            }
            let items: Vec<String> = items.into_iter().map(|(_, text)| text).collect();
            let nodes: Vec<String> = (0..n).map(|i| format!("(n{i} {{i: {i}}})")).collect();
            let set = format!("USE c MATCH {} SET {}", nodes.join(", "), items.join(", "));
            let clear = "USE c MATCH (n) DETACH DELETE n".to_owned();
            let insert = insert("c", &before);
            let got = commit(&s, &[clear, insert.clone()]).await;
            assert!(got.is_ok(), "{insert}: {got:?}");
            let got = commit(&s, &[set.clone(), read("c")]).await;
            let mut codes: Vec<&str> = after.iter().flat_map(Record::refusals).collect();
            // A key is checked when its record is written, as in Neo4j:
            // another record of the row may still hold it.
            let mut keys: Vec<Option<i64>> = before.iter().map(|r| r.k).collect();
            for i in order {
                let k = after[i].k;
                if k.is_some() && (0..n).any(|j| j != i && keys[j] == k) {
                    codes.push("22N79");
                }
                keys[i] = k;
            }
            match got {
                Ok(rows) => {
                    assert_eq!(codes, Vec::<&str>::new(), "not refused: {insert}\n{set}");
                    assert_eq!(rows, stored(&after), "{insert}\n{set}");
                    kept += 1;
                }
                Err(e) => {
                    assert!(codes.contains(&e.code()), "{e}, not {codes:?}: {insert}\n{set}");
                    let rows = commit(&s, &[read("c")]).await.unwrap();
                    assert_eq!(rows, stored(&before), "a refused write is stored: {insert}\n{set}");
                    refused.insert(e.code());
                }
            }
        }
        println!("{kept} kept, refused with {refused:?}");
        assert!(kept > 0, "every statement is refused");
        assert!(db.check_integrity().await.unwrap().is_ok());
    }
}

lpg_test! {
    /// `AS COPY OF` an open graph into a closed one stores each value as an
    /// `INSERT` into it does, or fails when a record fits no type.
    async fn a_copy_into_a_closed_graph_is_an_insert(ctx) {
        ctx.env().suppress(Suppress::Cranky).suppress(Suppress::ExtremeCap);
        let db = ctx.new_database().await;
        let s = db.session(OWNER, None, None).await.unwrap();
        commit(&s, &[format!("CREATE GRAPH TYPE t {TYPES}")]).await.unwrap();
        let mut kept = 0;
        for _ in 0..rounds(ctx, 25) {
            let rng = ctx.rng();
            let n = rng.random_range(1..13);
            let mut all: Vec<Record> = (keys(rng, n).into_iter()).map(|k| Record::draw(rng, k)).collect();
            if rng.random_range(0..4) == 0 {
                all[rng.random_range(0..n)].spoil(rng);
            }
            let source = insert("o", &all);
            let clean = ["DROP GRAPH IF EXISTS o", "DROP GRAPH IF EXISTS g", "CREATE GRAPH o ANY"];
            for text in clean.into_iter().chain([source.as_str()]) {
                commit(&s, &[text.to_owned()]).await.unwrap();
            }
            let copy = commit(&s, &["CREATE GRAPH g TYPED t AS COPY OF o".to_owned()]).await;
            let codes: Vec<&str> = all.iter().flat_map(Record::refusals).collect();
            if let Err(e) = copy {
                assert!(codes.contains(&e.code()), "{e}, not {codes:?}: {source}");
                continue;
            }
            assert_eq!(codes, Vec::<&str>::new(), "not refused: {source}");
            let rows = commit(&s, &[read("g")]).await.unwrap();
            assert_eq!(rows, stored(&all), "{source}");
            kept += 1;
        }
        println!("{kept} copied");
        assert!(kept > 0, "every copy is refused");
        assert!(db.check_integrity().await.unwrap().is_ok());
    }
}
