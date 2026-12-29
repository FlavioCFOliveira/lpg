//! Tests of the graph layout (rmp #32): stable identifiers, concurrent
//! writers, expansion at a snapshot, node deletion against concurrent edge
//! creation, the cross-tree integrity check and the statistics.

#[cfg(not(any(loom, shuttle)))]
mod graph {
    use std::collections::{BTreeMap, BTreeSet, HashSet};

    use rand::RngExt;
    use rand::rngs::ChaCha8Rng;

    use super::super::*;
    use crate::catalog::{DEFAULT_GRAPH_ID, DEFAULT_SCHEMA_ID, TokenKind};
    use crate::storage::error::Error;
    use crate::test_support::{OWNER, lpg_test};
    use crate::tx::Isolation;
    use crate::tx::tests::{db, pause_gc, reopen, until_waiting};

    fn graph(tx: &mut Transaction) -> Graph {
        tx.graph(DEFAULT_GRAPH_ID).unwrap()
    }

    fn assert_intact(e: &Engine) {
        let mut p = e.check_integrity().unwrap();
        // These tests number property keys without naming them.
        p.retain(|m| !m.contains("has PropertyKey"));
        assert!(p.is_empty(), "{p:?}");
    }

    /// The statistics equal an exact recount of the latest committed state.
    fn assert_stats_exact(e: &Engine, what: &str) {
        let got = e.core().catalog.stats().exact();
        let want = recount(e.core(), &e.store()).unwrap();
        assert!(got == want, "{what}: statistics {got:?}, recount {want:?}");
    }

    fn labels(e: &Engine, n: usize) -> Vec<u64> {
        (0..n)
            .map(|i| e.token(TokenKind::Label, &format!("L{i}")).unwrap())
            .collect()
    }

    fn types(e: &Engine, n: usize) -> Vec<u64> {
        (0..n)
            .map(|i| e.token(TokenKind::EdgeType, &format!("T{i}")).unwrap())
            .collect()
    }

    /// FR-TYPE-003: a node whose labels and properties change in 50 commits
    /// keeps its identifier, also after a clean reopen and after a drop
    /// without close; the changes draw no identifier.
    #[test]
    fn a_node_changed_in_fifty_commits_keeps_its_identifier_also_after_reopen() {
        let (d, e) = db();
        let l = labels(&e, 3);
        let t = types(&e, 1);
        let key = e.token(TokenKind::PropertyKey, "p").unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let id = tx
            .create_node(&g, &[l[0]], &[(key, Value::Int(0))])
            .unwrap();
        let other = tx.create_node(&g, &[l[1]], &[]).unwrap();
        tx.create_edge(&g, id, other, t[0], &[]).unwrap();
        tx.commit().unwrap();
        let drawn = e.core().ids.current().next_element_id;
        let mut model: (BTreeSet<u64>, BTreeMap<u64, Value>) =
            ([l[0]].into(), [(key, Value::Int(0))].into());
        for i in 1..=50i64 {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = graph(&mut tx);
            let lab = l[i as usize % 3];
            match i % 5 {
                0 => {
                    tx.add_label(&g, id, lab).unwrap();
                    model.0.insert(lab);
                }
                1 => {
                    tx.remove_label(&g, id, lab).unwrap();
                    model.0.remove(&lab);
                }
                2 => {
                    tx.set_property(&g, id, key, Value::Int(i)).unwrap();
                    model.1.insert(key, Value::Int(i));
                }
                3 => {
                    tx.remove_property(&g, id, key).unwrap();
                    model.1.remove(&key);
                }
                _ => {
                    let props = [(key, Value::string(&format!("v{i}")))];
                    tx.set_node(&g, id, &[lab], &props).unwrap();
                    model = ([lab].into(), props.into_iter().collect());
                }
            }
            tx.commit().unwrap();
        }
        assert_eq!(e.core().ids.current().next_element_id, drawn);
        // An edge's properties change the same way.
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let edge = tx.expand(&g, id, OUT, None).unwrap()[0].edge;
        tx.set_edge(&g, edge, &[(key, Value::Bool(true))]).unwrap();
        tx.commit().unwrap();
        assert_eq!(e.core().ids.current().next_element_id, drawn);
        let check = |e: &Engine| {
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            let g = graph(&mut tx);
            let (ls, ps) = tx
                .node(&g, id)
                .unwrap()
                .expect("the node keeps its identifier");
            assert_eq!(ls, model.0.iter().copied().collect::<Vec<_>>());
            assert_eq!(ps, model.1.clone().into_iter().collect::<Vec<_>>());
            let out = tx.expand(&g, id, OUT, None).unwrap();
            assert_eq!(out.len(), 1);
            let r = tx.edge(&g, out[0].edge).unwrap().unwrap();
            assert_eq!(r.props, [(key, Value::Bool(true))]);
            tx.abort();
            assert_stats_exact(e, "fifty changes");
            assert_intact(e);
        };
        check(&e);
        e.close().unwrap();
        let e = reopen(d.path());
        check(&e);
        drop(e);
        check(&reopen(d.path()));
    }

    /// Creates `n` elements in transactions of 500, nodes and edges in
    /// turn, and returns their identifiers.
    fn create_many(e: &Engine, n: usize) -> Vec<u64> {
        let ty = types(e, 1)[0];
        let mut ids = Vec::with_capacity(n);
        while ids.len() < n {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = graph(&mut tx);
            let mut prev = None;
            for _ in 0..250 {
                if ids.len() >= n {
                    break;
                }
                let node = tx.create_node(&g, &[], &[]).unwrap();
                ids.push(node);
                if let Some(p) = prev
                    && ids.len() < n
                {
                    ids.push(tx.create_edge(&g, p, node, ty, &[]).unwrap());
                }
                prev = Some(node);
            }
            tx.commit().unwrap();
        }
        ids
    }

    /// BR-TYPE-001, TS-07: after a node (and its edge) is deleted, the
    /// 10 000 elements created next, then 10 000 more after a crash (a drop
    /// without close) and reopen, never take an identifier that any
    /// element had, nor one another's; an identifier an aborted
    /// transaction drew is skipped.
    #[test]
    fn no_identifier_is_reused_after_a_delete_and_ten_thousand_creations_across_a_crash() {
        let (d, e) = db();
        let t = types(&e, 1);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let a = tx.create_node(&g, &[], &[]).unwrap();
        let b = tx.create_node(&g, &[], &[]).unwrap();
        let edge = tx.create_edge(&g, a, b, t[0], &[]).unwrap();
        tx.commit().unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        assert!(tx.delete_node(&g, a, true).unwrap());
        tx.commit().unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let aborted = tx.create_node(&g, &[], &[]).unwrap();
        tx.abort();
        let mut seen: HashSet<u64> = [a, b, edge, aborted].into();
        let ids = create_many(&e, 10_000);
        assert_eq!(ids.len(), 10_000);
        for id in ids {
            assert!(seen.insert(id), "identifier {id} reused");
        }
        drop(e);
        let e = reopen(d.path());
        assert!(e.core().ids.current().next_element_id > *seen.iter().max().unwrap());
        for id in create_many(&e, 10_000) {
            assert!(seen.insert(id), "after the crash: identifier {id} reused");
        }
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let g = graph(&mut tx);
        assert!(tx.node(&g, a).unwrap().is_none());
        assert!(tx.edge(&g, edge).unwrap().is_none());
        tx.abort();
        assert_intact(&e);
    }

    /// FR-STO-003: 16 threads creating disjoint nodes and edges in their
    /// own serializable transactions all commit, and every write is
    /// present after a reopen; the statistics stay exact.
    #[test]
    fn sixteen_threads_creating_disjoint_nodes_and_edges_all_commit_and_survive_reopen() {
        const THREADS: usize = 16;
        const TXS: usize = 25;
        let (d, e) = db();
        let l = labels(&e, THREADS);
        let t = types(&e, 2);
        let made: Vec<Vec<(u64, u64, u64)>> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..THREADS)
                .map(|i| {
                    let (e, l, t) = (&e, &l, &t);
                    s.spawn(move || {
                        let mut out = Vec::new();
                        let mut prev: Option<u64> = None;
                        for _ in 0..TXS {
                            let mut tx = e.begin(Isolation::Serializable).unwrap();
                            let g = graph(&mut tx);
                            let a = tx.create_node(&g, &[l[i]], &[]).unwrap();
                            let b = tx.create_node(&g, &[], &[]).unwrap();
                            let ab = tx.create_edge(&g, a, b, t[0], &[]).unwrap();
                            if let Some(p) = prev {
                                tx.create_edge(&g, p, a, t[1], &[]).unwrap();
                            }
                            tx.commit().expect("disjoint writers all commit");
                            out.push((a, b, ab));
                            prev = Some(b);
                        }
                        out
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_stats_exact(&e, "after the writers");
        e.close().unwrap();
        let e = reopen(d.path());
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let g = graph(&mut tx);
        for (i, writes) in made.iter().enumerate() {
            for (k, &(a, b, ab)) in writes.iter().enumerate() {
                assert_eq!(tx.node(&g, a).unwrap().unwrap().0, [l[i]]);
                assert!(tx.node(&g, b).unwrap().is_some());
                let r = tx.edge(&g, ab).unwrap().unwrap();
                assert_eq!((r.src, r.dst, r.ty), (a, b, t[0]));
                let out = tx.expand(&g, a, OUT, Some(t[0])).unwrap();
                assert_eq!(out.len(), 1);
                assert_eq!((out[0].nbr, out[0].edge), (b, ab));
                let into = tx.expand(&g, a, IN, Some(t[1])).unwrap();
                assert_eq!(into.len(), usize::from(k > 0));
            }
        }
        tx.abort();
        let n = e.core().catalog.stats().counts().clone();
        for &label in &l {
            let key = crate::catalog::stats::StatKey::Nodes {
                graph: DEFAULT_GRAPH_ID,
                label,
            };
            assert_eq!(n.get(&key), Some(&(TXS as u64)));
        }
        assert_stats_exact(&e, "after the reopen");
        assert_intact(&e);
    }

    /// rmp #501: a transaction that reads the nodes of a graph in the order of
    /// their identifiers, with the edges of each in both directions, answers
    /// as transactions of one read each, which keep no leaf, and makes about
    /// one page request per read, not one per level: a node record and a
    /// prefix of adjacency entries are read from the leaf of the last one.
    #[test]
    fn reads_of_neighbouring_elements_stay_in_the_leaf_of_the_last_one() {
        const N: usize = 3_000;
        let (_d, e) = db();
        pause_gc(&e);
        let l = labels(&e, 1);
        let t = types(&e, 1);
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let g = graph(&mut tx);
        let nodes: Vec<u64> = (0..N)
            .map(|i| {
                let p = [(1, Value::Int(i as i64)), (2, Value::String("text".into()))];
                tx.create_node(&g, &l, &p).unwrap()
            })
            .collect();
        for i in 0..N {
            for d in [1, 7] {
                tx.create_edge(&g, nodes[i], nodes[(i + d) % N], t[0], &[])
                    .unwrap();
            }
        }
        tx.commit().unwrap();
        let read = |tx: &mut Transaction, id: u64, what: usize| match what {
            0 => format!("{:?}", tx.node(&g, id).unwrap().expect("a node")),
            w => {
                let r = tx.expand(&g, id, [OUT, IN][w - 1], Some(t[0])).unwrap();
                assert_eq!(r.len(), 2);
                format!("{r:?}")
            }
        };
        let requests = |f: &mut dyn FnMut()| {
            let before = e.pool().fetches();
            f();
            e.pool().fetches() - before
        };
        for what in 0..3 {
            let mut alone = Vec::new();
            let apart = requests(&mut || {
                for &id in &nodes {
                    let mut tx = e.begin(Isolation::Snapshot).unwrap();
                    alone.push(read(&mut tx, id, what));
                    tx.abort();
                }
            });
            let mut same = Vec::new();
            let together = requests(&mut || {
                let mut tx = e.begin(Isolation::Snapshot).unwrap();
                for &id in &nodes {
                    same.push(read(&mut tx, id, what));
                }
                tx.abort();
            });
            assert!(alone == same, "read {what}");
            let n = N as u64;
            assert!(apart >= 2 * n, "read {what}: {apart} requests, a flat tree");
            assert!(together < n + n / 4, "read {what}: {together} of {apart}");
        }
    }

    /// FR-CAT-004: a transaction that creates a graph and inserts nodes
    /// and edges into it, then aborts, leaves neither the graph nor its
    /// trees nor any statistic; committed, the same transaction leaves all
    /// of them.
    #[test]
    fn an_aborted_graph_creation_with_nodes_leaves_neither() {
        let (_d, e) = db();
        let l = labels(&e, 1);
        let t = types(&e, 1);
        let directory = |e: &Engine| {
            let mut n = 0;
            e.store()
                .scan_prefix(crate::storage::btree::DIRECTORY, b"", |_, _| {
                    n += 1;
                    true
                })
                .unwrap();
            n
        };
        let trees = directory(&e);
        for commit in [false, true] {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let id = tx
                .create_graph(DEFAULT_SCHEMA_ID, "g", OWNER, None)
                .unwrap();
            let g = tx.graph(id).unwrap();
            assert!(g.nodes.is_pending() && g.adj.is_pending());
            let a = tx.create_node(&g, &l, &[]).unwrap();
            let b = tx.create_node(&g, &l, &[]).unwrap();
            let ab = tx.create_edge(&g, a, b, t[0], &[]).unwrap();
            assert_eq!(tx.expand(&g, a, OUT, None).unwrap()[0].edge, ab);
            assert_eq!(tx.node(&g, a).unwrap().unwrap().0, l);
            if commit {
                tx.commit().unwrap();
            } else {
                tx.abort();
            }
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            let found = tx.lookup(DEFAULT_SCHEMA_ID, "g").unwrap();
            assert_eq!(found.is_some(), commit);
            if commit {
                let g = tx.graph(id).unwrap();
                assert!(!g.nodes.is_pending());
                assert_eq!(tx.edge(&g, ab).unwrap().unwrap().src, a);
                // Its node, edge, adjacency and degree trees and the trees
                // of its two default lookup indexes (TS-18).
                assert_eq!(directory(&e), trees + 6);
            } else {
                assert!(matches!(tx.graph(id), Err(Error::NotFound(_))));
                assert_eq!(directory(&e), trees, "an aborted graph left a tree");
            }
            tx.abort();
            let has_stats = e
                .core()
                .catalog
                .stats()
                .counts()
                .keys()
                .any(|k| k.graph() == id);
            assert_eq!(has_stats, commit);
            assert_stats_exact(&e, "graph creation");
            assert_intact(&e);
        }
    }

    /// The live edges: their ends, their type and whether they are directed.
    type Edges = BTreeMap<u64, (u64, u64, u64, bool)>;

    /// Every direction of an adjacency entry.
    const DIRS: [u8; 3] = [OUT, IN, UND];

    /// The adjacency entries the model `m` gives `node` in `dir`, of type
    /// `ty` or every type, in key order.
    fn model_expand(m: &Edges, node: u64, dir: u8, ty: Option<u64>) -> Vec<Adj> {
        let mut v: Vec<Adj> = m
            .iter()
            .flat_map(|(&edge, &(src, dst, t, directed))| {
                let ends = match (dir, directed) {
                    (OUT, true) => vec![(src, dst)],
                    (IN, true) => vec![(dst, src)],
                    // One entry of a self-loop, one at each end of another.
                    (UND, false) if src == dst => vec![(src, dst)],
                    (UND, false) => vec![(src, dst), (dst, src)],
                    _ => vec![],
                };
                ends.into_iter().filter_map(move |(at, nbr)| {
                    (at == node && ty.is_none_or(|x| x == t)).then_some(Adj {
                        node,
                        dir,
                        ty: t,
                        nbr,
                        edge,
                    })
                })
            })
            .collect();
        v.sort();
        v
    }

    /// Creates the edge `(a, b, ty, directed)`.
    fn try_add(
        tx: &mut Transaction,
        g: &Graph,
        (a, b, ty, directed): (u64, u64, u64, bool),
    ) -> Result<u64> {
        if directed {
            tx.create_edge(g, a, b, ty, &[])
        } else {
            tx.create_undirected_edge(g, a, b, ty, &[])
        }
    }

    /// [`try_add`], which succeeds.
    fn add(tx: &mut Transaction, g: &Graph, edge: (u64, u64, u64, bool)) -> u64 {
        try_add(tx, g, edge).unwrap()
    }

    /// Commits `rounds` random transactions on the nodes `nodes`: each
    /// creates edges of the types `t` (self-loops included, two of five
    /// undirected) and deletes live ones, as the model `m` follows.
    fn churn(
        e: &Engine,
        rng: &mut ChaCha8Rng,
        nodes: &[u64],
        t: &[u64],
        m: &mut Edges,
        rounds: usize,
    ) {
        for _ in 0..rounds {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = graph(&mut tx);
            for _ in 0..rng.random_range(1..12) {
                if !m.is_empty() && rng.random_range(0..3) == 0 {
                    let k = *m.keys().nth(rng.random_range(0..m.len())).unwrap();
                    assert!(tx.delete_edge(&g, k).unwrap());
                    m.remove(&k);
                } else {
                    let (a, b) = (
                        nodes[rng.random_range(0..nodes.len())],
                        nodes[rng.random_range(0..nodes.len())],
                    );
                    let ty = t[rng.random_range(0..t.len())];
                    let directed = rng.random_range(0..5) > 1;
                    let id = add(&mut tx, &g, (a, b, ty, directed));
                    m.insert(id, (a, b, ty, directed));
                }
            }
            tx.commit().unwrap();
        }
    }

    lpg_test! {
        /// TS-06 Expansion: an expansion at a snapshot returns exactly the live
        /// edges of that node, direction and type at that snapshot, while
        /// later commits create and delete edges; the transaction's own
        /// changes are merged in; a new snapshot sees the later state.
        fn an_expansion_at_a_snapshot_returns_exactly_the_live_edges_of_its_direction_and_type(ctx) {
            let seed = ctx.seed_text();
            let mut rng = ctx.stream("workload");
            let (_d, e) = db();
            let t = types(&e, 3);
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = graph(&mut tx);
            let nodes: Vec<u64> = (0..20)
                .map(|_| tx.create_node(&g, &[], &[]).unwrap())
                .collect();
            tx.commit().unwrap();
            let mut m = Edges::new();
            // The precondition of each round below: more than 50 of its
            // expansions return edges. A round's own churn may delete live
            // edges, so the workload grows until the round has them
            // (rmp #403: 46 for seed 4DC165D5EF297C9C after 30 rounds).
            let nonempty_of = |m: &Edges| {
                let mut n = 0;
                for &node in &nodes {
                    for dir in DIRS {
                        for ty in [None, Some(t[0]), Some(t[1]), Some(t[2])] {
                            n += usize::from(!model_expand(m, node, dir, ty).is_empty());
                        }
                    }
                }
                n
            };
            churn(&e, &mut rng, &nodes, &t, &mut m, 30);
            for iso in [Isolation::Snapshot, Isolation::Serializable] {
                while nonempty_of(&m) <= 50 {
                    churn(&e, &mut rng, &nodes, &t, &mut m, 1);
                }
                let mut s = e.begin(iso).unwrap();
                let at_s = m.clone();
                // An edge that the later commits leave alone, for the
                // transaction's own delete below: they may delete every
                // other one (rmp #403: seed 5EED1001DC).
                let (y, kept) = m.pop_first().unwrap();
                churn(&e, &mut rng, &nodes, &t, &mut m, 20);
                m.insert(y, kept);
                assert!(at_s != m, "precondition: later commits changed the edges");
                let g = graph(&mut s);
                let mut nonempty = 0;
                for &n in &nodes {
                    for dir in DIRS {
                        for ty in [None, Some(t[0]), Some(t[1]), Some(t[2])] {
                            let got = s.expand(&g, n, dir, ty).unwrap();
                            assert_eq!(got, model_expand(&at_s, n, dir, ty), "seed {seed}");
                            nonempty += usize::from(!got.is_empty());
                        }
                    }
                }
                assert!(nonempty > 50, "{nonempty} non-empty expansions");
                // Its own changes.
                let mut own = at_s.clone();
                for directed in [true, false] {
                    let e = (nodes[0], nodes[1], t[0], directed);
                    own.insert(add(&mut s, &g, e), e);
                }
                // `y` is live at the snapshot and still live now: deleting it
                // meets no later change.
                assert!(s.delete_edge(&g, y).unwrap());
                own.remove(&y);
                for &n in &nodes[..4] {
                    for dir in DIRS {
                        assert_eq!(
                            s.expand(&g, n, dir, None).unwrap(),
                            model_expand(&own, n, dir, None)
                        );
                    }
                }
                s.abort();
                let mut now = e.begin(Isolation::Snapshot).unwrap();
                let g = graph(&mut now);
                for &n in &nodes {
                    for dir in DIRS {
                        assert_eq!(
                            now.expand(&g, n, dir, None).unwrap(),
                            model_expand(&m, n, dir, None)
                        );
                    }
                }
                now.abort();
            }
            assert_stats_exact(&e, "churn");
            assert_intact(&e);
        }
    }

    /// The entries of `node` in `dir` towards `nbr`, of every type, read by
    /// [`Transaction::expand_into_any_type_chunk`] in chunks of `limit`.
    fn into_any(
        tx: &mut Transaction,
        g: &Graph,
        node: u64,
        dir: u8,
        nbr: u64,
        limit: usize,
    ) -> Vec<Adj> {
        let mut out = Vec::new();
        let mut from = None;
        loop {
            let before = out.len();
            from = tx
                .expand_into_any_type_chunk(g, node, dir, nbr, from.as_deref(), limit, &mut out)
                .unwrap();
            assert!(out.len() - before <= limit, "a chunk of at most {limit}");
            if from.is_none() {
                return out;
            }
        }
    }

    lpg_test! {
        /// rmp #154: the untyped `Expand(Into)` lookup, a skip scan of the
        /// type component, returns exactly the entries of a full expansion
        /// filtered by the neighbour, for both directions of nodes that have
        /// entries in both (self-loops included), before and after edge
        /// deletions, with chunk boundaries
        /// inside and across types: random chunk sizes from 1, and a node
        /// with more than [`ADJ_CHUNK`] parallel edges of one type to one
        /// neighbour read in chunks of [`ADJ_CHUNK`]. It merges the
        /// transaction's own changes. Over edges never deleted it reads at
        /// most one entry per type of the node in that direction plus the
        /// matching entries.
        fn an_untyped_into_lookup_returns_the_filtered_full_expansion_and_reads_types_plus_matches(ctx) {
            let seed = ctx.seed_text();
            let mut rng = ctx.stream("workload");
            let (_d, e) = db();
            let t = types(&e, 4);
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = graph(&mut tx);
            let nodes: Vec<u64> = (0..12)
                .map(|_| tx.create_node(&g, &[], &[]).unwrap())
                .collect();
            // The heavy pair: more than one chunk of one type between
            // nodes[0] and nodes[1], and a few of the other types; then
            // random edges, self-loops included.
            let mut m = Edges::new();
            let heavy = ADJ_CHUNK + rng.random_range(1..200);
            for i in 0..heavy + 30 {
                let ty = if i < heavy { t[1] } else { t[rng.random_range(0..t.len())] };
                let id = tx.create_edge(&g, nodes[0], nodes[1], ty, &[]).unwrap();
                m.insert(id, (nodes[0], nodes[1], ty, true));
            }
            for _ in 0..rng.random_range(100..200) {
                let a = nodes[rng.random_range(0..nodes.len())];
                let b = nodes[rng.random_range(0..nodes.len())];
                let ty = t[rng.random_range(0..t.len())];
                let e = (a, b, ty, rng.random());
                m.insert(add(&mut tx, &g, e), e);
            }
            tx.commit().unwrap();
            let check = |tx: &mut Transaction, m: &Edges, rng: &mut ChaCha8Rng, count: bool| {
                let g = graph(tx);
                // The first use of the adjacency tree reads its directory
                // entry (TS-15), one entry that no lookup below must count.
                into_any(tx, &g, nodes[0], OUT, nodes[0], ADJ_CHUNK);
                let mut nonempty = 0;
                for &n in &nodes {
                    for dir in DIRS {
                        let all = model_expand(m, n, dir, None);
                        let types_here: BTreeSet<u64> = all.iter().map(|a| a.ty).collect();
                        for &nbr in &nodes {
                            let want: Vec<Adj> = all.iter().copied().filter(|a| a.nbr == nbr).collect();
                            let limit = if rng.random_range(0..3) == 0 {
                                ADJ_CHUNK
                            } else {
                                rng.random_range(1..6)
                            };
                            let read0 = tx.entries_read;
                            let got = into_any(tx, &g, n, dir, nbr, limit);
                            assert_eq!(got, want, "seed {seed}: node {n} dir {dir} nbr {nbr} limit {limit}");
                            if count {
                                let read = tx.entries_read - read0;
                                assert!(
                                    read <= (types_here.len() + want.len()) as u64,
                                    "seed {seed}: node {n} dir {dir} nbr {nbr} limit {limit}: {read} entries for {} types and {} matches",
                                    types_here.len(),
                                    want.len()
                                );
                            }
                            nonempty += usize::from(!got.is_empty());
                        }
                    }
                }
                assert!(nonempty > 20, "seed {seed}: {nonempty} non-empty lookups");
            };
            // The committed state with no deleted entry, which a scan passes
            // and counts (`SnapshotRule::pick`): entries counted.
            let mut s = e.begin(Isolation::Serializable).unwrap();
            check(&mut s, &m, &mut rng, true);
            let g = graph(&mut s);
            let heavy_got = into_any(&mut s, &g, nodes[0], OUT, nodes[1], ADJ_CHUNK);
            assert!(heavy_got.len() > ADJ_CHUNK, "the heavy pair spans chunks");
            let heavy_in = into_any(&mut s, &g, nodes[1], IN, nodes[0], 1);
            assert_eq!(heavy_in.len(), heavy_got.len());
            s.abort();
            // After deletions, and with the transaction's own changes.
            churn(&e, &mut rng, &nodes, &t, &mut m, 40);
            let mut s = e.begin(Isolation::Serializable).unwrap();
            check(&mut s, &m, &mut rng, false);
            let g = graph(&mut s);
            // Its own changes merged: new edges, one deleted edge.
            let mut own = m.clone();
            for _ in 0..10 {
                let a = nodes[rng.random_range(0..nodes.len())];
                let b = nodes[rng.random_range(0..nodes.len())];
                let ty = t[rng.random_range(0..t.len())];
                let e = (a, b, ty, rng.random());
                own.insert(add(&mut s, &g, e), e);
            }
            let y = *own.keys().next().unwrap();
            assert!(s.delete_edge(&g, y).unwrap());
            own.remove(&y);
            check(&mut s, &own, &mut rng, false);
            s.abort();
            assert_intact(&e);
        }
    }

    /// rmp #577: the bytes of an edge record and of an adjacency key. Those of a
    /// directed edge are of format version 4; an undirected one differs by bit
    /// 63 of the type, the order of its ends and the direction 2.
    #[test]
    fn the_bytes_of_edges_are_pinned() {
        let be = |xs: [u64; 3]| xs.map(u64::to_be_bytes).concat();
        // No label, no property.
        let record = |ends: [u64; 3]| [be(ends), vec![0]].concat();
        let of = |e: EdgeEnds| encode_edge_of(&e, &[]).unwrap();
        assert_eq!(of(EdgeEnds::directed(9, 4, 7)), record([9, 4, 7]));
        assert_eq!(
            of(EdgeEnds::undirected(9, 4, 7)),
            record([4, 9, 7 | 1 << 63])
        );
        let key = |node: u64, dir: u8, nbr: u64| {
            [&node.to_be_bytes()[..], &[dir], &be([7, nbr, 5])].concat()
        };
        let keys =
            |e: EdgeEnds| -> Vec<Vec<u8>> { e.entries(5).map(|a| adj_key(a).to_vec()).collect() };
        assert_eq!(
            keys(EdgeEnds::directed(9, 4, 7)),
            [key(9, 0, 4), key(4, 1, 9)]
        );
        assert_eq!(
            keys(EdgeEnds::undirected(9, 4, 7)),
            [key(4, 2, 9), key(9, 2, 4)]
        );
        assert_eq!(
            keys(EdgeEnds::directed(4, 4, 7)),
            [key(4, 0, 4), key(4, 1, 4)]
        );
        assert_eq!(keys(EdgeEnds::undirected(4, 4, 7)), [key(4, 2, 4)]);
    }

    /// rmp #577: an undirected edge keeps its ends in ascending order, whatever
    /// the order it is written in, its mark after a property change, and is
    /// found from each end by one entry of direction `UND` and by no other; a
    /// self-loop has one entry. A crash and a clean reopen change nothing, and
    /// a detached delete of either end removes the edge from the other.
    #[test]
    fn an_undirected_edge_has_one_entry_at_each_end_across_a_crash() {
        let (d, e) = db();
        let l = labels(&e, 1);
        let t = types(&e, 1);
        let key = e.token(TokenKind::PropertyKey, "p").unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let [a, b, c] = [(); 3].map(|()| tx.create_node(&g, &[l[0]], &[]).unwrap());
        let ab = tx.create_undirected_edge(&g, b, a, t[0], &[]).unwrap();
        let bc = tx.create_undirected_edge(&g, b, c, t[0], &[]).unwrap();
        let bb = tx.create_undirected_edge(&g, b, b, t[0], &[]).unwrap();
        let directed = tx.create_edge(&g, b, a, t[0], &[]).unwrap();
        tx.commit().unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        for id in [ab, directed] {
            tx.set_edge(&g, id, &[(key, Value::Int(1))]).unwrap();
        }
        tx.commit().unwrap();
        let check = |e: &Engine| {
            let mut tx = e.begin(Isolation::Snapshot).unwrap();
            let g = graph(&mut tx);
            for (id, ends) in [
                (ab, EdgeEnds::undirected(a, b, t[0])),
                (bc, EdgeEnds::undirected(b, c, t[0])),
                (bb, EdgeEnds::undirected(b, b, t[0])),
                (directed, EdgeEnds::directed(b, a, t[0])),
            ] {
                let r = tx.edge(&g, id).unwrap().unwrap();
                assert_eq!((r.src, r.dst), (ends.src, ends.dst));
                assert_eq!(r.directed, id == directed);
                assert_eq!(r.props.is_empty(), id == bc || id == bb);
            }
            let mut of = |n: u64, dir: u8| -> Vec<(u64, u64)> {
                let found = tx.expand(&g, n, dir, None).unwrap();
                found.iter().map(|x| (x.nbr, x.edge)).collect()
            };
            assert_eq!(of(a, UND), [(b, ab)]);
            assert_eq!(of(b, UND), [(a, ab), (b, bb), (c, bc)]);
            assert_eq!(of(c, UND), [(b, bc)]);
            assert_eq!(
                (of(b, OUT), of(a, IN)),
                (vec![(a, directed)], vec![(b, directed)])
            );
            assert!(of(a, OUT).is_empty() && of(b, IN).is_empty() && of(c, IN).is_empty());
            tx.abort();
            assert_stats_exact(e, "undirected edges");
            assert_intact(e);
        };
        check(&e);
        drop(e);
        let e = reopen(d.path());
        assert!(e.recovered().stats_records > 0, "precondition: replayed");
        check(&e);
        e.close().unwrap();
        let e = reopen(d.path());
        check(&e);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        // Its only edge is undirected.
        assert!(matches!(
            tx.delete_node(&g, c, false),
            Err(Error::EdgesStillExist)
        ));
        tx.abort();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        assert!(tx.delete_node(&g, b, true).unwrap());
        assert!(tx.expand(&g, a, UND, None).unwrap().is_empty());
        assert!(tx.expand(&g, c, UND, None).unwrap().is_empty());
        tx.commit().unwrap();
        assert_stats_exact(&e, "after the detached delete");
        assert_intact(&e);
    }

    /// TS-15 node existence, rmp #32: an edge created towards a node that a
    /// concurrent transaction deletes: the later of the two to lock waits
    /// for the earlier and then fails with 25N11, in either order, at both
    /// isolation levels, with and without detach; the integrity check then
    /// finds no edge to a missing node and no dangling adjacency entry.
    /// Without concurrency, a node with an edge is deleted only with
    /// detach (G1001 otherwise).
    #[test]
    fn an_edge_to_a_node_deleted_concurrently_fails_or_waits_and_leaves_no_dangling_entry() {
        for (iso, directed) in [
            (Isolation::Serializable, true),
            (Isolation::Snapshot, true),
            (Isolation::Serializable, false),
            (Isolation::Snapshot, false),
        ] {
            let dir = if directed { OUT } else { UND };
            for deleter_first in [true, false] {
                for detach in [false, true] {
                    let what = format!(
                        "{iso:?} directed {directed} deleter first {deleter_first} detach {detach}"
                    );
                    let (_d, e) = db();
                    let t = types(&e, 1)[0];
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    let g = graph(&mut tx);
                    let a = tx.create_node(&g, &[], &[]).unwrap();
                    let b = tx.create_node(&g, &[], &[]).unwrap();
                    tx.commit().unwrap();
                    let mut creator = e.begin(iso).unwrap();
                    let mut deleter = e.begin(iso).unwrap();
                    let r = std::thread::scope(|s| {
                        if deleter_first {
                            let g = graph(&mut deleter);
                            assert!(deleter.delete_node(&g, b, detach).unwrap());
                            let h = s.spawn(move || {
                                let g = graph(&mut creator);
                                try_add(&mut creator, &g, (a, b, t, directed))
                                    .and_then(|_| creator.commit().map(drop))
                            });
                            until_waiting(&e, 1);
                            deleter.commit().unwrap();
                            h.join().unwrap()
                        } else {
                            let g = graph(&mut creator);
                            add(&mut creator, &g, (a, b, t, directed));
                            let h = s.spawn(move || {
                                let g = graph(&mut deleter);
                                deleter
                                    .delete_node(&g, b, detach)
                                    .and_then(|_| deleter.commit().map(drop))
                            });
                            until_waiting(&e, 1);
                            creator.commit().unwrap();
                            h.join().unwrap()
                        }
                    });
                    assert!(matches!(r, Err(Error::Serialization)), "{what}: {r:?}");
                    let mut tx = e.begin(Isolation::Snapshot).unwrap();
                    let g = graph(&mut tx);
                    let node = tx.node(&g, b).unwrap();
                    let edges = tx.expand(&g, a, dir, None).unwrap();
                    assert_eq!(node.is_some(), !deleter_first, "{what}");
                    assert_eq!(edges.len(), usize::from(!deleter_first), "{what}");
                    tx.abort();
                    assert_intact(&e);
                    assert_stats_exact(&e, &what);
                    if !deleter_first {
                        // No concurrency: G1001 without detach, else the
                        // edge goes with the node.
                        let mut tx = e.begin(iso).unwrap();
                        let g = graph(&mut tx);
                        let err = tx.delete_node(&g, b, false).unwrap_err();
                        assert!(matches!(err, Error::EdgesStillExist), "{what}: {err:?}");
                        assert!(tx.delete_node(&g, b, true).unwrap());
                        tx.commit().unwrap();
                        let mut tx = e.begin(Isolation::Snapshot).unwrap();
                        let g = graph(&mut tx);
                        assert!(tx.expand(&g, a, dir, None).unwrap().is_empty());
                        tx.abort();
                        assert_intact(&e);
                    }
                }
            }
        }
    }

    /// TS-15, TS-17 Label changes: a label added to a node while a
    /// concurrent transaction creates an edge at it fails neither, at both
    /// isolation levels and in both commit orders (the edge creator holds
    /// only existence S and records no read of the node), and the edge
    /// statistics count the edge with the node's label exactly once.
    #[test]
    fn a_label_change_and_a_concurrent_edge_at_its_node_both_commit_with_exact_statistics() {
        for (iso, directed) in [
            (Isolation::Serializable, true),
            (Isolation::Snapshot, true),
            (Isolation::Serializable, false),
            (Isolation::Snapshot, false),
        ] {
            for labeller_first in [true, false] {
                let (_d, e) = db();
                let l = labels(&e, 1);
                let t = types(&e, 1);
                let mut tx = e.begin(Isolation::Serializable).unwrap();
                let g = graph(&mut tx);
                let a = tx.create_node(&g, &[], &[]).unwrap();
                let hub = tx.create_node(&g, &[], &[]).unwrap();
                add(&mut tx, &g, (a, hub, t[0], directed));
                tx.commit().unwrap();
                let mut labeller = e.begin(iso).unwrap();
                let mut creator = e.begin(iso).unwrap();
                let g1 = graph(&mut labeller);
                labeller.add_label(&g1, hub, l[0]).unwrap();
                let g2 = graph(&mut creator);
                add(&mut creator, &g2, (a, hub, t[0], directed));
                if labeller_first {
                    labeller.commit().unwrap();
                    creator.commit().unwrap();
                } else {
                    creator.commit().unwrap();
                    labeller.commit().unwrap();
                }
                let key = crate::catalog::stats::StatKey::Edges {
                    graph: DEFAULT_GRAPH_ID,
                    label: l[0],
                    ty: t[0],
                    dir: if directed { IN } else { UND },
                };
                assert_eq!(e.core().catalog.stats().counts().get(&key), Some(&2));
                assert_stats_exact(&e, &format!("{iso:?} labeller first {labeller_first}"));
                assert_intact(&e);
            }
        }
    }

    /// rmp #577: two serializable transactions that each find no undirected edge
    /// at their node and then make the one between the two nodes: whichever end
    /// each of them reads and writes from, the later to commit fails, so there
    /// is never a second edge. Snapshot isolation lets both commit.
    #[test]
    fn undirected_edges_made_from_both_ends_are_serializable() {
        for iso in [Isolation::Serializable, Isolation::Snapshot] {
            for same_end in [false, true] {
                let (_d, e) = db();
                let t = types(&e, 1)[0];
                let mut tx = e.begin(Isolation::Serializable).unwrap();
                let g = graph(&mut tx);
                let [a, b] = [(); 2].map(|()| tx.create_node(&g, &[], &[]).unwrap());
                tx.commit().unwrap();
                let both = [(a, b), if same_end { (a, b) } else { (b, a) }].map(|(from, to)| {
                    let mut tx = e.begin(iso).unwrap();
                    let g = graph(&mut tx);
                    assert!(tx.expand(&g, from, UND, None).unwrap().is_empty());
                    (tx, from, to)
                });
                let done = both.map(|(mut tx, from, to)| {
                    let g = graph(&mut tx);
                    try_add(&mut tx, &g, (from, to, t, false)).and_then(|_| tx.commit().map(drop))
                });
                let what = format!("{iso:?} same end {same_end}: {done:?}");
                assert!(done[0].is_ok(), "{what}");
                let alone = iso == Isolation::Serializable;
                assert_eq!(
                    matches!(done[1], Err(Error::Serialization)),
                    alone,
                    "{what}"
                );
                let mut tx = e.begin(Isolation::Snapshot).unwrap();
                let g = graph(&mut tx);
                for n in [a, b] {
                    let found = tx.expand(&g, n, UND, None).unwrap().len();
                    assert_eq!(found, if alone { 1 } else { 2 }, "{what}");
                }
                tx.abort();
                assert_intact(&e);
                assert_stats_exact(&e, &what);
            }
        }
    }

    /// TS-12, rmp #32: the integrity check reports an adjacency entry
    /// without an edge, an edge with a missing adjacency entry and an edge
    /// whose endpoint is not a node, each injected below the graph API
    /// (each delete removed by a garbage-collection pass, since the check
    /// reads delete-stamped entries too), and nothing for an intact graph.
    #[test]
    fn the_integrity_check_reports_an_adjacency_entry_without_edge_and_an_edge_without_adjacency() {
        let (_d, e) = db();
        pause_gc(&e);
        let ty = types(&e, 1)[0];
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let a = tx.create_node(&g, &[], &[]).unwrap();
        let b = tx.create_node(&g, &[], &[]).unwrap();
        let ab = tx.create_edge(&g, a, b, ty, &[]).unwrap();
        tx.commit().unwrap();
        assert_intact(&e);
        let stray = adj_key(Adj {
            node: a,
            dir: OUT,
            ty,
            nbr: b,
            edge: 777_777,
        });
        let raw = |f: &dyn Fn(&mut Transaction, &Graph)| {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = graph(&mut tx);
            f(&mut tx, &g);
            tx.commit().unwrap();
            crate::tx::gc::pass(e.core()).unwrap();
        };
        let reported = |needle: &str| {
            let p = e.check_graphs().unwrap();
            assert!(p.iter().any(|x| x.contains(needle)), "{needle}: {p:?}");
        };
        raw(&|tx, g| tx.put(g.adj, &stray, &[]).unwrap());
        reported("belongs to no edge");
        raw(&|tx, g| assert!(tx.delete(g.adj, &stray).unwrap()));
        assert_intact(&e);
        let in_entry = adj_key(Adj {
            node: b,
            dir: IN,
            ty,
            nbr: a,
            edge: ab,
        });
        raw(&|tx, g| assert!(tx.delete(g.adj, &in_entry).unwrap()));
        reported(&format!("edge {ab} has no adjacency entry"));
        raw(&|tx, g| tx.put(g.adj, &in_entry, &[]).unwrap());
        assert_intact(&e);
        raw(&|tx, g| assert!(tx.delete(g.nodes, &element_key(b)).unwrap()));
        reported("which is not a node");
    }

    /// One random transaction of the statistics workload on graph `id`:
    /// nodes with random labels, edges of random types, labels added to
    /// and removed from nodes that have edges, property changes, edge
    /// deletions and detached node deletions; a third of them abort.
    /// Returns how many label changes hit a node with an edge.
    fn workload_tx(e: &Engine, rng: &mut ChaCha8Rng, id: u64, l: &[u64], t: &[u64]) -> usize {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(id).unwrap();
        let mut nodes = Vec::new();
        tx.scan_prefix(g.nodes, b"", |k, _| {
            nodes.push(u64::from_be_bytes(k.try_into().unwrap()));
            true
        })
        .unwrap();
        let mut label_changes = 0;
        for _ in 0..rng.random_range(1..10) {
            let pick =
                |rng: &mut ChaCha8Rng, nodes: &[u64]| nodes[rng.random_range(0..nodes.len())];
            match rng.random_range(0..10) {
                0..=2 => {
                    let ls: Vec<u64> = l
                        .iter()
                        .copied()
                        .filter(|_| rng.random_range(0..2) == 0)
                        .collect();
                    nodes.push(tx.create_node(&g, &ls, &[]).unwrap());
                }
                3..=5 if !nodes.is_empty() => {
                    let (a, b) = (pick(rng, &nodes), pick(rng, &nodes));
                    let ty = t[rng.random_range(0..t.len())];
                    add(&mut tx, &g, (a, b, ty, rng.random()));
                }
                6 if !nodes.is_empty() => {
                    let n = pick(rng, &nodes);
                    if DIRS
                        .iter()
                        .any(|&d| !tx.expand(&g, n, d, None).unwrap().is_empty())
                    {
                        label_changes += 1;
                    }
                    let lab = l[rng.random_range(0..l.len())];
                    if rng.random_range(0..2) == 0 {
                        tx.add_label(&g, n, lab).unwrap();
                    } else {
                        tx.remove_label(&g, n, lab).unwrap();
                    }
                }
                7 if !nodes.is_empty() => {
                    let n = pick(rng, &nodes);
                    let dir = DIRS[rng.random_range(0..3)];
                    if let Some(a) = tx.expand(&g, n, dir, None).unwrap().first() {
                        assert!(tx.delete_edge(&g, a.edge).unwrap());
                    }
                }
                8 if nodes.len() > 4 => {
                    let n = pick(rng, &nodes);
                    assert!(tx.delete_node(&g, n, true).unwrap());
                    nodes.retain(|x| *x != n);
                }
                _ if !nodes.is_empty() => {
                    let n = pick(rng, &nodes);
                    tx.set_property(&g, n, 0, Value::Int(rng.random())).unwrap();
                }
                _ => {}
            }
        }
        if rng.random_range(0..3) == 0 {
            tx.abort();
            0
        } else {
            tx.commit().unwrap();
            label_changes
        }
    }

    lpg_test! {
        /// TS-17 Statistics, TS-11, TS-13 step 7: the statistics equal a full
        /// recount after a seeded workload on two graphs (one then dropped),
        /// survive a clean reopen without a recount, and after a drop without
        /// close, whose statistics tree holds older counts, are rebuilt by open
        /// from the logged `STATS_DELTA` records, with no recount (rmp #83,
        /// counted), and equal a recount again. Distinct keys and update
        /// counters, which the background job changes in memory only, are
        /// compared as the commits left them: the job may have run before the
        /// crash.
        fn statistics_equal_a_recount_after_a_seeded_workload_a_clean_reopen_and_a_crash_reopen(ctx) {
            let seed = ctx.seed_text();
            let mut rng = ctx.stream("workload");
            let (d, e) = db();
            let l = labels(&e, 4);
            let t = types(&e, 3);
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let other = tx
                .create_graph(DEFAULT_SCHEMA_ID, "other", OWNER, None)
                .unwrap();
            tx.commit().unwrap();
            let mut label_changes = 0;
            for i in 0..150 {
                let id = if i % 3 == 0 { other } else { DEFAULT_GRAPH_ID };
                label_changes += workload_tx(&e, &mut rng, id, &l, &t);
            }
            assert!(
                label_changes > 10,
                "{label_changes} label changes at nodes with edges"
            );
            let counts = e.core().catalog.stats().counts().clone();
            for d in DIRS {
                assert!(
                    counts.keys().any(
                        |k| matches!(k, crate::catalog::stats::StatKey::Edges { dir, .. } if *dir == d)
                    ),
                    "precondition: edge statistics of direction {d}"
                );
            }
            assert!(counts.keys().any(|k| k.graph() == other));
            assert_stats_exact(&e, &format!("seed {seed}: workload"));
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            assert!(tx.drop_object(DEFAULT_SCHEMA_ID, "other").unwrap());
            tx.commit().unwrap();
            assert!(
                !e.core()
                    .catalog
                    .stats()
                    .counts()
                    .keys()
                    .any(|k| k.graph() == other)
            );
            assert_stats_exact(&e, &format!("seed {seed}: drop"));
            // A clean reopen loads them: the tree holds the last commit.
            // The collector's thread also runs the distinct-key job, which
            // resets update counters in memory (`index::refresh_distinct`);
            // paused, after any pass in flight, it changes no count between
            // this copy and the close (rmp #157).
            pause_gc(&e);
            let before = e.core().catalog.stats().counts().clone();
            e.close().unwrap();
            let e = reopen(d.path());
            {
                let st = e.core().catalog.stats();
                assert_eq!(*st.counts(), before);
                assert_eq!(
                    st.saved_ts(),
                    e.control().lock().unwrap().current().commit_ts,
                    "seed {seed}: a clean reopen needs no recount"
                );
            }
            // Saved by a checkpoint, then changed, then a crash.
            for _ in 0..20 {
                workload_tx(&e, &mut rng, DEFAULT_GRAPH_ID, &l, &t);
            }
            e.checkpoint().unwrap();
            let saved = e.core().catalog.stats().exact();
            let mut changed = false;
            for _ in 0..40 {
                workload_tx(&e, &mut rng, DEFAULT_GRAPH_ID, &l, &t);
                changed |= e.core().catalog.stats().exact() != saved;
            }
            assert!(changed, "precondition: the counts moved after the save");
            let final_counts = e.core().catalog.stats().exact();
            drop(e);
            let e = reopen(d.path());
            assert_eq!(
                e.core().recounts.load(std::sync::atomic::Ordering::Relaxed),
                0,
                "open recounted"
            );
            assert!(e.recovered().stats_records > 0, "precondition: replayed");
            // The tree held `saved`; the open's checkpoint saved the counts it
            // recovered (TS-11 Open, rmp #79).
            assert_ne!(saved, final_counts, "precondition: the counts moved");
            assert_eq!(
                crate::catalog::stats::load(e.core()).unwrap().exact(),
                final_counts,
                "the open's checkpoint saved the recovered counts"
            );
            assert_eq!(
                e.core().catalog.stats().exact(),
                final_counts,
                "seed {seed}"
            );
            assert_stats_exact(&e, &format!("seed {seed}: crash reopen"));
            assert_intact(&e);
        }
    }

    /// TS-11 Statistics first, rmp #32 audit B3: a checkpoint's
    /// statistics batch lies below the redo point it records. The durable
    /// WAL (read through the wrapped storage, which a `FaultStorage`
    /// changes only at `sync_data`) holds the batch's group, which writes
    /// the statistics tree, and no group at or after `CONTROL`'s redo
    /// point; the statistics tree then holds the counts and the last
    /// commit timestamp, and a checkpoint with nothing changed writes no
    /// WAL.
    #[test]
    fn a_checkpoints_statistics_batch_lies_below_its_redo_point() {
        use crate::storage::fault::{Call, FaultStorage};
        use crate::storage::wal::parse_segment_name;
        use crate::storage::wal::tests::DurableScan;
        let dir = crate::test_support::graph_dir();
        let fault = crate::sync::Arc::new(FaultStorage::new(Box::new(crate::storage::FsStorage)));
        fault.skip_device_sync();
        let e = Engine::create_tuned(
            dir.path(),
            fault.clone(),
            crate::tx::tests::CAP,
            OWNER,
            crate::sync::Arc::new(crate::obs::recording::RecordingSink::default()),
            crate::tx::tests::tuning(),
        )
        .unwrap();
        pause_gc(&e);
        let l = labels(&e, 1);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        tx.create_node(&g, &l, &[]).unwrap();
        let ts = tx.commit().unwrap().unwrap();
        let from = e.wal().durable_lsn();
        e.checkpoint().unwrap();
        let redo = e.control().lock().unwrap().current().redo_point;
        let stats_root = e
            .store()
            .tree(crate::catalog::STATS_TREE)
            .unwrap()
            .unwrap()
            .root();
        let mut scan = DurableScan::new(dir.path(), 1, from);
        scan.advance();
        let batch = scan
            .groups
            .iter()
            .find(|g| g.pages.contains(&stats_root))
            .expect("the statistics batch's group is durable");
        assert!(batch.start < redo, "{} {redo}", batch.start);
        let mut after = DurableScan::new(dir.path(), 1, redo);
        after.advance();
        assert!(
            after.groups.is_empty(),
            "a durable group at or after the redo point {redo}: {:?}",
            after.groups.iter().map(|g| g.start).collect::<Vec<_>>()
        );
        let st = crate::catalog::stats::load(e.core()).unwrap();
        assert_eq!(st.saved_ts(), ts);
        assert_eq!(st.counts(), e.core().catalog.stats().counts());
        // The label's node count, and the entries and distinct keys of the
        // default node-label lookup index (TS-18).
        assert_eq!(st.counts().len(), 3);
        // Nothing changed: the next checkpoint writes no WAL.
        let is_wal = |p: &std::path::Path| p.file_name().and_then(parse_segment_name).is_some();
        let from = fault.calls().len();
        e.checkpoint().unwrap();
        assert!(
            !fault.calls()[from..]
                .iter()
                .any(|c| matches!(c, Call::WriteAt { path, .. } if is_wal(path)))
        );
    }

    /// TS-12, rmp #32 audit B1: with no transaction running, the check
    /// compares the delete stamps of every edge record and its two
    /// adjacency entries. An edge deleted through the API is not reported;
    /// a record deleted in one commit and its entries in a later one, and
    /// one entry deleted alone, are, each injected below the graph API.
    #[test]
    fn the_integrity_check_compares_every_delete_stamp_of_an_edge_and_its_entries() {
        let (_d, e) = db();
        pause_gc(&e);
        let ty = types(&e, 1)[0];
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let a = tx.create_node(&g, &[], &[]).unwrap();
        let b = tx.create_node(&g, &[], &[]).unwrap();
        let [x, y, z] = [0; 3].map(|_| tx.create_edge(&g, a, b, ty, &[]).unwrap());
        tx.commit().unwrap();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        assert!(tx.delete_edge(&g, z).unwrap());
        tx.commit().unwrap();
        assert_intact(&e);
        let entry = |edge, dir| {
            let (node, nbr) = if dir == OUT { (a, b) } else { (b, a) };
            adj_key(Adj {
                node,
                dir,
                ty,
                nbr,
                edge,
            })
        };
        let raw = |keys: &[(bool, Vec<u8>)]| {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = graph(&mut tx);
            for (edge_tree, k) in keys {
                let t = if *edge_tree { g.edges } else { g.adj };
                assert!(tx.delete(t, k).unwrap());
            }
            tx.commit().unwrap().unwrap()
        };
        let reported = |needle: &str| {
            let p = e.check_graphs().unwrap();
            assert!(p.iter().any(|m| m.contains(needle)), "{needle}: {p:?}");
        };
        let t1 = raw(&[(true, element_key(x).to_vec())]);
        reported(&format!("edge {x} deleted at {t1}, its entry"));
        let t2 = raw(&[
            (false, entry(x, OUT).to_vec()),
            (false, entry(x, IN).to_vec()),
        ]);
        assert!(t2 > t1);
        reported(&format!(
            "edge {x} deleted at {t1}, its entry Adj {{ node: {a}, dir: 0"
        ));
        reported(&format!("at {t2}"));
        let t3 = raw(&[(false, entry(y, IN).to_vec())]);
        reported(&format!(
            "edge {y} deleted at 0, its entry Adj {{ node: {b}, dir: 1"
        ));
        reported(&format!("at {t3}"));
    }

    /// TS-12, rmp #32 audit N1: the check compares an edge with its
    /// endpoints by deletion time. A node record delete-stamped at t1 below
    /// the graph API while its edge is live is reported (a live edge needs
    /// a live endpoint); once the edge and its entries are deleted at
    /// t2 > t1, it is reported again (a deleted edge's endpoint was not
    /// deleted before it). The other endpoint is never reported.
    #[test]
    fn the_integrity_check_reports_an_edge_whose_endpoint_was_deleted_first() {
        let (_d, e) = db();
        pause_gc(&e);
        let ty = types(&e, 1)[0];
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let a = tx.create_node(&g, &[], &[]).unwrap();
        let b = tx.create_node(&g, &[], &[]).unwrap();
        let x = tx.create_edge(&g, a, b, ty, &[]).unwrap();
        tx.commit().unwrap();
        assert_intact(&e);
        let raw = |keys: &[(Tree, Vec<u8>)]| {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            for (t, k) in keys {
                assert!(tx.delete(*t, k).unwrap());
            }
            tx.commit().unwrap().unwrap()
        };
        let endpoint = |at: u64, n: u64| {
            let p = e.check_graphs().unwrap();
            let msg = |n| format!("edge {x} (deleted at {at}) has endpoint {n},");
            assert!(p.iter().any(|m| m.contains(&msg(n))), "{n}: {p:?}");
            assert!(!p.iter().any(|m| m.contains(&msg(b))), "{p:?}");
        };
        let t1 = raw(&[(g.nodes, element_key(a).to_vec())]);
        endpoint(0, a);
        let entry = |dir| {
            let (node, nbr) = if dir == OUT { (a, b) } else { (b, a) };
            adj_key(Adj {
                node,
                dir,
                ty,
                nbr,
                edge: x,
            })
            .to_vec()
        };
        let t2 = raw(&[
            (g.edges, element_key(x).to_vec()),
            (g.adj, entry(OUT)),
            (g.adj, entry(IN)),
        ]);
        assert!(t2 > t1);
        endpoint(t2, a);
    }

    /// TS-12, rmp #32 audit B1: the check runs under the commit latch, so
    /// no commit and no garbage-collection pass changes a tree while it
    /// reads them: while one thread creates and deletes edges, and the
    /// collector removes the deleted ones after each commit, every check
    /// reports nothing.
    #[test]
    fn the_integrity_check_reports_nothing_while_edges_change_and_are_collected() {
        use crate::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        let (_d, e) = db();
        let ty = types(&e, 1)[0];
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let nodes: Vec<u64> = (0..4)
            .map(|_| tx.create_node(&g, &[], &[]).unwrap())
            .collect();
        tx.commit().unwrap();
        let stop = AtomicBool::new(false);
        // Commits by the writer, each followed by a collector pass.
        let commits = AtomicU64::new(0);
        std::thread::scope(|s| {
            s.spawn(|| {
                let mut i = 0usize;
                while !stop.load(Ordering::SeqCst) {
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    let g = graph(&mut tx);
                    let (a, b) = (nodes[i % 4], nodes[(i / 4) % 4]);
                    let made: Vec<u64> = (0..4)
                        .map(|_| tx.create_edge(&g, a, b, ty, &[]).unwrap())
                        .collect();
                    tx.commit().unwrap();
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    let g = graph(&mut tx);
                    for x in made {
                        assert!(tx.delete_edge(&g, x).unwrap());
                    }
                    tx.commit().unwrap();
                    commits.fetch_add(2, Ordering::SeqCst);
                    i += 1;
                }
            });
            let mut checks = 0;
            while commits.load(Ordering::SeqCst) < 40 || checks < 20 {
                let p = e.check_graphs().unwrap();
                if !p.is_empty() {
                    stop.store(true, Ordering::SeqCst);
                    panic!("check {checks}: {p:?}");
                }
                checks += 1;
            }
            stop.store(true, Ordering::SeqCst);
        });
    }

    /// rmp #31 audit B7: a commit that takes a statistic below zero (the
    /// statistics made wrong below the API) does not panic under the
    /// commit latch, in this debug build too, and commits: the count is
    /// clamped to zero. The integrity check reports the drift while it
    /// lasts.
    #[test]
    fn a_statistic_taken_below_zero_is_clamped_and_the_drift_reported() {
        let (_d, e) = db();
        let l = labels(&e, 1);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let n = tx.create_node(&g, &l, &[]).unwrap();
        tx.commit().unwrap();
        e.core().catalog.stats().replace(BTreeMap::new());
        let p = e.check_graphs().unwrap();
        assert!(
            p.iter().any(|m| m.contains("is 0, a recount gives 1")),
            "{p:?}"
        );
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        assert!(tx.delete_node(&g, n, false).unwrap());
        tx.commit().expect("a count below zero fails nothing");
        assert!(!e.core().health.is_unusable());
        assert!(e.core().catalog.stats().exact().is_empty());
        assert_stats_exact(&e, "clamped");
        assert_intact(&e);
    }

    /// rmp #32 audit B8, TS-17 Tokens: a node's labels must be label
    /// tokens and an edge's type an edge-type token; any other identifier
    /// (another kind's token, or none) is refused with InvalidArgument,
    /// which writes nothing and leaves the transaction usable.
    #[test]
    fn graph_writes_refuse_label_and_edge_type_identifiers_that_are_not_such_tokens() {
        let (_d, e) = db();
        let l = labels(&e, 1)[0];
        let t = types(&e, 1)[0];
        let none = l.max(t) + 1000;
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        for bad in [t, none] {
            let r = tx.create_node(&g, &[l, bad], &[]);
            assert!(matches!(r, Err(Error::InvalidArgument(_))), "{bad}: {r:?}");
        }
        let n = tx.create_node(&g, &[l], &[]).unwrap();
        for bad in [l, none] {
            let r = tx.create_edge(&g, n, n, bad, &[]);
            assert!(matches!(r, Err(Error::InvalidArgument(_))), "{bad}: {r:?}");
            let r = tx.add_label(&g, n, if bad == l { t } else { bad });
            assert!(matches!(r, Err(Error::InvalidArgument(_))), "{bad}: {r:?}");
            let r = tx.set_node(&g, n, &[bad, t], &[]);
            assert!(matches!(r, Err(Error::InvalidArgument(_))), "{bad}: {r:?}");
        }
        tx.create_edge(&g, n, n, t, &[]).unwrap();
        tx.commit().unwrap();
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        let g = graph(&mut tx);
        let mut nodes = 0;
        tx.scan_prefix(g.nodes, b"", |_, _| {
            nodes += 1;
            true
        })
        .unwrap();
        assert_eq!(nodes, 1);
        assert_eq!(tx.node(&g, n).unwrap().unwrap().0, [l]);
        assert_eq!(tx.expand(&g, n, OUT, None).unwrap().len(), 1);
        tx.abort();
        assert_intact(&e);
    }

    /// rmp #32 audit B8 and N2, TS-08: the cross-tree check holds one
    /// entry at a time and reads pages through the buffer pool, within the
    /// memory cap. Under a 4 MiB cap, with every byte the pool gives up
    /// taken, so the pool keeps only its floor of 5 pages (1 % of the cap),
    /// the check covers a graph whose trees span more than 3 times as many
    /// pages, reserves nothing, and reports exactly the problem injected;
    /// with the memory back it reports the same. Its peak heap use on this
    /// thread, which the accountant does not see, grows by at most 10 %
    /// when the graph grows 4 times.
    #[test]
    fn the_graph_check_stays_within_the_memory_cap() {
        let (_d, e) = crate::tx::tests::db_with_cap(4 << 20);
        pause_gc(&e);
        // The graph check alone: the index check of the default lookup
        // indexes holds one leaf of the edge-type index, whose copy grows
        // with how full its leaves are, not with the graph (rmp #82).
        crate::test_support::drop_default_lookups(&e);
        let ty = types(&e, 1)[0];
        let mut nodes = Vec::new();
        // Grows the graph to `n` nodes and `8 * n` edges.
        let mut grow = |n: usize| {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = graph(&mut tx);
            let from = nodes.len();
            nodes.extend((from..n).map(|_| tx.create_node(&g, &[], &[]).unwrap()));
            for i in from * 8..n * 8 {
                tx.create_edge(&g, nodes[i % n], nodes[(i * 7 + 1) % n], ty, &[])
                    .unwrap();
            }
            tx.commit().unwrap();
            g
        };
        // The peak heap bytes of one check, with the pool at its floor.
        let peak = || {
            let mut hog = Vec::new();
            while let Ok(r) = e.pool().reserve(8192) {
                hog.push(r);
            }
            let held = e.core().accountant.used();
            let mut p = Vec::new();
            let info = allocation_counter::measure(|| p = e.check_graphs().unwrap());
            assert_eq!(
                e.core().accountant.used(),
                held,
                "the check reserved memory"
            );
            (info.bytes_max, p)
        };
        grow(125);
        let (small, _) = peak();
        let g = grow(500);
        let stray = adj_key(Adj {
            node: nodes[0],
            dir: OUT,
            ty,
            nbr: nodes[1],
            edge: 999_999,
        });
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        tx.put(g.adj, &stray, &[]).unwrap();
        tx.commit().unwrap();
        let report = e.store().check().unwrap();
        let used: u64 = report
            .trees
            .iter()
            .filter(|t| [g.nodes.id(), g.edges.id(), g.adj.id()].contains(&t.id))
            .map(|t| t.leaves + t.inner)
            .sum();
        let floor = (4u64 << 20) / 1000 * 10 / 8192;
        assert!(
            used > 3 * floor,
            "precondition: {used} pages, floor {floor}"
        );
        let (large, p) = peak();
        // Measured: equal peaks (120 009 bytes); an uncharged `Vec` of every
        // adjacency key raises them to 206 547 and 552 304.
        assert!(
            large <= small + small / 10,
            "peak heap {small} bytes at 1 000 edges, {large} at 4 000"
        );
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].contains("belongs to no edge"), "{p:?}");
        assert_eq!(e.check_graphs().unwrap(), p);
    }

    /// rmp #81 acceptance (TS-14 Cursors, design D9): a node delete reads
    /// and deletes the node's edges in chunks of 1 024, each chunk's
    /// cursor resuming after the last key of the one before. Without
    /// `detach`, it fails after its first chunk, with a peak heap within
    /// 64 KiB of that at degree 10³ (allocation counter). With `detach`,
    /// deleting a node of degree 10⁵ succeeds and leaves no edge, and its
    /// transient heap (its peak less what it keeps) is within the default
    /// write-set quota Q plus [`DELETE_SLACK`] (rmp #130: Q covers the
    /// write set and the key locks and write keys its first spill
    /// releases, and each is charged its measured heap); its peak heap is
    /// within the transaction's final charge, read set included, plus the
    /// old buffer of the read set's last list doubling and the same slack
    /// (rmp #136). The self-loops, two
    /// adjacency entries each, are installed by a bulk build (TS-26 step
    /// 3), without lookup-index entries, so the default lookup indexes are
    /// dropped first.
    #[test]
    fn deleting_a_node_of_degree_ten_to_the_fifth_streams_its_edges() {
        use crate::storage::btree::Keys;
        use crate::test_support::{Generated, install_generated};
        let (_d, e) = crate::tx::tests::db_with_cap(256 << 20);
        pause_gc(&e);
        crate::test_support::drop_default_lookups(&e);
        let t = types(&e, 1)[0];
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = graph(&mut tx);
        let few = tx.create_node(&g, &[], &[]).unwrap();
        let many = tx.create_node(&g, &[], &[]).unwrap();
        tx.commit().unwrap();
        const FEW: u64 = 1_000;
        const MANY: u64 = 100_000;
        let first = 1_000_000u64;
        // Edge `first + i` is a self-loop of `few` for i < FEW, of `many`
        // after.
        let hub = |i: u64| if i < FEW { few } else { many };
        let mut edges = Generated::new(FEW + MANY, |i, k, v| {
            k.extend_from_slice(&element_key(first + i));
            v.extend_from_slice(&encode_edge(hub(i), hub(i), t, &[]).unwrap());
        });
        // Per node, its OUT entries, then its IN entries.
        let mut adj = Generated::new(2 * (FEW + MANY), |j, k, _| {
            let (base, n) = if j < 2 * FEW {
                (0, FEW)
            } else {
                (2 * FEW, MANY)
            };
            let (dir, i) = if j - base < n {
                (OUT, j - base)
            } else {
                (IN, j - base - n)
            };
            let edge = first + if base == 0 { i } else { FEW + i };
            let node = hub(edge - first);
            k.extend_from_slice(&adj_key(Adj {
                node,
                dir,
                ty: t,
                nbr: node,
                edge,
            }));
        });
        install_generated(
            &e,
            vec![
                (g.edges, Keys::Prefix, &mut edges),
                (g.adj, Keys::Fields, &mut adj),
            ],
        );
        let delete = |node: u64, degree: u64| {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            assert_eq!(tx.expand(&g, node, OUT, None).unwrap().len() as u64, degree);
            let mut ok = false;
            let info = allocation_counter::measure(|| {
                ok = tx.delete_node(&g, node, true).unwrap();
            });
            assert!(ok);
            assert!(tx.expand(&g, node, IN, None).unwrap().is_empty());
            let (held, reads) = (tx.memory_held(), tx.reads.charged());
            let growth = tx.reads.last_growth();
            tx.commit().unwrap();
            let transient = info.bytes_max - info.bytes_current.max(0) as u64;
            println!(
                "degree {degree}: transient heap {transient} bytes, peak {}, kept {}, write set and locks charged {held}, read set charged {reads}, peak less both {}, last read-list doubling {growth}",
                info.bytes_max,
                info.bytes_current,
                info.bytes_max as i64 - (held + reads) as i64
            );
            // rmp #136: with the read set charged its heap, the thread's
            // peak is within what the transaction holds charged at the end,
            // plus the old read-list buffer its last doubling held (charged
            // during the doubling), plus the transient slack.
            assert!(
                info.bytes_max <= held + reads + growth + DELETE_SLACK,
                "degree {degree}: peak {} B, charged {held} B + read set {reads} B + doubling {growth} B",
                info.bytes_max
            );
            transient
        };
        // Without `detach`: the first chunk finds edges.
        let refuse = |node: u64| {
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let mut r = None;
            let info = allocation_counter::measure(|| {
                r = Some(tx.delete_node(&g, node, false));
            });
            assert!(matches!(r, Some(Err(Error::EdgesStillExist))), "{r:?}");
            tx.abort();
            info.bytes_max
        };
        refuse(few);
        let (refused_few, refused_many) = (refuse(few), refuse(many));
        println!(
            "without detach: peak heap {refused_few} bytes at degree 10^3, {refused_many} at 10^5"
        );
        assert!(
            refused_many <= refused_few + (64 << 10),
            "peak heap {refused_few} bytes at degree 10^3, {refused_many} at 10^5"
        );
        let at_few = delete(few, FEW);
        let at_many = delete(many, MANY);
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        assert!(tx.node(&g, many).unwrap().is_none());
        assert!(tx.expand(&g, many, OUT, None).unwrap().is_empty());
        assert!(tx.edge(&g, first + FEW).unwrap().is_none());
        tx.abort();
        let quota = crate::tx::ws_quota(256 << 20);
        println!("degree 10^5: transient heap {at_many} bytes, quota {quota}");
        assert!(
            at_many <= quota + DELETE_SLACK,
            "transient heap {at_few} bytes at degree 10^3, {at_many} at 10^5, quota {quota}"
        );
    }

    /// The transient heap of the degree-10⁵ delete allowed beyond the
    /// write-set quota (rmp #130 AC 2), and of its peak beyond the
    /// transaction's charge (rmp #136): the freeze workspace, the chunk
    /// reads' buffers and the per-call buffers. Measured: 140 211 B of
    /// transient heap in all, against 74 612 043 B before rmp #130; a peak
    /// of 78 748 904 B, 3 212 012 B above the final charge of 75 536 892 B,
    /// with a last read-list doubling of 6 291 456 B (rmp #136).
    const DELETE_SLACK: u64 = 256 << 10;
}

/// `shuttle` schedules of graph writers and checkpoints (TS-30
/// Concurrency): two threads create nodes and edges in the default graph
/// and add labels to nodes that have edges, a third runs checkpoints;
/// under 300 random schedules the statistics equal a recount, survive a
/// clean reopen, and the integrity check passes.
#[cfg(all(shuttle, not(loom)))]
#[test]
fn shuttle_graph_writers_and_checkpoints_keep_the_statistics_exact() {
    use super::{Engine, recount};
    use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
    use crate::tx::Isolation;
    use crate::tx::tests::{db, reopen};
    crate::test_support::concurrent::check_random(
        || {
            let (d, e) = db();
            let l = e.token(TokenKind::Label, "L").unwrap();
            let ty = e.token(TokenKind::EdgeType, "T").unwrap();
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
            let hub = tx.create_node(&g, &[], &[]).unwrap();
            tx.commit().unwrap();
            ::shuttle::thread::scope(|s| {
                for _ in 0..2 {
                    let e = &e;
                    s.spawn(move || {
                        for _ in 0..2 {
                            let mut tx = e.begin(Isolation::Serializable).unwrap();
                            let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
                            let n = tx.create_node(&g, &[l], &[]).unwrap();
                            tx.create_edge(&g, n, hub, ty, &[]).unwrap();
                            tx.commit().unwrap();
                        }
                    });
                }
                s.spawn(|| {
                    // The hub gains a label while edges reach it: the
                    // committer counts its edges inside the serial section.
                    let mut tx = e.begin(Isolation::Snapshot).unwrap();
                    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
                    tx.add_label(&g, hub, l).unwrap();
                    match tx.commit() {
                        Ok(_) | Err(crate::storage::error::Error::Serialization) => {}
                        Err(other) => panic!("{other:?}"),
                    }
                });
                s.spawn(|| {
                    e.checkpoint().unwrap();
                });
            });
            let exact = |e: &Engine| {
                let got = e.core().catalog.stats().exact();
                assert_eq!(got, recount(e.core(), &e.store()).unwrap());
                let p = e.check_integrity().unwrap();
                assert!(p.is_empty(), "{p:?}");
            };
            exact(&e);
            e.close().unwrap();
            let e = reopen(d.path());
            exact(&e);
            e.close().unwrap();
        },
        300,
    );
}
