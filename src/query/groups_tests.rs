//! The group table against a map, and its charges against the allocator.

use std::collections::BTreeMap;

use rand::RngExt;

use super::*;
use crate::test_support::lpg_test;

/// The bytes charged so far, and the most at once.
#[derive(Default)]
struct Charged {
    now: u64,
    most: u64,
}

impl Charged {
    fn ask(&mut self, g: Growth) {
        self.now += g.ask;
        self.most = self.most.max(self.now);
    }
}

lpg_test! {
    /// A set of keys gives back what was added, in order, also with keys that
    /// fill a chunk, and with more chunks than the short places name.
    fn keys_are_found_with_the_bytes_beside_them(ctx) {
        let mut rng = ctx.stream("keys");
        for (n, long) in [(6, 40), (3_000, 40), (40_000, 12), (1_500, 60_001)] {
            let mut keys = Keys::<4>::new();
            let mut model = BTreeMap::new();
            let mut order = Vec::new();
            let mut charged = Charged::default();
            for i in 0..n as u32 {
                // Of two long keys, none fits the rest of a chunk.
                let len = if long > 60_000 { rng.random_range(40_000..long) } else { rng.random_range(0..long) };
                let v = Value::string(&format!("{:0len$}", rng.random_range(0..n)));
                let k = key::encode_all(&[v]);
                let known = keys.get(&k).map(u32::from_le_bytes);
                assert_eq!(known, model.get(&k).copied());
                if known.is_none() {
                    let g = keys.growth(k.len());
                    charged.ask(g);
                    keys.add(&k, i.to_le_bytes());
                    charged.now -= g.back;
                    model.insert(k.clone(), i);
                    order.push((i.to_le_bytes(), k));
                }
            }
            assert_eq!(keys.len(), model.len());
            assert!(keys.iter().eq(order.iter().map(|(i, k)| (*i, k.as_slice()))));
            for (k, i) in &model {
                assert_eq!(keys.get(k), Some(i.to_le_bytes()));
            }
            if long > 60_000 {
                assert!(keys.rest.len() > 1 << (PLACE_BITS - 16), "the long places");
            }
            let held = keys.first.capacity()
                + keys.rest.iter().map(Vec::capacity).sum::<usize>()
                + 4 * keys.index.len();
            assert!(charged.now >= held as u64, "{} charged of {held}", charged.now);
        }
    }
}

/// Input `i` of the function `kind`.
fn input(kind: AggKind, i: i64) -> Value {
    let v = match kind {
        AggKind::Min | AggKind::Max | AggKind::CollectList if i % 3 == 0 => {
            Value::string(&"y".repeat(1 + i as usize % 70))
        }
        AggKind::Sum if i % 5 == 0 => Value::Int(i64::MAX - i),
        _ => Value::Int(i),
    };
    if kind.ranks() {
        return Value::List(vec![v, Value::Float(0.5)].into());
    }
    v
}

/// rmp #674, AC: what a table is charged is at least what it allocates, for
/// every function, with and without `DISTINCT`, for keys that give their
/// values back and for others, for few and many groups; at the end and at the
/// most.
#[test]
fn a_group_is_charged_for_what_it_allocates() {
    let kinds = [
        AggKind::CountStar,
        AggKind::Count,
        AggKind::Sum,
        AggKind::Avg,
        AggKind::Min,
        AggKind::Max,
        AggKind::StddevSamp,
        AggKind::StddevPop,
        AggKind::CollectList,
        AggKind::PercentileCont,
        AggKind::PercentileDisc,
    ];
    for kind in kinds {
        for distinct in [false, true] {
            for elements in [false, true] {
                for (n, rows) in [(1u64, 3_000), (7, 12), (3_000, 2)] {
                    let aggs = [(kind, distinct), (AggKind::Count, false)];
                    // Made outside, since the table shares or copies them.
                    let inputs: Vec<Value> = (0..rows).map(|i| input(kind, i)).collect();
                    let mut charged = Charged::default();
                    let mut table = None;
                    let info = allocation_counter::measure(|| {
                        let mut t = Groups::new(2, aggs.into_iter());
                        for g in 0..n {
                            let mut kv = [Value::Node(g), Value::Edge(g / 2)];
                            if !elements {
                                kv[1] = Value::string(&format!("{g:030}"));
                            }
                            let k = key::encode_all(&kv);
                            let growth = t.growth(k.len(), &kv);
                            charged.ask(growth);
                            let accs = aggs.iter().map(|(k, d)| Accumulator::new(*k, *d));
                            let at = t.add(&k, &kv, accs);
                            charged.now -= growth.back;
                            for v in &inputs {
                                for acc in t.accs(at) {
                                    let growth = acc.growth(v);
                                    charged.ask(growth);
                                    acc.update(v).unwrap();
                                    charged.now -= growth.back;
                                }
                            }
                        }
                        table = Some(t);
                    });
                    let what = format!("{kind:?} {distinct} {elements} {n}");
                    let held = info.bytes_current as u64;
                    assert!(charged.now >= held, "{what}: {} of {held}", charged.now);
                    // The buffers of a key live beside the table for a moment.
                    let most = info.bytes_max;
                    assert!(
                        charged.most + 512 >= most,
                        "{what}: {} of {most}",
                        charged.most
                    );
                    if n == 3_000 {
                        let per = |b: u64| b / n;
                        println!(
                            "{what}: {} B charged, {} B allocated per group",
                            per(charged.now),
                            per(held)
                        );
                    }
                    let t = table.unwrap();
                    assert_eq!(t.len(), n as usize);
                }
            }
        }
    }
}

/// rmp #674: a million groups of two nodes with a count, as BI4 has, fit a
/// quota of 64 MiB, and each needs less than 62 bytes.
#[test]
fn a_million_groups_of_two_nodes_fit_the_quota() {
    let n = 1_066_356u64;
    let mut charged = Charged::default();
    let mut t = Groups::new(2, [(AggKind::Count, false)].into_iter());
    for g in 0..n {
        let kv = [Value::Node(g % 111), Value::Node(g)];
        let k = key::encode_all(&kv);
        let growth = t.growth(k.len(), &kv);
        charged.ask(growth);
        t.add(&k, &kv, [Accumulator::new(AggKind::Count, false)]);
        charged.now -= growth.back;
    }
    println!("{} B now, {} B at the most", charged.now, charged.most);
    assert!(
        charged.most < (64 << 20) - (384 << 10),
        "{} B",
        charged.most
    );
    let k = key::encode_all(&[Value::Node(5), Value::Node(111 * 40 + 5)]);
    assert_eq!(t.find(&k), Some(111 * 40 + 5));
}
