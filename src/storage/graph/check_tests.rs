//! Tests of the cross-tree check's two passes (rmp #186): the fingerprint
//! pass ([`graph_is_clean`]) passes exactly the graphs the exact pass
//! ([`check_graph_exact`]) finds no problem in, and each corruption it
//! declines is still reported by the exact pass.

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::*;
use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
use crate::sync::Arc;
use crate::tx::Isolation;
use crate::tx::status::{Reason, Status};
use crate::tx::tests::{db, pause_gc};

/// Both passes over the default graph of `e`, under the commit latch, as
/// [`Engine::check_graphs`] runs them: whether the fingerprint pass passes
/// it, and the exact pass's problems.
fn passes(e: &Engine) -> (bool, Vec<String>) {
    let g = {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        tx.abort();
        g
    };
    let store = e.store();
    let _latch = store.lock();
    let clean = graph_is_clean(&store, &g).unwrap();
    let mut p = Problems::default();
    check_graph_exact(&store, DEFAULT_GRAPH_ID, &g, &mut p).unwrap();
    (clean, p.0)
}

/// Runs `f` on the default graph in one committed transaction.
fn raw(e: &Engine, f: &dyn Fn(&mut Transaction, &Graph)) {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    f(&mut tx, &g);
    tx.commit().unwrap();
}

/// rmp #186 AC: a wrong adjacency entry, a wrong delete stamp and a dead
/// endpoint each make the fingerprint pass decline, and the whole check
/// still reports each problem with its message; a properly deleted edge
/// (delete-stamped entries, no garbage collection) passes both.
#[test]
fn a_wrong_entry_a_wrong_delete_stamp_and_a_dead_endpoint_are_each_reported() {
    let (_d, e) = db();
    pause_gc(&e);
    let ty = e.token(TokenKind::EdgeType, "T").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let [a, b, c] = [(); 3].map(|()| tx.create_node(&g, &[], &[]).unwrap());
    let ab = tx.create_edge(&g, a, b, ty, &[]).unwrap();
    let bc = tx.create_edge(&g, b, c, ty, &[]).unwrap();
    let ca = tx.create_edge(&g, c, a, ty, &[]).unwrap();
    tx.commit().unwrap();
    assert_eq!(passes(&e), (true, vec![]));
    raw(&e, &|tx, g| assert!(tx.delete_edge(g, ca).unwrap()));
    assert_eq!(passes(&e), (true, vec![]), "a deleted edge");
    let reported = |needles: &[&str]| {
        let (clean, exact) = passes(&e);
        assert!(!clean, "{needles:?}: the fingerprint pass passed");
        let all = e.check_graphs().unwrap();
        for n in needles {
            assert!(exact.iter().any(|x| x.contains(n)), "{n}: {exact:?}");
            assert!(all.iter().any(|x| x.contains(n)), "{n}: {all:?}");
        }
    };
    // A wrong adjacency entry: ab's OUT entry names neighbour c.
    let out_ab = adj_key(Adj {
        node: a,
        dir: OUT,
        ty,
        nbr: b,
        edge: ab,
    });
    let wrong = adj_key(Adj {
        node: a,
        dir: OUT,
        ty,
        nbr: c,
        edge: ab,
    });
    raw(&e, &|tx, g| {
        assert!(tx.delete(g.adj, &out_ab).unwrap());
        tx.put(g.adj, &wrong, &[]).unwrap();
    });
    crate::tx::gc::pass(e.core()).unwrap();
    reported(&[
        &format!("edge {ab} has no adjacency entry"),
        "belongs to no edge",
    ]);
    raw(&e, &|tx, g| {
        assert!(tx.delete(g.adj, &wrong).unwrap());
        tx.put(g.adj, &out_ab, &[]).unwrap();
    });
    crate::tx::gc::pass(e.core()).unwrap();
    assert_eq!(passes(&e), (true, vec![]));
    // A wrong delete stamp: bc's IN entry deleted, bc live (no garbage
    // collection, so the entry stays with its stamp).
    let in_bc = adj_key(Adj {
        node: c,
        dir: IN,
        ty,
        nbr: b,
        edge: bc,
    });
    raw(&e, &|tx, g| assert!(tx.delete(g.adj, &in_bc).unwrap()));
    reported(&[&format!("edge {bc} deleted at 0, its entry")]);
    raw(&e, &|tx, g| tx.put(g.adj, &in_bc, &[]).unwrap());
    assert_eq!(passes(&e), (true, vec![]));
    // A dead endpoint: c deleted below the graph API, bc live.
    raw(&e, &|tx, g| {
        assert!(tx.delete(g.nodes, &element_key(c)).unwrap())
    });
    reported(&[&format!("edge {bc} (deleted at 0) has endpoint {c}")]);
}

/// rmp #577: the check reports each way an undirected edge and its entries can
/// disagree: an entry missing at either end, a directed entry beside them, a
/// second entry of a self-loop, a record whose mark or whose order of ends
/// changed. The statistics do not see any of them.
#[test]
fn each_damage_of_an_undirected_edge_is_reported() {
    let (_d, e) = db();
    let ty = e.token(TokenKind::EdgeType, "T").unwrap();
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let [a, b] = [(); 2].map(|()| tx.create_node(&g, &[], &[]).unwrap());
    let ab = tx.create_undirected_edge(&g, a, b, ty, &[]).unwrap();
    let aa = tx.create_undirected_edge(&g, a, a, ty, &[]).unwrap();
    tx.commit().unwrap();
    assert_eq!(passes(&e), (true, vec![]));
    let key = |node, dir, nbr, edge| {
        adj_key(Adj {
            node,
            dir,
            ty,
            nbr,
            edge,
        })
    };
    let reported = |what: &str, needle: &str| {
        let (clean, exact) = passes(&e);
        assert!(!clean, "{what}: the fingerprint pass passed");
        let all = e.check_graphs().unwrap();
        for found in [&exact, &all] {
            assert!(
                found.iter().any(|x| x.contains(needle)),
                "{what}: {found:?}"
            );
        }
    };
    let missing = format!("edge {ab} has no adjacency entry");
    // Garbage collection first: a deleted entry would be reported by its stamp.
    let collect = || crate::tx::gc::pass(e.core()).unwrap();
    for k in [key(a, UND, b, ab), key(b, UND, a, ab)] {
        raw(&e, &|tx, g| assert!(tx.delete(g.adj, &k).unwrap()));
        collect();
        reported("one end's entry missing", &missing);
        raw(&e, &|tx, g| tx.put(g.adj, &k, &[]).unwrap());
        collect();
        assert_eq!(passes(&e), (true, vec![]));
    }
    for k in [
        key(a, OUT, b, ab),
        key(b, IN, a, ab),
        key(a, OUT, a, aa),
        key(a, IN, a, aa),
    ] {
        raw(&e, &|tx, g| tx.put(g.adj, &k, &[]).unwrap());
        reported("a directed entry", "belongs to no edge");
        raw(&e, &|tx, g| assert!(tx.delete(g.adj, &k).unwrap()));
        collect();
        assert_eq!(passes(&e), (true, vec![]));
    }
    let record = |ends: [u8; EDGE_ENDS]| [&ends[..], &[0, 0]].concat();
    let good = record(EdgeEnds::undirected(a, b, ty).encode());
    let mut swapped = good.clone();
    swapped[..8].copy_from_slice(&b.to_be_bytes());
    swapped[8..16].copy_from_slice(&a.to_be_bytes());
    for (what, v, needle) in [
        (
            "the mark lost",
            record(EdgeEnds::directed(a, b, ty).encode()),
            missing.as_str(),
        ),
        ("the ends out of order", swapped, "malformed edge entry"),
    ] {
        raw(&e, &|tx, g| tx.put(g.edges, &element_key(ab), &v).unwrap());
        collect();
        let all = e.check_graphs().map_or_else(|x| vec![x.to_string()], |p| p);
        assert!(all.iter().any(|x| x.contains(needle)), "{what}: {all:?}");
        raw(&e, &|tx, g| {
            tx.put(g.edges, &element_key(ab), &good).unwrap()
        });
        collect();
        assert_eq!(passes(&e), (true, vec![]));
    }
}

/// The fingerprint pass agrees with the exact pass on random graphs, directed
/// and undirected edges mixed, with
/// edges and nodes deleted through the graph API (garbage collection
/// paused or run), intact and after one random corruption below the API.
#[test]
fn the_fingerprint_pass_agrees_with_the_exact_pass_on_random_graphs() {
    for seed in 0..30u64 {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let (_d, e) = db();
        pause_gc(&e);
        let types: Vec<u64> = (0..3)
            .map(|i| e.token(TokenKind::EdgeType, &format!("T{i}")).unwrap())
            .collect();
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        let nodes: Vec<u64> = (0..rng.random_range(2..30))
            .map(|_| tx.create_node(&g, &[], &[]).unwrap())
            .collect();
        let mut edges = Vec::new();
        for _ in 0..rng.random_range(1..80) {
            let (s, d) = (
                nodes[rng.random_range(0..nodes.len())],
                nodes[rng.random_range(0..nodes.len())],
            );
            let ty = types[rng.random_range(0..types.len())];
            let ends = EdgeEnds::new(s, d, ty, rng.random());
            let id = if ends.directed {
                tx.create_edge(&g, s, d, ty, &[]).unwrap()
            } else {
                tx.create_undirected_edge(&g, s, d, ty, &[]).unwrap()
            };
            edges.push((id, ends));
        }
        tx.commit().unwrap();
        raw(&e, &|tx, g| {
            for (i, &(id, ..)) in edges.iter().enumerate() {
                if i % 5 == seed as usize % 5 {
                    tx.delete_edge(g, id).unwrap();
                }
            }
            tx.delete_node(g, nodes[0], true).unwrap();
        });
        if seed % 2 == 0 {
            crate::tx::gc::pass(e.core()).unwrap();
        }
        assert_eq!(passes(&e), (true, vec![]), "seed {seed}: intact");
        // One corruption below the API.
        let (id, ends) = edges[rng.random_range(0..edges.len())];
        let EdgeEnds {
            src: s, dst: d, ty, ..
        } = ends;
        // The entry at one end: UND at the second end of an undirected edge.
        let out = adj_key(
            ends.entries(id)
                .nth(usize::from(!ends.directed && s != d))
                .unwrap(),
        );
        let kind = rng.random_range(0..5);
        raw(&e, &|tx, g| match kind {
            // A stray entry.
            0 => tx
                .put(
                    g.adj,
                    &adj_key(Adj {
                        node: s,
                        dir: IN,
                        ty,
                        nbr: d,
                        edge: 9_999_999,
                    }),
                    &[],
                )
                .unwrap(),
            // An entry changed: deleted if live, put back live if deleted.
            1 => {
                if !tx.delete(g.adj, &out).unwrap() {
                    tx.put(g.adj, &out, &[]).unwrap();
                }
            }
            // An edge record's ends changed to another type.
            2 => {
                let mut v = Vec::new();
                v.extend_from_slice(&s.to_be_bytes());
                v.extend_from_slice(&d.to_be_bytes());
                v.extend_from_slice(&(ty + 1_000).to_be_bytes());
                v.extend_from_slice(&[0, 0]);
                tx.put(g.edges, &element_key(id), &v).unwrap();
            }
            // An edge record made undirected, or directed.
            3 => {
                let mut v = EdgeEnds::new(s, d, ty, !ends.directed).encode().to_vec();
                v.extend_from_slice(&[0, 0]);
                tx.put(g.edges, &element_key(id), &v).unwrap();
            }
            // An endpoint deleted below the API.
            _ => {
                let _ = tx.delete(g.nodes, &element_key(s)).unwrap();
            }
        });
        if seed % 3 == 0 {
            crate::tx::gc::pass(e.core()).unwrap();
        }
        let (clean, exact) = passes(&e);
        assert_eq!(
            clean,
            exact.is_empty(),
            "seed {seed}, corruption {kind}: the passes disagree: {exact:?}"
        );
    }
}

/// rmp #210: garbage collection removes the entries one commit deleted in
/// several internal batches, one per chunk of garbage entries, in garbage
/// key order (`deleted_ts`, tree, key), so the node and edge records of a
/// `DETACH DELETE` can go before their adjacency entries. A check between
/// two batches, or after a pass stopped between them, finds delete-stamped
/// adjacency entries whose edge is gone and whose edge's garbage entry is
/// consumed: collection in progress, which the check accepts, while a live
/// entry of a collected edge is still reported; the next pass removes the
/// rest.
#[test]
fn a_collection_stopped_between_two_chunks_is_no_problem() {
    let (_d, e) = db();
    pause_gc(&e);
    let ty = e.token(TokenKind::EdgeType, "T").unwrap();
    // 1 node + 400 edge records + 800 adjacency entries in one commit:
    // more than one chunk, cut inside the adjacency entries.
    let n_edges = 400;
    assert!(1 + 3 * n_edges > crate::tx::gc::CHUNK);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let [hub, x] = [(); 2].map(|()| tx.create_node(&g, &[], &[]).unwrap());
    let edges: Vec<u64> = (0..n_edges)
        .map(|_| tx.create_edge(&g, hub, x, ty, &[]).unwrap())
        .collect();
    tx.commit().unwrap();
    raw(&e, &|tx, g| assert!(tx.delete_node(g, hub, true).unwrap()));
    assert_eq!(e.check_integrity().unwrap(), Vec::<String>::new());
    e.core().mvcc.gc_trace().stop_after_chunks = 1;
    assert!(crate::tx::gc::pass(e.core()).is_err(), "the pass stops");
    // The state between two batches: every edge record collected, some of
    // their adjacency entries still there, delete-stamped.
    let store = e.store();
    let left_edges = edges
        .iter()
        .filter(|id| {
            store
                .get_stamps(g.edges, &element_key(**id))
                .unwrap()
                .is_some()
        })
        .count();
    let mut left_adj = 0;
    store
        .scan_prefix_stamped(g.adj, b"", |_, _, st| {
            assert_ne!(st.deleted, 0, "a live entry");
            left_adj += 1;
            true
        })
        .unwrap();
    assert_eq!(left_edges, 0);
    assert!(left_adj > 0 && left_adj < 2 * n_edges, "{left_adj}");
    // The entry sets differ, so the exact pass decides, and finds nothing.
    assert_eq!(passes(&e), (false, vec![]));
    assert_eq!(e.check_integrity().unwrap(), Vec::<String>::new());
    // A live entry of a collected edge is corruption, still reported.
    let live = adj_key(Adj {
        node: hub,
        dir: OUT,
        ty,
        nbr: x,
        edge: edges[0],
    });
    raw(&e, &|tx, g| tx.put(g.adj, &live, &[]).unwrap());
    let (clean, exact) = passes(&e);
    assert!(!clean);
    assert!(
        exact.iter().any(|m| m.contains("belongs to no edge")),
        "{exact:?}"
    );
    raw(&e, &|tx, g| assert!(tx.delete(g.adj, &live).unwrap()));
    // The next pass removes the rest.
    e.core().mvcc.gc_trace().stop_after_chunks = 0;
    crate::tx::gc::pass(e.core()).unwrap();
    let store = e.store();
    store
        .scan_prefix_stamped(g.adj, b"", |k, _, _| panic!("entry left: {k:?}"))
        .unwrap();
    assert_eq!(e.check_integrity().unwrap(), Vec::<String>::new());
}

/// rmp #413: every pass of the check reads through the store it is given,
/// so a stopped request ends each of them, and changes nothing.
#[test]
fn a_stop_ends_each_pass() {
    let (_d, e) = db();
    let label = e.token(TokenKind::Label, "L").unwrap();
    let ty = e.token(TokenKind::EdgeType, "T").unwrap();
    raw(&e, &|tx, g| {
        let [a, b] = [(); 2].map(|()| tx.create_node(g, &[label], &[]).unwrap());
        tx.create_edge(g, a, b, ty, &[]).unwrap();
    });
    let (g, degrees) = {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let g = tx.graph(DEFAULT_GRAPH_ID).unwrap();
        tx.abort();
        (g, e.store().tree(g.degree).unwrap().unwrap())
    };
    let core = e.core();
    let status = Arc::new(Status::new(core.mvcc.locks.clone()));
    let h = Engine::handle(e.core_arc()).with_status(status.clone());
    let all = || -> Vec<(&str, Result<()>)> {
        let store = h.request_store();
        let _latch = store.lock();
        let mut found = Vec::new();
        let mut push = |m: String| found.push(m);
        let mut p = Problems::default();
        let r = vec![
            (
                "catalog",
                crate::catalog::check(core, &store, &[], &mut push),
            ),
            ("graph", graph_is_clean(&store, &g).map(|c| assert!(c))),
            (
                "graph, exact",
                check_graph_exact(&store, DEFAULT_GRAPH_ID, &g, &mut p),
            ),
            (
                "degrees",
                degree::check(
                    &store,
                    DEFAULT_GRAPH_ID,
                    (g.nodes, g.adj, degrees),
                    &mut push,
                ),
            ),
            ("indexes", crate::index::check(core, &store, &mut push)),
            ("recount", recount(core, &store).map(drop)),
        ];
        assert_eq!((found, p.0), (vec![], vec![]));
        r
    };
    for (pass, r) in all() {
        r.unwrap_or_else(|x| panic!("{pass}: {x}"));
    }
    assert!(status.stop(Reason::Terminated));
    for (pass, r) in all() {
        assert!(
            matches!(r, Err(Error::Stopped(Reason::Terminated))),
            "{pass}: {r:?}"
        );
    }
    assert!(matches!(h.check_integrity(), Err(Error::Stopped(_))));
    assert_eq!(e.check_integrity().unwrap(), Vec::<String>::new());
}
