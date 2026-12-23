//! The community-detection family (rmp #66): ALG-061 Louvain, ALG-062
//! Leiden, ALG-063 label propagation, ALG-064 SLLPA, ALG-065 modularity
//! optimisation, ALG-078 approximate maximum k-cut and ALG-082 partition
//! quality (modularity, conductance). ALG-076, 077, 080 and 081 are in
//! [`super::clustering`].
//!
//! ALG-061 to 065 and 078 are parity entries (TS-25): verified by
//! determinism and a quality measure, not by equality with GDS, whose
//! parallel versions update shared state without order. ALG-082 equals
//! GDS and NetworkX.
//!
//! **Shared kernels.**
//!
//! * [`Net`]: the weighted, undirected graph of a run. Each edge the run's
//!   orientation shows from a node `u` to a node `v ≠ u` adds its weight
//!   (1 without `relationshipWeightProperty`) to `A[u][v]` and `A[v][u]`;
//!   a self-loop adds twice its weight to `A[u][u]` under `NATURAL` and
//!   `REVERSE`, its weight per appearance under `UNDIRECTED`, which shows
//!   it twice, so a loop counts 2 in a degree as in NetworkX. Under
//!   `UNDIRECTED` every weight is doubled, which changes no modularity.
//!   Parallel edges add up. `k[v] = Σ A[v][·]`, `2m = Σ k`.
//! * **Modularity** `Q = Σ_c (in_c / 2m − γ (tot_c / 2m)²)`, with `in_c`
//!   the sum of `A` inside community `c` and `tot_c` its degree sum
//!   (NetworkX `community/quality.py` `modularity`, BSD-3-Clause, ported).
//! * **Colour classes** ([`Net::colours`]): a greedy colouring in index
//!   order, so that two nodes of one class are never adjacent.
//! * **Local moving** ([`local_move`]): rounds over the colour classes in
//!   colour order. For each class, every node of the class computes, from
//!   the state before the class, the community that maximises `k_{v,c} −
//!   γ k_v tot_c / 2m` (its own community after leaving it included); a
//!   tie goes to the lower community index and staying wins a tie. The
//!   moves of the class are then applied in node order. Nodes of one class
//!   share no edge, so a node's link weights `k_{v,c}` do not depend on
//!   another's move of the same class, but the totals `tot_c` do: every
//!   node of a class reads the totals before the class, as GDS's
//!   `ModularityOptimization.optimizeColor` applies a colour's weight
//!   updates after it. A class step is therefore not the sequential local
//!   move of its nodes when two of them join or leave one community (rmp
//!   #71: on the 4-cycle, nodes 0 and 2 both join node 1's community; one
//!   after the other, node 2 joins node 3). The classes are computed by
//!   blocks and applied in node order, so every run is the same at every
//!   `concurrency`. A run
//!   stops after a round without a move, after a round whose modularity
//!   gain is below `tolerance`, or after `maxIterations` rounds. This is
//!   the colouring method of Lu, Halappanavar and Kalyanaraman, "Parallel
//!   heuristics for scalable community detection" (Parallel Computing 47,
//!   2015), which GDS's modularity optimisation also applies
//!   (`modularityoptimization/ModularityOptimization.java`, colouring by
//!   `K1ColoringStub.java`; studied).
//!
//! **Entries.**
//!
//! * **061 Louvain**: local moving from singletons, then aggregation of
//!   each community into one node, level after level, until a level moves
//!   nothing, gains less than `tolerance` in modularity, or `maxLevels`
//!   levels ran.
//! * **062 Leiden** (Traag, Waltman and van Eck, Scientific Reports 9,
//!   5233, 2019): local moving, then a refinement of each community, then
//!   aggregation by the refined communities, whose nodes start in their
//!   unrefined community. The refinement is network_partitions'
//!   `subnetwork_clustering` (below), one community at a time, with the
//!   generator `ChaCha8Rng::seed_from_u64(randomSeed)`, stream `level <<
//!   40 | community`, so a community draws the same numbers whichever
//!   block refines it. `theta` is its randomness, `gamma` the resolution.
//! * **063 label propagation**: each node takes the label of greatest
//!   weight among its out-neighbours' (edge weight times the neighbour's
//!   `nodeWeightProperty`), as GDS's `labelpropagation/
//!   ComputeStepConsumer.java` tallies votes (studied); a node without
//!   neighbours keeps its label. On a tie the node keeps its label when it
//!   is among the best, else takes the best label whose hash `mix(label ^
//!   node ^ round)` is least: Raghavan, Albert and Kumara (Phys. Rev. E 76,
//!   2007) break ties at random, and NetworkX `asyn_lpa_communities` keeps
//!   a best current label. GDS takes the lowest label (`tallyVotes`),
//!   which leaves one community on `rc24` and karate (rmp #66). A node's
//!   votes depend only on its neighbours' labels, so a colour class gives
//!   the sequential updates of its nodes. Labels start as the node's
//!   element identifier, or its `seedProperty`. A missing or non-numeric
//!   weight is NaN (projection), so a label with a NaN vote sums to NaN
//!   and never wins; a node whose labels all weigh NaN keeps its label, as
//!   GDS 2026.09.0 does (measured, rmp #149).
//!
//!   With `semantics: 'GRAPHALYTICS'` (rmp #146 DECISION 1297), LDBC
//!   Graphalytics' CDLP (ldbc_graphalytics_docs @ `c0f8927`,
//!   `tex/definition.tex:273-294`), ported from the reference platform's
//!   `CommunityDetectionLPJob.java:55-110` (graphalytics-platforms-reference
//!   @ `deebd3a`, "Copyright 2015 Delft University of Technology",
//!   Apache-2.0): rounds are synchronous, each computed from the labels of
//!   the round before only; a node takes the label most frequent among
//!   its projected edges' other ends (one vote per edge, so under
//!   `UNDIRECTED` a reciprocal pair votes twice), the smallest on a tie;
//!   a node without neighbours keeps its label (the specification; the
//!   reference gives it 0). The run stops after a round that changed no
//!   label, as the reference. The labels start as above; the output is
//!   the label itself. `relationshipWeightProperty` and
//!   `nodeWeightProperty` fail with 22N11.
//! * **064 SLLPA** (Xie, Szymanski and Liu, "SLPA", 2011; GDS
//!   `sllpa/SpeakerListenerLPAComputation.java`, studied): each node
//!   has `maxIterations` memory slots, all its own label at first. In
//!   superstep *s* = 1, 2, … the colour classes listen in turn: each node
//!   hears one label per incoming edge, drawn uniformly from the slots
//!   the speaker has written so far, and writes the most frequent into
//!   slot *s* (a tie drawn at random, where GDS takes the lowest label).
//!   GDS runs the computation asynchronously (`isAsynchronous` in
//!   `SpeakerListenerLPAConfig`), so a speaker may already have spoken
//!   in the same superstep; the colour classes give lpg that order
//!   deterministically. The draws come from the listener's block
//!   generator. The
//!   communities of a node are the labels whose share of its slots
//!   exceeds `minAssociationStrength`, the strongest first, then by
//!   element identifier.
//! * **065 modularity optimisation**: one level of local moving.
//! * **078 approximate maximum k-cut** (GDS `approxmaxkcut/*`, studied:
//!   GRASP with variable neighbourhood search; Feo and Resende, "Greedy
//!   randomized adaptive search procedures", J. Global Optimization 6,
//!   1995): `iterations` restarts, each a greedy randomised construction
//!   (the nodes in a random order, each placed in the community holding
//!   the least weight of its placed neighbours, the lowest on a tie)
//!   followed by local search in colour-class rounds, where a node moves
//!   to the community that most increases the cut weight, as long as no
//!   community falls below `minCommunitySize`. Nodes of one class share
//!   no edge, so their moves are those of a sequential search. Then
//!   Fiduccia-Mattheyses passes (Fiduccia and Mattheyses, "A linear-time
//!   heuristic for improving network partitions", DAC 1982), on one
//!   worker: each node moves once, the move of greatest gain first (the
//!   lowest node on a tie) even when it loses, and the best prefix of the
//!   moves is kept, while a pass strictly increases the cut weight as
//!   [`cut`] recomputes it (rmp #209: with fractional weights, the sum of
//!   a prefix's floating-point gains can be positive while the cut does
//!   not change, and the passes then cycle among cuts of equal weight;
//!   a strictly increasing cut over finitely many partitions ends). The
//!   statement's status is checked before each pass. With
//!   `vnsMaxNeighborhoodOrder` above 0, the solution is perturbed by
//!   moving 1, 2, … nodes at random and searched again, keeping a strict
//!   improvement. The best cut of all restarts wins, the first on a tie.
//!   The order and the perturbations draw from stream 0. GDS places the
//!   nodes uniformly at random instead (`PlaceNodesRandomly.java`); the
//!   greedy construction is the classic GRASP one.
//! * **082** (GDS `modularity/ModularityCalculator.java`,
//!   `RelationshipCountCollector.java`, `conductance/Conductance.java`;
//!   studied): over the outgoing edges in the run's orientation, community
//!   `c`'s modularity is `(e_c − K_c² / m) / m`, where `e_c` sums the
//!   weights of edges inside `c`, `K_c` those of edges leaving a node of
//!   `c`, `m` all; its conductance is `ext_c / (ext_c + int_c)` for the
//!   communities with an edge, but no row where that is NaN. A node
//!   without a community gives no row, and its edges count in `m` alone
//!   (rmp #483); a negative community counts for modularity, as GDS's, and
//!   is skipped by conductance, as GDS's.
//!
//! **Community identifiers.** With `consecutiveIds`, communities are
//! numbered 0, 1, … in the order of their first node; otherwise a
//! community is named by the element identifier of its first node.
//! `minCommunitySize` leaves out the nodes of smaller communities.
//!
//! **Origin.** The refinement is copied from network_partitions
//! (graspologic-native) @ `773181488b4e`
//! (<https://github.com/graspologic-org/graspologic-native>, MIT),
//! `packages/network_partitions/src/leiden/subnetwork.rs`
//! (`subnetwork_clustering`, `node_can_move`, `best_cluster_for_node`,
//! `approximate_exponent`) and `quality_value_increment.rs`
//! (`as_reference_impl`), modified: lpg's arrays and generator. Its
//! licence:
//!
//! > MIT License
//! >
//! > Copyright (c) Microsoft Corporation.
//! >
//! > Permission is hereby granted, free of charge, to any person obtaining
//! > a copy of this software and associated documentation files (the
//! > "Software"), to deal in the Software without restriction, including
//! > without limitation the rights to use, copy, modify, merge, publish,
//! > distribute, sublicense, and/or sell copies of the Software, and to
//! > permit persons to whom the Software is furnished to do so, subject to
//! > the following conditions:
//! >
//! > The above copyright notice and this permission notice shall be
//! > included in all copies or substantial portions of the Software.
//! >
//! > THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! > EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
//! > MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
//! > NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS
//! > BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN
//! > ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
//! > CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
//! > SOFTWARE.
//!
//! The modularity formula is ported from NetworkX @ `6da4704cbf32`
//! `networkx/algorithms/community/quality.py` (BSD-3-Clause). Its
//! licence (`LICENSE.txt`):
//!
//! > Copyright (c) 2004-2026, NetworkX Developers
//! > Aric Hagberg <hagberg@lanl.gov>
//! > Dan Schult <dschult@colgate.edu>
//! > Pieter Swart <swart@lanl.gov>
//! > All rights reserved.
//! >
//! > Redistribution and use in source and binary forms, with or without
//! > modification, are permitted provided that the following conditions are
//! > met:
//! >
//! > * Redistributions of source code must retain the above copyright
//! > notice, this list of conditions and the following disclaimer.
//! >
//! > * Redistributions in binary form must reproduce the above
//! > copyright notice, this list of conditions and the following
//! > disclaimer in the documentation and/or other materials provided
//! > with the distribution.
//! >
//! > * Neither the name of the NetworkX Developers nor the names of its
//! > contributors may be used to endorse or promote products derived
//! > from this software without specific prior written permission.
//! >
//! > THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
//! > "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
//! > LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
//! > A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
//! > OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
//! > SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
//! > LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
//! > DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
//! > THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
//! > (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
//! > OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

use std::collections::BTreeMap;
use std::sync::Arc;

use rand::RngExt;

use super::config::{Def, Key, SEMANTICS, Ty};
use super::derived::Derived;
use super::mem::Mem;
use super::projection::{DiskProjection, Ix, Orientation, RunCsr, with_projection};
use super::sched::{Gate, PACE, Pace, Sched, rng};
use super::{Entry, OutRows, Output, Run, WriteKind};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::storage::spill::array::Equal;
use crate::types::Value;

/// The weighted undirected graph of a community run (module
/// documentation): neighbours other than the node itself, sorted, with
/// merged weights. The adjacency is a compressed sparse row array on disk
/// (design Q5 §5.4 of M-S8Q): one [`super::projection::RunCsr`] sort keyed
/// `u ‖ v ‖ seq`, whose sequence numbers are the push order of the
/// in-memory lists of commit `57c9f23`, so the weights of equal pairs are
/// summed in the same order and `w`, `k` and `2m` are bit-identical. The
/// per-node arrays (`A[v][v]`, `k`) are node state, in memory.
#[derive(Debug)]
pub(crate) struct Net {
    adj: Derived,
    /// `A[v][v]`.
    selfw: Vec<f64>,
    /// `k[v]`.
    pub(crate) k: Vec<f64>,
    /// `2m`.
    pub(crate) two_m: f64,
}

impl Net {
    /// The net of a projection (module documentation); an edge weight
    /// that is NaN weighs `nan_weight` when given (spectral clustering).
    ///
    /// # Errors
    ///
    /// As [`super::projection::RunCsr`]; the projection's read errors.
    pub(crate) fn of<I: Ix>(
        p: &DiskProjection<I>,
        mem: &mut Mem<'_>,
        weighted: bool,
        nan_weight: Option<f64>,
    ) -> Result<Net, Error> {
        let n = p.node_count();
        let loop_factor = if p.orientation == Orientation::Undirected {
            1.0
        } else {
            2.0
        };
        let mut selfw = mem.vec(n, 0.0f64)?;
        let mut b = RunCsr::new(mem, n, true, Equal::Sum);
        let mut seq = 0u64;
        for (u, self_u) in selfw.iter_mut().enumerate() {
            mem.st.tick()?;
            for (v, slot) in p.out(u) {
                mem.st.tick()?;
                let v = v.index();
                let mut w = if weighted { p.edge_prop(0, slot) } else { 1.0 };
                if let Some(x) = nan_weight
                    && w.is_nan()
                {
                    w = x;
                }
                if u == v {
                    *self_u += loop_factor * w;
                } else {
                    b.push(mem, u, v, seq, w.to_bits())?;
                    b.push(mem, v, u, seq + 1, w.to_bits())?;
                    seq += 2;
                }
            }
        }
        p.check()?;
        let adj = Derived::new(b.finish(mem)?, p.sticky_arc());
        Net::with(adj, selfw, mem)
    }

    /// The net of the adjacency `adj` and loop weights `selfw`: `k` and
    /// `2m` computed.
    fn with(adj: Derived, selfw: Vec<f64>, mem: &mut Mem<'_>) -> Result<Net, Error> {
        let n = selfw.len();
        let mut k = mem.vec(n, 0.0f64)?;
        let mut work = 0;
        for (v, kv) in k.iter_mut().enumerate() {
            work += 1 + adj.of(v).len();
            if work >= PACE {
                work = 0;
                mem.check_now()?;
            }
            let mut it = adj.of(v).with_payload();
            let mut sum = 0.0f64;
            while let Some((_, x)) = it.next_pair() {
                sum += f64::from_bits(x);
            }
            *kv = sum + selfw[v];
        }
        adj.check()?;
        let two_m = k.iter().sum();
        Ok(Net {
            adj,
            selfw,
            k,
            two_m,
        })
    }

    /// The number of nodes.
    pub(crate) fn len(&self) -> usize {
        self.k.len()
    }

    /// The neighbours of `v` with their weights.
    pub(crate) fn adj(&self, v: usize) -> impl Iterator<Item = (usize, f64)> + '_ {
        let mut it = self.adj.of(v).with_payload();
        std::iter::from_fn(move || it.next_pair().map(|(u, x)| (u, f64::from_bits(x))))
    }

    /// `A[u][v]` (spectral clustering).
    pub(crate) fn weight(&self, u: usize, v: usize) -> f64 {
        if u == v {
            return self.selfw[u];
        }
        self.adj.payload(u, v).map_or(0.0, f64::from_bits)
    }

    /// The first read error of the net's adjacency or its projection.
    ///
    /// # Errors
    ///
    /// That error.
    pub(crate) fn check(&self) -> Result<(), Error> {
        self.adj.check()
    }

    /// The net of `part`'s `count` communities: each community one node.
    fn aggregate(&self, mem: &mut Mem<'_>, part: &[usize], count: usize) -> Result<Net, Error> {
        let mut selfw = mem.vec(count, 0.0f64)?;
        let mut b = RunCsr::new(mem, count, true, Equal::Sum);
        let mut seq = 0u64;
        for u in 0..self.len() {
            mem.st.tick()?;
            let cu = part[u];
            selfw[cu] += self.selfw[u];
            for (v, w) in self.adj(u) {
                mem.st.tick()?;
                let cv = part[v];
                if cu == cv {
                    selfw[cu] += w;
                } else {
                    b.push(mem, cu, cv, seq, w.to_bits())?;
                    seq += 1;
                }
            }
        }
        self.check()?;
        let adj = Derived::new(b.finish(mem)?, self.adj.sticky());
        Net::with(adj, selfw, mem)
    }

    /// The entries of the adjacency row of `v`.
    fn degree(&self, v: usize) -> usize {
        self.adj.of(v).len()
    }

    /// The bytes the workers of `sched` hold at most in the row buffers of
    /// [`best_move`] or [`subnetwork_clustering`] together: 16 bytes per
    /// entry, three times while a full buffer grows (the old and the
    /// doubled one). Each worker holds one row, and no two the same.
    fn row_bytes(&self, sched: &Sched) -> Result<usize, Error> {
        let mut pace = Pace::new(sched);
        let mut widest = 0;
        for v in 0..self.len() {
            pace.step(1)?;
            widest = widest.max(self.degree(v));
        }
        let rows = widest
            .saturating_mul(sched.worker_count())
            .min(self.adj.entries());
        Ok(rows.saturating_mul(3 * size_of::<(usize, f64)>()))
    }

    /// The greedy colour classes (module documentation), each sorted.
    ///
    /// # Errors
    ///
    /// The status check's error.
    fn colours(&self, sched: &Sched) -> Result<Vec<Vec<usize>>, Error> {
        let mut pace = Pace::new(sched);
        let n = self.len();
        let mut colour = vec![usize::MAX; n];
        let mut classes: Vec<Vec<usize>> = Vec::new();
        let mut used: Vec<bool> = Vec::new();
        for v in 0..n {
            pace.step(1 + self.degree(v) + used.len())?;
            used.clear();
            for (u, _) in self.adj(v) {
                if colour[u] != usize::MAX {
                    if used.len() <= colour[u] {
                        used.resize(colour[u] + 1, false);
                    }
                    used[colour[u]] = true;
                }
            }
            let c = used.iter().position(|x| !x).unwrap_or(used.len());
            colour[v] = c;
            if classes.len() <= c {
                classes.push(Vec::new());
            }
            classes[c].push(v);
        }
        Ok(classes)
    }

    /// Modularity of `part` (module documentation).
    ///
    /// # Errors
    ///
    /// The status check's error.
    fn modularity(&self, part: &[usize], gamma: f64, sched: &Sched) -> Result<f64, Error> {
        if self.two_m == 0.0 {
            return Ok(0.0);
        }
        let mut pace = Pace::new(sched);
        let mut inside: BTreeMap<usize, f64> = BTreeMap::new();
        let mut tot: BTreeMap<usize, f64> = BTreeMap::new();
        for u in 0..self.len() {
            pace.step(1 + self.degree(u))?;
            *tot.entry(part[u]).or_default() += self.k[u];
            let mut x = self.selfw[u];
            for (v, w) in self.adj(u) {
                if part[v] == part[u] {
                    x += w;
                }
            }
            *inside.entry(part[u]).or_default() += x;
        }
        Ok(tot
            .iter()
            .map(|(c, t)| inside[c] / self.two_m - gamma * (t / self.two_m) * (t / self.two_m))
            .sum())
    }
}

/// Renumbers `part` to `0..count` in the order of first appearance;
/// returns `count`.
///
/// # Errors
///
/// The status check's error.
fn renumber(part: &mut [usize], sched: &Sched) -> Result<usize, Error> {
    let mut map: BTreeMap<usize, usize> = BTreeMap::new();
    let mut pace = Pace::new(sched);
    for c in part.iter_mut() {
        pace.step(1)?;
        let next = map.len();
        *c = *map.entry(*c).or_insert(next);
    }
    Ok(map.len())
}

/// The best community of `v` (module documentation): `None` to stay.
fn best_move(net: &Net, part: &[usize], tot: &[f64], v: usize, gamma: f64) -> Option<usize> {
    let own = part[v];
    let kv = net.k[v];
    let mut links: Vec<(usize, f64)> = net.adj(v).map(|(u, w)| (part[u], w)).collect();
    links.sort_by_key(|x| x.0);
    let scale = gamma * kv / net.two_m;
    let own_link: f64 = links.iter().filter(|x| x.0 == own).map(|x| x.1).sum();
    let stay = own_link - scale * (tot[own] - kv);
    let mut best = (stay, None);
    let mut i = 0;
    while i < links.len() {
        let c = links[i].0;
        let mut x = 0.0;
        while i < links.len() && links[i].0 == c {
            x += links[i].1;
            i += 1;
        }
        if c == own {
            continue;
        }
        let gain = x - scale * tot[c];
        if gain > best.0 {
            best = (gain, Some(c));
        }
    }
    best.1
}

/// Local moving (module documentation) on `part`, whose communities are
/// node indexes of `net`. Returns the rounds run, whether any node moved,
/// and whether the run stopped by itself before `max_rounds`.
fn local_move(
    net: &Net,
    sched: &Sched,
    part: &mut [usize],
    gamma: f64,
    max_rounds: usize,
    tolerance: f64,
) -> Result<(usize, bool, bool), Error> {
    let n = net.len();
    let mut tot = vec![0.0; n];
    for v in 0..n {
        tot[part[v]] += net.k[v];
    }
    let classes = net.colours(sched)?;
    trace!("colours", "{classes:?}");
    let mut q = net.modularity(part, gamma, sched)?;
    let mut moved_any = false;
    for round in 1..=max_rounds {
        let mut moved = 0usize;
        // The class index is read by the test trace only.
        #[cfg_attr(not(test), allow(clippy::unused_enumerate_index))]
        for (_ci, class) in classes.iter().enumerate() {
            let (snapshot, tot_ref) = (&*part, &tot);
            let moves = sched.map(|_, range| {
                let lo = class.partition_point(|v| *v < range.start);
                let hi = class.partition_point(|v| *v < range.end);
                class[lo..hi]
                    .iter()
                    .filter_map(|v| best_move(net, snapshot, tot_ref, *v, gamma).map(|c| (*v, c)))
                    .collect::<Vec<_>>()
            })?;
            let moves: Vec<(usize, usize)> = moves.into_iter().flatten().collect();
            trace!("class", "{round} {_ci} {moves:?}");
            for (v, c) in moves {
                tot[part[v]] -= net.k[v];
                tot[c] += net.k[v];
                part[v] = c;
                moved += 1;
            }
        }
        trace!("round", "{round} {part:?}");
        if moved == 0 {
            trace!("stop", "{round} no move");
            return Ok((round, moved_any, true));
        }
        moved_any = true;
        let next = net.modularity(part, gamma, sched)?;
        let gain = next - q;
        q = next;
        if gain < tolerance {
            trace!("stop", "{round} gain");
            return Ok((round, moved_any, true));
        }
    }
    trace!("stop", "{max_rounds} max");
    Ok((max_rounds, moved_any, false))
}

const TOLERANCE: Key = Key::new(
    "tolerance",
    Ty::Float {
        min: 0.0,
        max: f64::INFINITY,
        max_open: false,
    },
    Def::Float(1.0e-4),
);
const SEED_PROPERTY: Key = Key::new("seedProperty", Ty::Str, Def::Absent);
const CONSECUTIVE: Key = Key::new("consecutiveIds", Ty::Bool, Def::Bool(false));
const MIN_SIZE: Key = Key::new("minCommunitySize", Ty::Int { min: 0 }, Def::Absent);
const FORCE_SEED: Key = Key::new("forceSeedOptimization", Ty::Bool, Def::Bool(false));
const WEIGHT: Key = Key::new("relationshipWeightProperty", Ty::Str, Def::Absent);
const MAX_ITERATIONS: Key = Key::new("maxIterations", Ty::Int { min: 1 }, Def::Int(10));
const MAX_LEVELS: Key = Key::new("maxLevels", Ty::Int { min: 1 }, Def::Int(10));
const INTERMEDIATE: Key = Key::new("includeIntermediateCommunities", Ty::Bool, Def::Bool(false));

/// The stream columns of Louvain and Leiden.
const LEVEL_ROWS: &[&str] = &["nodeId", "intermediateCommunityIds", "communityId"];

/// ALG-061: `gds.louvain.stream`, `gds.louvain.write`.
pub(crate) const LOUVAIN: Entry = Entry {
    algs: &[61],
    stream: "gds.louvain.stream",
    write: Some("gds.louvain.write"),
    keys: &[
        MAX_ITERATIONS,
        MAX_LEVELS,
        TOLERANCE,
        INTERMEDIATE,
        SEED_PROPERTY,
        CONSECUTIVE,
        MIN_SIZE,
        FORCE_SEED,
        WEIGHT,
    ],
    parallel: true,
    edge_props: &["relationshipWeightProperty"],
    node_props: &["seedProperty"],
    stream_columns: LEVEL_ROWS,
    write_columns: &[
        "modularity",
        "modularities",
        "ranLevels",
        "communityCount",
        "communityDistribution",
        "preProcessingMillis",
        "computeMillis",
        "postProcessingMillis",
        "writeMillis",
        "nodePropertiesWritten",
        "configuration",
    ],
    run: run_louvain,
    write_kind: WriteKind::Levels {
        id: 0,
        levels: 1,
        value: 2,
    },
    ..Entry::BASE
};

/// ALG-062: `gds.leiden.stream`, `gds.leiden.write`.
pub(crate) const LEIDEN: Entry = Entry {
    algs: &[62],
    stream: "gds.leiden.stream",
    write: Some("gds.leiden.write"),
    keys: &[
        MAX_LEVELS,
        Key::new(
            "gamma",
            Ty::Float {
                min: 0.0,
                max: f64::INFINITY,
                max_open: false,
            },
            Def::Float(1.0),
        ),
        Key::new(
            "theta",
            Ty::Float {
                min: 0.0,
                max: f64::INFINITY,
                max_open: false,
            },
            Def::Float(0.01),
        ),
        TOLERANCE,
        INTERMEDIATE,
        SEED_PROPERTY,
        CONSECUTIVE,
        MIN_SIZE,
        FORCE_SEED,
        WEIGHT,
    ],
    parallel: true,
    randomised: true,
    undirected: true,
    edge_props: &["relationshipWeightProperty"],
    node_props: &["seedProperty"],
    stream_columns: LEVEL_ROWS,
    write_columns: &[
        "ranLevels",
        "didConverge",
        "nodeCount",
        "communityCount",
        "preProcessingMillis",
        "computeMillis",
        "postProcessingMillis",
        "writeMillis",
        "nodePropertiesWritten",
        "communityDistribution",
        "modularities",
        "modularity",
        "configuration",
    ],
    run: run_leiden,
    write_kind: WriteKind::Levels {
        id: 0,
        levels: 1,
        value: 2,
    },
    ..Entry::BASE
};

/// ALG-063: `gds.labelPropagation.stream`, `.write`.
pub(crate) const LABEL_PROPAGATION: Entry = Entry {
    algs: &[63],
    stream: "gds.labelPropagation.stream",
    write: Some("gds.labelPropagation.write"),
    keys: &[
        MAX_ITERATIONS,
        Key::new("nodeWeightProperty", Ty::Str, Def::Absent),
        SEED_PROPERTY,
        CONSECUTIVE,
        MIN_SIZE,
        FORCE_SEED,
        WEIGHT,
        SEMANTICS,
    ],
    parallel: true,
    edge_props: &["relationshipWeightProperty"],
    node_props: &["seedProperty", "nodeWeightProperty"],
    stream_columns: &["nodeId", "communityId"],
    write_columns: &[
        "ranIterations",
        "didConverge",
        "communityCount",
        "communityDistribution",
        "preProcessingMillis",
        "computeMillis",
        "postProcessingMillis",
        "writeMillis",
        "nodePropertiesWritten",
        "configuration",
    ],
    run: run_label_propagation,
    ..Entry::BASE
};

/// ALG-064: `gds.sllpa.stream`, `gds.sllpa.write`.
pub(crate) const SLLPA: Entry = Entry {
    algs: &[64],
    stream: "gds.sllpa.stream",
    write: Some("gds.sllpa.write"),
    keys: &[
        Key::new("maxIterations", Ty::Int { min: 1 }, Def::Required),
        Key::new(
            "minAssociationStrength",
            Ty::Float {
                min: 0.0,
                max: 1.0,
                max_open: false,
            },
            Def::Float(0.2),
        ),
        Key::new(
            "partitioning",
            Ty::Choice(super::centrality::PARTITIONINGS),
            Def::Str("RANGE"),
        ),
        Key::new("mutateProperty", Ty::Str, Def::Absent),
    ],
    parallel: true,
    randomised: true,
    stream_columns: &["nodeId", "values"],
    write_columns: &[
        "ranIterations",
        "didConverge",
        "preProcessingMillis",
        "computeMillis",
        "writeMillis",
        "nodePropertiesWritten",
        "configuration",
    ],
    run: run_sllpa,
    write_kind: WriteKind::NodeField {
        id: 0,
        map: 1,
        field: "communityIds",
    },
    ..Entry::BASE
};

/// ALG-065: `gds.modularityOptimization.stream`, `.write`.
pub(crate) const MODULARITY_OPTIMIZATION: Entry = Entry {
    algs: &[65],
    stream: "gds.modularityOptimization.stream",
    write: Some("gds.modularityOptimization.write"),
    keys: &[
        MAX_ITERATIONS,
        TOLERANCE,
        SEED_PROPERTY,
        CONSECUTIVE,
        MIN_SIZE,
        FORCE_SEED,
        Key::new("batchSize", Ty::Int { min: 1 }, Def::Int(10_000)),
        WEIGHT,
    ],
    parallel: true,
    edge_props: &["relationshipWeightProperty"],
    node_props: &["seedProperty"],
    stream_columns: &["nodeId", "communityId"],
    write_columns: &[
        "preProcessingMillis",
        "computeMillis",
        "postProcessingMillis",
        "writeMillis",
        "nodes",
        "didConverge",
        "ranIterations",
        "modularity",
        "communityCount",
        "communityDistribution",
        "configuration",
    ],
    run: run_modularity_optimization,
    ..Entry::BASE
};

/// ALG-078: `gds.maxkcut.stream` (no write mode).
pub(crate) const MAX_K_CUT: Entry = Entry {
    algs: &[78],
    stream: "gds.maxkcut.stream",
    keys: &[
        Key::new("k", Ty::Int { min: 2 }, Def::Int(2)),
        Key::new("iterations", Ty::Int { min: 1 }, Def::Int(8)),
        Key::new("vnsMaxNeighborhoodOrder", Ty::Int { min: 0 }, Def::Int(0)),
        MIN_SIZE,
        WEIGHT,
    ],
    parallel: true,
    randomised: true,
    edge_props: &["relationshipWeightProperty"],
    stream_columns: &["nodeId", "communityId"],
    run: run_max_k_cut,
    ..Entry::BASE
};

/// ALG-082: `gds.modularity.stream`.
pub(crate) const MODULARITY: Entry = Entry {
    algs: &[82],
    stream: "gds.modularity.stream",
    keys: &[
        Key::new("communityProperty", Ty::Str, Def::Required),
        WEIGHT,
    ],
    parallel: true,
    edge_props: &["relationshipWeightProperty"],
    node_props: &["communityProperty"],
    stream_columns: &["communityId", "modularity"],
    run: run_modularity,
    ..Entry::BASE
};

/// ALG-082: `gds.conductance.stream`.
pub(crate) const CONDUCTANCE: Entry = Entry {
    stream: "gds.conductance.stream",
    stream_columns: &["community", "conductance"],
    run: run_conductance,
    ..MODULARITY
};

/// The weighted flag of a run.
fn weighted(r: &Run<'_, '_>) -> bool {
    r.cfg.str("relationshipWeightProperty").is_some()
}

/// The initial partition: singletons, or the nodes grouped by the value
/// of `seedProperty` (the first node property projected) when given; a
/// NaN seed keeps its node alone.
///
/// # Errors
///
/// The status check's error.
fn initial<I: Ix>(p: &DiskProjection<I>, r: &Run<'_, '_>) -> Result<Vec<usize>, Error> {
    let mut part: Vec<usize> = (0..p.node_count()).collect();
    if !r.cfg.has("seedProperty") {
        return Ok(part);
    }
    let mut first: BTreeMap<u64, usize> = BTreeMap::new();
    let mut pace = Pace::new(r.sched);
    for (v, c) in part.iter_mut().enumerate() {
        pace.step(1)?;
        let s = p.node_prop(0, v);
        if !s.is_nan() {
            *c = *first.entry(s.to_bits()).or_insert(v);
        }
    }
    Ok(part)
}

/// The community identifiers of `labels` (module documentation): the
/// first node's element identifier, or `0, 1, …` with `consecutiveIds`.
///
/// # Errors
///
/// The status check's error.
fn ids<I: Ix>(
    p: &DiskProjection<I>,
    labels: &[usize],
    consecutive: bool,
    sched: &Sched,
) -> Result<Vec<i64>, Error> {
    let mut first: BTreeMap<usize, i64> = BTreeMap::new();
    let mut pace = Pace::new(sched);
    let mut out = Vec::with_capacity(labels.len());
    for (v, c) in labels.iter().enumerate() {
        pace.step(1)?;
        let next = first.len() as i64;
        out.push(*first.entry(*c).or_insert(if consecutive {
            next
        } else {
            p.id(v).cast_signed()
        }));
    }
    Ok(out)
}

/// `communityDistribution`: the community sizes' `min`, `max`, `mean`
/// and nearest-rank percentiles (GDS `HistogramUtils`, keys studied).
///
/// # Errors
///
/// The status check's error.
fn size_distribution(labels: &[usize], sched: &Sched) -> Result<Value, Error> {
    let mut counts: BTreeMap<usize, i64> = BTreeMap::new();
    let mut pace = Pace::new(sched);
    for c in labels {
        pace.step(1)?;
        *counts.entry(*c).or_default() += 1;
    }
    Ok(distribution(counts.into_values().collect()))
}

/// `communityDistribution` of the community sizes `xs`, in any order.
fn distribution(mut xs: Vec<i64>) -> Value {
    if xs.is_empty() {
        return Value::Record(Vec::new().into());
    }
    xs.sort_unstable();
    let at = |q: f64| {
        let rank = (q / 100.0 * xs.len() as f64).ceil() as usize;
        Value::Int(xs[rank.clamp(1, xs.len()) - 1])
    };
    let f = |k: &str, v: Value| (Arc::<str>::from(k), v);
    Value::Record(
        vec![
            f("min", Value::Int(xs[0])),
            f(
                "mean",
                Value::Float(xs.iter().sum::<i64>() as f64 / xs.len() as f64),
            ),
            f("max", Value::Int(xs[xs.len() - 1])),
            f("p50", at(50.0)),
            f("p75", at(75.0)),
            f("p90", at(90.0)),
            f("p95", at(95.0)),
            f("p99", at(99.0)),
            f("p999", at(99.9)),
        ]
        .into(),
    )
}

/// `minCommunitySize`, 0 when absent.
fn min_community_size(r: &Run<'_, '_>) -> usize {
    match r.cfg.get("minCommunitySize") {
        Value::Int(m) => usize::try_from(*m).unwrap_or(usize::MAX),
        _ => 0,
    }
}

/// The node indexes `minCommunitySize` keeps.
///
/// # Errors
///
/// The status check's error.
fn kept(r: &Run<'_, '_>, labels: &[usize]) -> Result<Vec<bool>, Error> {
    let min = min_community_size(r);
    let mut counts: BTreeMap<usize, usize> = BTreeMap::new();
    let mut pace = Pace::new(r.sched);
    for c in labels {
        pace.step(1)?;
        *counts.entry(*c).or_default() += 1;
    }
    let mut keep = Vec::with_capacity(labels.len());
    for c in labels {
        pace.step(1)?;
        keep.push(counts[c] >= min);
    }
    Ok(keep)
}

fn count(labels: &[usize]) -> i64 {
    let mut v = labels.to_vec();
    v.sort_unstable();
    v.dedup();
    v.len() as i64
}

/// The rows of a partition: `(nodeId, communityId)`.
fn partition_rows<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    labels: &[usize],
) -> Result<OutRows, Error> {
    let ids = ids(p, labels, r.cfg.bool("consecutiveIds"), r.sched)?;
    let keep = kept(r, labels)?;
    let mut rows = OutRows::new();
    for v in 0..labels.len() {
        if keep[v] {
            r.emit(
                &mut rows,
                vec![Value::Int(p.id(v).cast_signed()), Value::Int(ids[v])],
            )?;
        }
    }
    Ok(rows)
}

/// What a level-based run (Louvain, Leiden) computed.
struct Levels {
    /// The community of each original node after each level.
    levels: Vec<Vec<usize>>,
    modularities: Vec<f64>,
    converged: bool,
}

/// Bytes of one entry of a B-tree map of a level (a community or a node
/// key with its value, and its share of a node).
const LEVEL_MAP_ENTRY: usize = 64;

/// The node state of one level of ALG-061 or 062 on a net of `c` nodes
/// over `n` projected nodes (rmp #95): the level's membership and its
/// community identifiers (`n` each), the colouring (a colour per node and
/// the classes) and the totals of the local move (`c` each), and the
/// modularity and renumbering maps (at most `c` entries each).
fn level_bytes(n: usize, c: usize) -> usize {
    n * 2 * size_of::<usize>() + c * (4 * size_of::<usize>() + 3 * LEVEL_MAP_ENTRY)
}

/// Reserves the row buffers of a pass over `net` ([`Net::row_bytes`])
/// beyond the `held` bytes that earlier levels reserved for theirs.
///
/// # Errors
///
/// As [`Mem::grow`]; the status check's error.
fn reserve_rows(
    mem: &mut Mem<'_>,
    net: &Net,
    sched: &Sched,
    held: &mut usize,
) -> Result<(), Error> {
    let bytes = net.row_bytes(sched)?;
    if bytes > *held {
        mem.grow(bytes - *held)?;
        *held = bytes;
    }
    Ok(())
}

/// The rows and summary of a level-based run.
fn level_output<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    run: Levels,
) -> Result<Output, Error> {
    let n = p.node_count();
    let last: Vec<usize> = run
        .levels
        .last()
        .cloned()
        .unwrap_or_else(|| (0..n).collect());
    let consecutive = r.cfg.bool("consecutiveIds");
    let level_ids = run
        .levels
        .iter()
        .map(|l| ids(p, l, consecutive, r.sched))
        .collect::<Result<Vec<Vec<i64>>, Error>>()?;
    let final_ids = ids(p, &last, consecutive, r.sched)?;
    let keep = kept(r, &last)?;
    let intermediate = r.cfg.bool("includeIntermediateCommunities");
    let mut rows = OutRows::new();
    for v in 0..n {
        if !keep[v] {
            continue;
        }
        let inter = if intermediate {
            Value::List(
                level_ids
                    .iter()
                    .map(|l| Value::Int(l[v]))
                    .collect::<Vec<_>>()
                    .into(),
            )
        } else {
            Value::Null
        };
        r.emit(
            &mut rows,
            vec![
                Value::Int(p.id(v).cast_signed()),
                inter,
                Value::Int(final_ids[v]),
            ],
        )?;
    }
    let q = run.modularities.last().copied().unwrap_or(0.0);
    Ok(Output::Rows {
        rows,
        extra: vec![
            ("modularity", Value::Float(q)),
            (
                "modularities",
                Value::List(
                    run.modularities
                        .iter()
                        .map(|x| Value::Float(*x))
                        .collect::<Vec<_>>()
                        .into(),
                ),
            ),
            ("ranLevels", Value::Int(run.levels.len() as i64)),
            ("communityCount", Value::Int(count(&last))),
            ("communityDistribution", size_distribution(&last, r.sched)?),
            ("didConverge", Value::Bool(run.converged)),
            ("nodeCount", Value::Int(n as i64)),
        ],
    })
}

fn run_louvain(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => louvain(p, r))
}

/// GDS `LouvainBaseConfig.validate`, `LeidenBaseConfig.validate`.
fn check_levels_config(r: &Run<'_, '_>) -> Result<(), Error> {
    if r.cfg.bool("includeIntermediateCommunities") && r.cfg.bool("consecutiveIds") {
        return Err(Error::new(
            codes::C22N11,
            "invalid argument: includeIntermediateCommunities and consecutiveIds cannot be combined",
        ));
    }
    Ok(())
}

fn louvain<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    check_levels_config(r)?;
    let n = p.node_count();
    let net = Net::of(p, r.mem, weighted(r), None)?;
    // The maps of `initial` and of the output (`kept`, `ids`): at most one
    // B-tree entry per node in each.
    r.mem.grow(n * (24 + 2 * LEVEL_MAP_ENTRY))?;
    let max_levels = usize::try_from(r.cfg.int("maxLevels")).unwrap_or(usize::MAX);
    let rounds = usize::try_from(r.cfg.int("maxIterations")).unwrap_or(usize::MAX);
    let tolerance = r.cfg.float("tolerance");
    let mut part = initial(p, r)?;
    let mut node_of: Vec<usize> = (0..n).collect();
    let mut net = net;
    let mut levels = Vec::new();
    let mut modularities = Vec::new();
    let mut converged = false;
    let mut sched = r.sched.resized(net.len());
    let mut row_bytes = 0;
    while levels.len() < max_levels {
        r.mem.check_now()?;
        r.mem.grow(level_bytes(n, net.len()))?;
        reserve_rows(r.mem, &net, &sched, &mut row_bytes)?;
        let (_, moved, _) = local_move(&net, &sched, &mut part, 1.0, rounds, tolerance)?;
        let c = renumber(&mut part, r.sched)?;
        if !moved && !levels.is_empty() {
            converged = true;
            break;
        }
        let q = net.modularity(&part, 1.0, r.sched)?;
        let membership: Vec<usize> = node_of.iter().map(|v| part[*v]).collect();
        let gain = q - modularities.last().copied().unwrap_or(f64::NEG_INFINITY);
        trace!("level", "{} {membership:?}", levels.len());
        levels.push(membership);
        modularities.push(q);
        if c == net.len() || gain < tolerance {
            converged = true;
            break;
        }
        for v in &mut node_of {
            *v = part[*v];
        }
        net = net.aggregate(r.mem, &part, c)?;
        part = (0..c).collect();
        sched = r.sched.resized(c);
    }
    level_output(
        p,
        r,
        Levels {
            levels,
            modularities,
            converged,
        },
    )
}

fn run_leiden(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => leiden(p, r))
}

fn leiden<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    check_levels_config(r)?;
    let n = p.node_count();
    let mut net = Net::of(p, r.mem, weighted(r), None)?;
    // As for ALG-061.
    r.mem.grow(n * (32 + 2 * LEVEL_MAP_ENTRY))?;
    let max_levels = usize::try_from(r.cfg.int("maxLevels")).unwrap_or(usize::MAX);
    let gamma = r.cfg.float("gamma");
    let theta = r.cfg.float("theta");
    let tolerance = r.cfg.float("tolerance");
    let seed = r.cfg.seed();
    let mut part = initial(p, r)?;
    let mut node_of: Vec<usize> = (0..n).collect();
    let mut levels = Vec::new();
    let mut modularities = Vec::new();
    let mut converged = false;
    let mut sched = r.sched.resized(net.len());
    let rounds = usize::MAX;
    let mut row_bytes = 0;
    while levels.len() < max_levels {
        // With the refinement's lists of members and per-member arrays.
        r.mem
            .grow(level_bytes(n, net.len()) + net.len() * 8 * size_of::<usize>())?;
        reserve_rows(r.mem, &net, &sched, &mut row_bytes)?;
        r.mem.check_now()?;
        let (_, moved, _) = local_move(&net, &sched, &mut part, gamma, rounds, 0.0)?;
        let c = renumber(&mut part, r.sched)?;
        if !moved && !levels.is_empty() {
            converged = true;
            break;
        }
        let q = net.modularity(&part, gamma, r.sched)?;
        let gain = q - modularities.last().copied().unwrap_or(f64::NEG_INFINITY);
        levels.push(node_of.iter().map(|v| part[*v]).collect::<Vec<usize>>());
        trace!(
            "level",
            "{} {:?}",
            levels.len() - 1,
            levels[levels.len() - 1]
        );
        modularities.push(q);
        if gain < tolerance && levels.len() > 1 {
            converged = true;
            break;
        }
        let refined = refine(&net, &sched, &part, c, gamma, theta, seed, levels.len() - 1)?;
        let mut refined = refined;
        let rc = renumber(&mut refined, r.sched)?;
        trace!("refine", "{} {refined:?}", levels.len() - 1);
        if rc == net.len() {
            converged = true;
            break;
        }
        let mut next = vec![0usize; rc];
        for v in 0..net.len() {
            next[refined[v]] = part[v];
        }
        for v in &mut node_of {
            *v = refined[*v];
        }
        net = net.aggregate(r.mem, &refined, rc)?;
        part = next;
        sched = r.sched.resized(rc);
    }
    level_output(
        p,
        r,
        Levels {
            levels,
            modularities,
            converged,
        },
    )
}

/// The refined partition of `part`'s `count` communities (module
/// documentation): each community refined alone, by blocks of
/// communities; returns a label per node of `net`.
#[allow(clippy::too_many_arguments, reason = "the parts of one refinement")]
fn refine(
    net: &Net,
    sched: &Sched,
    part: &[usize],
    count: usize,
    gamma: f64,
    theta: f64,
    seed: u64,
    level: usize,
) -> Result<Vec<usize>, Error> {
    let mut members: Vec<Vec<usize>> = vec![Vec::new(); count];
    for v in 0..net.len() {
        members[part[v]].push(v);
    }
    let res = gamma / net.two_m;
    let by_community = sched.resized(count);
    let members = &members;
    let parts = by_community.map(|_, range| {
        // One community may hold most of the net.
        let mut pace = Pace::new(&by_community);
        range
            .map(|c| {
                let mut g = rng(seed, 0);
                g.set_stream(((level as u64) << 40) | c as u64);
                subnetwork_clustering(net, part, &members[c], res, theta, &mut g, &mut pace)
            })
            .collect::<Vec<_>>()
    })?;
    let mut out = vec![0usize; net.len()];
    for (c, local) in parts.into_iter().flatten().enumerate() {
        for (i, v) in members[c].iter().enumerate() {
            // Labels unique across communities: the first member's index
            // in `net` of the refined cluster.
            out[*v] = members[c][local[i]];
        }
    }
    Ok(out)
}

/// network_partitions' `subnetwork_clustering` on the members of one
/// community (module documentation): the cluster of each member, as an
/// index into `members`. The rows of the subnetwork are read as the nodes
/// are visited, one at a time, not copied first: the entries are the same,
/// in the same order. `pace` stopping leaves the clusters unfinished.
fn subnetwork_clustering<G: Gate>(
    net: &Net,
    part: &[usize],
    members: &[usize],
    res: f64,
    randomness: f64,
    rng: &mut rand::rngs::ChaCha8Rng,
    pace: &mut Pace<G>,
) -> Vec<usize> {
    let len = members.len();
    let mut clustering: Vec<usize> = (0..len).collect();
    if len == 1 || !pace.go(len) {
        return clustering;
    }
    let local = |v: usize| members.binary_search(&v).ok();
    let c0 = part[members[0]];
    let mut row: Vec<(usize, f64)> = Vec::new();
    let mut order: Vec<usize> = (0..len).collect();
    for i in 0..len {
        let j = rng.random_range(0..len);
        order.swap(i, j);
    }
    let node_weight: Vec<f64> = members.iter().map(|v| net.k[*v]).collect();
    let mut cluster_weights = node_weight.clone();
    let mut external = node_weight.clone();
    let total: f64 = node_weight.iter().sum();
    let mut singleton = vec![true; len];
    let mut nb_weights = vec![0.0f64; len];
    let mut neighbouring: Vec<usize> = Vec::new();
    let mut summed: Vec<f64> = Vec::new();
    for &node in &order {
        if !pace.go(1) {
            return clustering;
        }
        let threshold = cluster_weights[node] * (total - cluster_weights[node]) * res;
        if !(singleton[node] && external[node] >= threshold) {
            continue;
        }
        for c in &neighbouring {
            nb_weights[*c] = 0.0;
        }
        neighbouring.clear();
        neighbouring.push(node);
        summed.clear();
        cluster_weights[node] = 0.0;
        external[node] = 0.0;
        if !pace.go(net.degree(members[node])) {
            return clustering;
        }
        row.clear();
        row.extend(
            net.adj(members[node])
                .filter(|(u, _)| part[*u] == c0)
                .filter_map(|(u, w)| local(u).map(|i| (i, w))),
        );
        for (u, w) in &row {
            let c = clustering[*u];
            if nb_weights[c] == 0.0 {
                neighbouring.push(c);
            }
            nb_weights[c] += w;
        }
        // best_cluster_for_node.
        let mut best = node;
        let mut max_qvi = 0.0f64;
        let mut total_adjusted = 0.0f64;
        for &c in &neighbouring {
            if external[c] >= cluster_weights[c] * (total - cluster_weights[c]) * res {
                let qvi = nb_weights[c] - node_weight[node] * cluster_weights[c] * res;
                if qvi > max_qvi {
                    best = c;
                    max_qvi = qvi;
                }
                if qvi >= 0.0 {
                    total_adjusted += approximate_exponent(qvi / randomness);
                }
            }
            if !total_adjusted.is_nan() {
                summed.push(total_adjusted);
            }
            nb_weights[c] = 0.0;
        }
        let chosen = if total_adjusted.is_finite() {
            let x = total_adjusted * rng.random::<f64>();
            let at = match summed.binary_search_by(|probe| probe.total_cmp(&x)) {
                Ok(i) | Err(i) => i,
            };
            neighbouring[at.min(neighbouring.len() - 1)]
        } else {
            best
        };
        cluster_weights[chosen] += node_weight[node];
        for (u, w) in &row {
            if clustering[*u] == chosen {
                external[chosen] -= w;
            } else {
                external[chosen] += w;
            }
        }
        if chosen != node {
            clustering[node] = chosen;
            singleton[chosen] = false;
        }
    }
    // Labels as the first member of each cluster.
    let mut first: BTreeMap<usize, usize> = BTreeMap::new();
    clustering
        .iter()
        .enumerate()
        .map(|(i, c)| *first.entry(*c).or_insert(i))
        .collect()
}

/// network_partitions' `approximate_exponent`.
fn approximate_exponent(x: f64) -> f64 {
    if x < -256.0 {
        0.0
    } else {
        let mut y = 1.0 + x / 256.0;
        for _ in 0..8 {
            y *= y;
        }
        y
    }
}

fn run_modularity_optimization(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => {
        let n = p.node_count();
        let net = Net::of(p, r.mem, weighted(r), None)?;
        // The partition twice, and the maps of `initial`, of the local move
        // and of the output.
        r.mem.grow(n * 16 + level_bytes(n, n))?;
        let mut part = initial(p, r)?;
        let rounds = usize::try_from(r.cfg.int("maxIterations")).unwrap_or(usize::MAX);
        let tolerance = r.cfg.float("tolerance");
        let sched = r.sched.resized(n);
        reserve_rows(r.mem, &net, &sched, &mut 0)?;
        let (ran, _, stopped) = local_move(&net, &sched, &mut part, 1.0, rounds, tolerance)?;
        let q = net.modularity(&part, 1.0, r.sched)?;
        let rows = partition_rows(p, r, &part)?;
        Ok(Output::Rows {
            rows,
            extra: vec![
                ("nodes", Value::Int(n as i64)),
                ("didConverge", Value::Bool(stopped)),
                ("ranIterations", Value::Int(ran as i64)),
                ("modularity", Value::Float(q)),
                ("communityCount", Value::Int(count(&part))),
                ("communityDistribution", size_distribution(&part, r.sched)?),
            ],
        })
    })
}

fn run_label_propagation(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => label_propagation(p, r))
}

fn label_propagation<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    let w = weighted(r);
    let graphalytics = r.cfg.graphalytics();
    if graphalytics && (w || r.cfg.has("nodeWeightProperty")) {
        return Err(Error::new(
            codes::C22N11,
            "invalid argument: semantics GRAPHALYTICS takes neither relationshipWeightProperty \
             nor nodeWeightProperty",
        ));
    }
    // Each worker buffers one node's neighbourhood at a time, as large as
    // the largest degree (rmp #159): the labels under Graphalytics'
    // semantics; the votes (label, position, weight), the tally and the
    // tied labels otherwise, with the updates of a class (one per node).
    // Reserved before the colouring's graph, whose build peak the workers'
    // buffers come on top of in the memory check (`mem_check`).
    let widest = (0..n).map(|v| p.out_degree(v)).max().unwrap_or(0);
    if graphalytics {
        r.sched
            .reduce_workers(r.mem, 0, widest * size_of::<i64>())?;
    } else {
        r.sched.reduce_workers(
            r.mem,
            n * size_of::<(usize, i64)>(),
            widest * (size_of::<(i64, usize, f64)>() + size_of::<(i64, f64)>() + size_of::<i64>()),
        )?;
    }
    let classes = if graphalytics {
        r.mem.grow(n * 24)?;
        Vec::new()
    } else {
        let net = Net::of(p, r.mem, false, None)?;
        r.mem.grow(n * 24)?;
        net.colours(r.sched)?
    };
    let seeded = r.cfg.has("seedProperty");
    let node_weight: Option<usize> = r.cfg.has("nodeWeightProperty").then(|| usize::from(seeded));
    // Labels are element identifiers (or seed values) as `u64` bits of
    // an `i64`, compared as `i64`.
    let mut pace = Pace::new(r.sched);
    let mut label: Vec<i64> = (0..n)
        .map(|v| {
            pace.step(1)?;
            Ok(if seeded {
                let s = p.node_prop(0, v);
                if s.is_nan() {
                    p.id(v).cast_signed()
                } else {
                    s as i64
                }
            } else {
                p.id(v).cast_signed()
            })
        })
        .collect::<Result<_, Error>>()?;
    let rounds = r.cfg.int("maxIterations").cast_unsigned();
    let sched = r.sched;
    let mut ran = 0u64;
    let mut converged = false;
    trace!("colours", "{classes:?}");
    if graphalytics {
        (ran, converged) = synchronous_rounds(p, sched, &mut label, rounds, widest)?;
    }
    while !graphalytics && ran < rounds {
        r.mem.check_now()?;
        ran += 1;
        let round = ran.rotate_left(48);
        let mut changed = 0usize;
        // The class index is read by the test trace only.
        #[cfg_attr(not(test), allow(clippy::unused_enumerate_index))]
        for (_ci, class) in classes.iter().enumerate() {
            let current = &label;
            let updates = sched.map(|_, range| {
                let lo = class.partition_point(|v| *v < range.start);
                let hi = class.partition_point(|v| *v < range.end);
                let mut out = Vec::with_capacity(hi - lo);
                let mut votes: Vec<(i64, usize, f64)> = Vec::with_capacity(widest);
                let mut tally: Vec<(i64, f64)> = Vec::with_capacity(widest);
                let mut best: Vec<i64> = Vec::with_capacity(widest);
                for &v in &class[lo..hi] {
                    votes.clear();
                    votes.extend(p.out(v).enumerate().map(|(i, (u, slot))| {
                        let u = u.index();
                        let ew = if w { p.edge_prop(0, slot) } else { 1.0 };
                        let nw = node_weight.map_or(1.0, |i| p.node_prop(i, u));
                        (current[u], i, ew * nw)
                    }));
                    if votes.is_empty() {
                        continue;
                    }
                    // By label, then edge order: the order of a stable sort
                    // by label, without its scratch buffer, so the weights
                    // of a label add up in edge order.
                    votes.sort_unstable_by_key(|x| (x.0, x.1));
                    tally.clear();
                    for &(l, _, x) in &votes {
                        match tally.last_mut() {
                            Some(t) if t.0 == l => t.1 += x,
                            _ => tally.push((l, x)),
                        }
                    }
                    let max = tally.iter().map(|t| t.1).fold(f64::NEG_INFINITY, f64::max);
                    best.clear();
                    best.extend(tally.iter().filter(|t| t.1 == max).map(|t| t.0));
                    if best.contains(&current[v]) {
                        continue;
                    }
                    // `best` is empty when every label weighs NaN (missing
                    // weights): the node keeps its label (module
                    // documentation).
                    let Some(pick) = best.iter().copied().min_by_key(|l| {
                        (
                            mix(l.cast_unsigned() ^ (v as u64).rotate_left(32) ^ round),
                            *l,
                        )
                    }) else {
                        continue;
                    };
                    out.push((v, pick));
                }
                out
            })?;
            trace!(
                "class",
                "{ran} {_ci} {:?}",
                updates.iter().flatten().collect::<Vec<_>>()
            );
            for (v, l) in updates.into_iter().flatten() {
                label[v] = l;
                changed += 1;
            }
        }
        trace!("round", "{ran} {label:?}");
        if changed == 0 {
            converged = true;
            break;
        }
    }
    // The communities, numbered 0, 1, … in order of first appearance
    // (`consecutiveIds`), with their sizes, from arrays of at most `n`
    // entries reserved first (rmp #159): the sorted distinct labels, their
    // numbers, the numbering and the sizes (sorted in place for
    // `communityDistribution`).
    r.mem.grow(n * 4 * size_of::<usize>())?;
    let mut distinct = label.clone();
    distinct.sort_unstable();
    distinct.dedup();
    let mut number = vec![usize::MAX; distinct.len()];
    let mut communities = 0;
    let parts: Vec<usize> = label
        .iter()
        .map(|l| {
            pace.step(1)?;
            let Ok(i) = distinct.binary_search(l) else {
                unreachable!("every label is among the distinct labels")
            };
            if number[i] == usize::MAX {
                number[i] = communities;
                communities += 1;
            }
            Ok(number[i])
        })
        .collect::<Result<_, Error>>()?;
    drop((distinct, number));
    let mut sizes = vec![0i64; communities];
    for c in &parts {
        sizes[*c] += 1;
    }
    let min = min_community_size(r);
    let consecutive = r.cfg.bool("consecutiveIds");
    let mut rows = OutRows::new();
    for v in 0..n {
        if usize::try_from(sizes[parts[v]]).unwrap_or(usize::MAX) >= min {
            let id = if consecutive {
                parts[v] as i64
            } else {
                label[v]
            };
            r.emit(
                &mut rows,
                vec![Value::Int(p.id(v).cast_signed()), Value::Int(id)],
            )?;
        }
    }
    Ok(Output::Rows {
        rows,
        extra: vec![
            ("ranIterations", Value::Int(ran as i64)),
            ("didConverge", Value::Bool(converged)),
            ("communityCount", Value::Int(communities as i64)),
            ("communityDistribution", distribution(sizes)),
        ],
    })
}

/// The synchronous rounds of label propagation under `semantics:
/// 'GRAPHALYTICS'` (module documentation), at most `rounds`; `label` holds
/// the final labels. `widest` is the largest out-degree, the capacity of
/// each block's vote buffer, reserved by the caller. Returns
/// `ranIterations` and `didConverge`.
fn synchronous_rounds<I: Ix>(
    p: &DiskProjection<I>,
    sched: &Sched,
    label: &mut Vec<i64>,
    rounds: u64,
    widest: usize,
) -> Result<(u64, bool), Error> {
    let mut next = vec![0i64; label.len()];
    let mut ran = 0u64;
    while ran < rounds {
        ran += 1;
        let current = &**label;
        let changed = sched.fill(&mut next, |_, range, out| {
            let mut changed = false;
            let mut votes: Vec<i64> = Vec::with_capacity(widest);
            for (o, v) in out.iter_mut().zip(range) {
                votes.clear();
                votes.extend(p.out(v).map(|(u, _)| current[u.index()]));
                votes.sort_unstable();
                // The most frequent label, the smallest on a tie: in
                // ascending order only a strictly greater count replaces
                // the best (`CommunityDetectionLPJob.java:89-96`).
                let (mut best, mut best_count) = (current[v], 0usize);
                let mut i = 0;
                while i < votes.len() {
                    let l = votes[i];
                    let j = i + votes[i..].partition_point(|x| *x == l);
                    if j - i > best_count {
                        (best, best_count) = (l, j - i);
                    }
                    i = j;
                }
                *o = best;
                changed |= best != current[v];
            }
            changed
        })?;
        std::mem::swap(label, &mut next);
        trace!("round", "{ran} {label:?}");
        if !changed.contains(&true) {
            return Ok((ran, true));
        }
    }
    Ok((ran, false))
}

/// SplitMix64's finaliser (Steele, Lea and Flood, "Fast splittable
/// pseudorandom number generators", 2014): the tie-break order of label
/// propagation.
fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn run_sllpa(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => sllpa(p, r))
}

fn sllpa<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    let steps = usize::try_from(r.cfg.int("maxIterations")).unwrap_or(usize::MAX);
    let min_strength = r.cfg.float("minAssociationStrength");
    let seed = r.cfg.seed();
    // The labels, with as much again for the working copies; per node the
    // header of its labels, its written slots, its colour, its class and
    // what it hears.
    r.mem.grow(
        n.saturating_mul(steps)
            .saturating_mul(2)
            .saturating_add(n * 10)
            .saturating_mul(size_of::<usize>()),
    )?;
    // Each node's memory: one label (a node index) per superstep, its
    // own until a superstep writes it.
    let mut memory: Vec<Vec<usize>> = (0..n).map(|v| vec![v; steps]).collect();
    let sched = r.sched;
    // Per worker: the labels one node hears, and the most frequent of them.
    let mut widest = 0;
    let mut pace = Pace::new(sched);
    for v in 0..n {
        let heard = p.inc(v).count();
        pace.step(1 + heard)?;
        widest = widest.max(heard);
    }
    sched.reduce_workers(r.mem, 0, widest * 2 * size_of::<usize>())?;
    let blocks = n.div_ceil(super::sched::block_size(n));
    let gens: Vec<std::sync::Mutex<rand::rngs::ChaCha8Rng>> = (0..blocks)
        .map(|b| std::sync::Mutex::new(rng(seed, b)))
        .collect();
    let classes = Net::of(p, r.mem, false, None)?.colours(sched)?;
    // The slots each node has written.
    let mut written = vec![1usize; n];
    for step in 1..steps {
        r.mem.check_now()?;
        for class in &classes {
            let (mem_ref, done) = (&memory, &written);
            let heard = sched.map(|b, range| {
                let mut g = gens[b]
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let lo = class.partition_point(|v| *v < range.start);
                let hi = class.partition_point(|v| *v < range.end);
                let mut ls: Vec<usize> = Vec::with_capacity(widest);
                let mut best: Vec<usize> = Vec::with_capacity(widest);
                class[lo..hi]
                    .iter()
                    .map(|&v| {
                        // One label per incoming edge, drawn from the
                        // slots the speaker has written.
                        ls.clear();
                        ls.extend(p.inc(v).map(|(u, _)| {
                            let u = u.index();
                            mem_ref[u][g.random_range(0..done[u])]
                        }));
                        if ls.is_empty() {
                            return (v, None);
                        }
                        trace!("hear", "{step} {v} {ls:?}");
                        ls.sort_unstable();
                        best.clear();
                        let mut most = 0;
                        let mut i = 0;
                        while i < ls.len() {
                            let j = i + ls[i..].partition_point(|x| *x == ls[i]);
                            if j - i > most {
                                most = j - i;
                                best.clear();
                            }
                            if j - i == most {
                                best.push(ls[i]);
                            }
                            i = j;
                        }
                        // A tie is drawn from the listener's generator.
                        let l = if best.len() == 1 {
                            best[0]
                        } else {
                            best[g.random_range(0..best.len())]
                        };
                        (v, Some(l))
                    })
                    .collect::<Vec<_>>()
            })?;
            for (v, l) in heard.into_iter().flatten() {
                if let Some(l) = l {
                    memory[v][step] = l;
                }
                written[v] = step + 1;
            }
            trace!(
                "memory",
                "{step} {:?}",
                memory.iter().map(|m| m[step]).collect::<Vec<usize>>()
            );
        }
    }
    let mut rows = OutRows::new();
    let key = Arc::<str>::from("communityIds");
    let mut pace = Pace::new(sched);
    for (v, slots) in memory.iter().enumerate() {
        pace.step(steps)?;
        let mut m = slots.clone();
        m.sort_unstable();
        let mut kept: Vec<(usize, usize)> = Vec::new();
        let mut i = 0;
        while i < m.len() {
            let j = i + m[i..].partition_point(|x| *x == m[i]);
            if (j - i) as f64 / m.len() as f64 > min_strength {
                kept.push((j - i, m[i]));
            }
            i = j;
        }
        // The strongest label first, then by index.
        kept.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let ids: Vec<Value> = kept
            .iter()
            .map(|(_, l)| Value::Int(p.id(*l).cast_signed()))
            .collect();
        let values = Value::Record(vec![(key.clone(), Value::List(ids.into()))].into());
        r.emit(&mut rows, vec![Value::Int(p.id(v).cast_signed()), values])?;
    }
    Ok(Output::Rows {
        rows,
        extra: vec![
            ("ranIterations", Value::Int(steps as i64)),
            ("didConverge", Value::Bool(false)),
        ],
    })
}

fn run_max_k_cut(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => max_k_cut(p, r))
}

/// The rows of a weighted undirected graph as the k-cut passes read them:
/// [`Net`], or an in-memory adjacency in the tests.
pub(super) trait CutRows {
    /// The number of nodes.
    fn nodes(&self) -> usize;
    /// The neighbours of `v` with their weights, in row order.
    fn row(&self, v: usize) -> impl Iterator<Item = (usize, f64)> + '_;
}

impl CutRows for Net {
    fn nodes(&self) -> usize {
        self.len()
    }

    fn row(&self, v: usize) -> impl Iterator<Item = (usize, f64)> + '_ {
        self.adj(v)
    }
}

/// The weight of the edges of `net` whose ends are in different
/// communities, each pair once.
///
/// # Errors
///
/// The error of the status check `check`, run every [`PACE`] entries.
fn cut(
    net: &impl CutRows,
    part: &[usize],
    check: &dyn Fn() -> Result<(), Error>,
) -> Result<f64, Error> {
    let mut x = 0.0;
    let mut work = 0;
    for u in 0..net.nodes() {
        work += 1;
        if work >= PACE {
            work = 0;
            check()?;
        }
        for (v, w) in net.row(u) {
            work += 1;
            if u < v && part[u] != part[v] {
                x += w;
            }
        }
    }
    Ok(x)
}

/// The best move of `v` in `part` over `k` communities: (gain, target
/// community), the gain summed over `v`'s row in row order. `to` is a
/// buffer of `k` elements, cleared here.
fn best_move_of(net: &impl CutRows, to: &mut [f64], part: &[usize], v: usize) -> (f64, usize) {
    to.fill(0.0);
    for (u, w) in net.row(v) {
        to[part[u]] += w;
    }
    best_of(to, part[v])
}

/// The best move from community `own` given the weight `to` holds to each
/// community ([`best_move_of`]).
fn best_of(to: &[f64], own: usize) -> (f64, usize) {
    let mut b = (f64::NEG_INFINITY, own);
    for (c, x) in to.iter().enumerate() {
        if c != own && to[own] - x > b.0 {
            b = (to[own] - x, c);
        }
    }
    b
}

/// `a + b` rounded up: at least the exact sum ([`refine_cut`] bounds).
fn add_up(a: f64, b: f64) -> f64 {
    (a + b).next_up()
}

/// Bytes per node that [`refine_cut`] holds: a lock flag, a key, an error
/// bound, a stale flag, a target and the node's heap slot and position.
pub(super) const REFINE_NODE_BYTES: usize = 1 + 8 + 8 + 1 + 8 + 8 + 8;

/// A max-heap of nodes with one entry per node, ordered by key, then by
/// the smaller node first, with increase and decrease of a key in place
/// ([`refine_cut`]): the order of the eager pass's `BinaryHeap` of moves,
/// whose stale entries it skipped, with n entries instead of one per
/// recomputed gain.
struct NodeHeap {
    heap: Vec<usize>,
    /// The position of each node in `heap`; `usize::MAX` when absent.
    pos: Vec<usize>,
}

impl NodeHeap {
    fn new(n: usize) -> NodeHeap {
        NodeHeap {
            heap: Vec::with_capacity(n),
            pos: vec![usize::MAX; n],
        }
    }

    /// Whether `a` comes out before `b`.
    fn before(key: &[f64], a: usize, b: usize) -> bool {
        match key[a].total_cmp(&key[b]) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => a < b,
        }
    }

    fn swap(&mut self, i: usize, j: usize) {
        self.heap.swap(i, j);
        self.pos[self.heap[i]] = i;
        self.pos[self.heap[j]] = j;
    }

    fn up(&mut self, key: &[f64], mut i: usize) {
        while i > 0 {
            let p = (i - 1) / 2;
            if !Self::before(key, self.heap[i], self.heap[p]) {
                break;
            }
            self.swap(i, p);
            i = p;
        }
    }

    fn down(&mut self, key: &[f64], mut i: usize) {
        loop {
            let (l, r) = (2 * i + 1, 2 * i + 2);
            let mut top = i;
            if l < self.heap.len() && Self::before(key, self.heap[l], self.heap[top]) {
                top = l;
            }
            if r < self.heap.len() && Self::before(key, self.heap[r], self.heap[top]) {
                top = r;
            }
            if top == i {
                return;
            }
            self.swap(i, top);
            i = top;
        }
    }

    /// Inserts `v`, or moves it after its key changed.
    fn set(&mut self, key: &[f64], v: usize) {
        match self.pos[v] {
            usize::MAX => {
                self.pos[v] = self.heap.len();
                self.heap.push(v);
                self.up(key, self.heap.len() - 1);
            }
            i => {
                self.up(key, i);
                self.down(key, self.pos[v]);
            }
        }
    }

    fn pop(&mut self, key: &[f64]) -> Option<usize> {
        let top = *self.heap.first()?;
        let last = self.heap.len() - 1;
        self.swap(0, last);
        self.heap.pop();
        self.pos[top] = usize::MAX;
        if !self.heap.is_empty() {
            self.down(key, 0);
        }
        Some(top)
    }
}

/// One Fiduccia-Mattheyses pass over a k-cut (module documentation):
/// every node moves once, the best move first even when it loses, then
/// the best prefix of the moves is kept if it strictly increases the cut
/// weight as [`cut`] recomputes it; returns whether it did (otherwise
/// nothing changes). The summed gains alone do not decide it: rounding
/// can make them positive for a prefix that leaves the cut unchanged
/// (rmp #209).
///
/// **Lazy gains** (rmp #242). The pass is the one that recomputes the best
/// move of every unlocked neighbour of a moved node over the neighbour's
/// row, a gain summed in row order, but it recomputes a gain only when
/// its node reaches the top of the heap: a node whose neighbour moved is
/// marked stale and keyed by an upper bound of its gain, its last
/// computed gain plus twice the absolute weight of each edge to a moved
/// neighbour (a move changes two of its community sums by that weight)
/// plus twice a bound of the rounding of two row sums, `2 (deg + 2) ε Σ|w|`
/// (Higham, *Accuracy and Stability of Numerical Algorithms*, 2nd ed.,
/// §4.2: a recursive sum of `d` terms errs by at most `γ_{d-1} Σ|w|`),
/// every addition rounded up; a bound that is not finite is `+∞`. A stale
/// node popped is recomputed and put back with its gain; a fresh node
/// popped is the node the eager pass pops, with the same gain and target:
/// every other node's key is at least its gain and the heap orders by
/// (key, smaller node first), so no node with a greater gain, or an equal
/// gain and a smaller index, remains below it; and a gain depends only on
/// the communities of the node and of its neighbours, unchanged since its
/// computation. This is the lazy evaluation of CELF (Leskovec et al., KDD
/// 2007, §4.1) with bounds instead of submodularity. The heap holds one
/// entry per node ([`NodeHeap`]). Per move, the eager pass read the row of
/// every unlocked neighbour (degree² entries; 106.6 M spill reads in 120 s
/// on the kgs dev prefix, rmp #240 FINDING); this one reads the moved
/// node's row and the rows of the stale nodes that reach the top.
///
/// # Errors
///
/// The statement's status check (25N14), run first, then every [`PACE`]
/// entries while the rows are read in node order, and per node whose best
/// move is computed or that moves: a pass on the kgs dev prefix ran
/// 104-226 s past a time limit between two checks (rmp #223).
pub(super) fn refine_cut(
    net: &Net,
    mem: &Mem<'_>,
    part: &mut [usize],
    k: usize,
    min: usize,
) -> Result<bool, Error> {
    refine_cut_on(net, &|| mem.check_now(), part, k, min)
}

/// [`refine_cut`] over any [`CutRows`], with the status check `check`.
pub(super) fn refine_cut_on(
    net: &impl CutRows,
    check: &dyn Fn() -> Result<(), Error>,
    part: &mut [usize],
    k: usize,
    min: usize,
) -> Result<bool, Error> {
    let n = net.nodes();
    check()?;
    let before = cut(net, part, check)?;
    let mut sizes = vec![0usize; k];
    for c in part.iter() {
        sizes[*c] += 1;
    }
    // PERF: one buffer for every gain of the pass (rmp #241: 22.06 M
    // allocations in 120 s on the kgs dev prefix).
    let mut to = vec![0.0f64; k];
    let mut locked = vec![false; n];
    // Each node's key: its gain, or an upper bound of it while `stale`;
    // its target community while fresh.
    let mut key = vec![f64::NEG_INFINITY; n];
    let mut target = vec![0usize; n];
    let mut stale = vec![false; n];
    // Twice the rounding bound of each node's gains; `+∞` when a weight of
    // its row is not finite.
    let mut err = vec![0.0f64; n];
    let mut heap = NodeHeap::new(n);
    let mut work = 0;
    for v in 0..n {
        if work >= PACE {
            work = 0;
            check()?;
        }
        // One read of the row: the gain as `best_move_of` sums it, and the
        // row's degree and absolute weight for the rounding bound.
        let (mut d, mut abs) = (0usize, 0.0f64);
        to.fill(0.0);
        for (u, w) in net.row(v) {
            to[part[u]] += w;
            d += 1;
            abs += w.abs();
        }
        work += 1 + k + d;
        let e = 4.0 * (d as f64 + 2.0) * f64::EPSILON * abs;
        err[v] = if e.is_finite() {
            e.next_up()
        } else {
            f64::INFINITY
        };
        (key[v], target[v]) = best_of(&to, part[v]);
        heap.set(&key, v);
    }
    // A node moves at most once.
    let mut moves: Vec<(usize, usize)> = Vec::with_capacity(n);
    let (mut total, mut best_total, mut best_len) = (0.0f64, 0.0f64, 0usize);
    while let Some(v) = heap.pop(&key) {
        if stale[v] {
            check()?;
            (key[v], target[v]) = best_move_of(net, &mut to, part, v);
            stale[v] = false;
            heap.set(&key, v);
            continue;
        }
        let (g, c) = (key[v], target[v]);
        if c == part[v] || !g.is_finite() {
            continue;
        }
        let own = part[v];
        if sizes[own] <= min {
            locked[v] = true;
            continue;
        }
        sizes[own] -= 1;
        sizes[c] += 1;
        part[v] = c;
        locked[v] = true;
        moves.push((v, own));
        total += g;
        if total > best_total {
            best_total = total;
            best_len = moves.len();
        }
        // One check per move.
        check()?;
        for (u, w) in net.row(v) {
            if locked[u] {
                continue;
            }
            let mut b = if stale[u] {
                key[u]
            } else {
                add_up(key[u], err[u])
            };
            b = add_up(b, 2.0 * w.abs());
            if !b.is_finite() || !key[u].is_finite() {
                b = f64::INFINITY;
            }
            stale[u] = true;
            key[u] = b;
            heap.set(&key, u);
        }
    }
    for (v, own) in moves.drain(best_len..).rev() {
        part[v] = own;
    }
    if best_len == 0 {
        return Ok(false);
    }
    if cut(net, part, check)? > before {
        return Ok(true);
    }
    for (v, own) in moves.drain(..).rev() {
        part[v] = own;
    }
    Ok(false)
}

/// The eager pass of commit `e46627c`, which recomputes every unlocked
/// neighbour's best move per move: the oracle [`refine_cut_on`] must
/// equal (tests).
#[cfg(test)]
pub(super) fn refine_cut_eager(
    net: &impl CutRows,
    part: &mut [usize],
    k: usize,
    min: usize,
) -> bool {
    use std::collections::BinaryHeap;
    let n = net.nodes();
    let cut = |part: &[usize]| cut(net, part, &|| Ok(())).expect("no check");
    let before = cut(part);
    let mut sizes = vec![0usize; k];
    for c in part.iter() {
        sizes[*c] += 1;
    }
    let mut to = vec![0.0f64; k];
    #[derive(PartialEq)]
    struct Move(f64, usize, usize, u64);
    impl Eq for Move {}
    impl PartialOrd for Move {
        fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(o))
        }
    }
    impl Ord for Move {
        fn cmp(&self, o: &Self) -> std::cmp::Ordering {
            self.0.total_cmp(&o.0).then(o.1.cmp(&self.1))
        }
    }
    let mut version = vec![0u64; n];
    let mut locked = vec![false; n];
    let mut heap: BinaryHeap<Move> = BinaryHeap::with_capacity(n);
    for v in 0..n {
        let (g, c) = best_move_of(net, &mut to, part, v);
        heap.push(Move(g, v, c, 0));
    }
    let mut moves: Vec<(usize, usize)> = Vec::new();
    let (mut total, mut best_total, mut best_len) = (0.0f64, 0.0f64, 0usize);
    while let Some(Move(g, v, c, ver)) = heap.pop() {
        if locked[v] || ver != version[v] || c == part[v] || !g.is_finite() {
            continue;
        }
        let own = part[v];
        if sizes[own] <= min {
            locked[v] = true;
            continue;
        }
        sizes[own] -= 1;
        sizes[c] += 1;
        part[v] = c;
        locked[v] = true;
        moves.push((v, own));
        total += g;
        if total > best_total {
            best_total = total;
            best_len = moves.len();
        }
        for (u, _) in net.row(v) {
            if !locked[u] {
                version[u] += 1;
                let (g, c) = best_move_of(net, &mut to, part, u);
                heap.push(Move(g, u, c, version[u]));
            }
        }
    }
    for (v, own) in moves.drain(best_len..).rev() {
        part[v] = own;
    }
    if best_len == 0 {
        return false;
    }
    if cut(part) > before {
        return true;
    }
    for (v, own) in moves.drain(..).rev() {
        part[v] = own;
    }
    false
}

/// Fiduccia-Mattheyses passes over `part` while one strictly increases
/// the cut ([`refine_cut`]), the statement's status checked before each;
/// each kept pass is traced if `traced` (the test trace).
///
/// # Errors
///
/// The status check's error (25N14).
fn refine_cuts(
    net: &Net,
    mem: &Mem<'_>,
    part: &mut [usize],
    k: usize,
    min: usize,
    traced: bool,
) -> Result<(), Error> {
    loop {
        mem.check_now()?;
        if !refine_cut(net, mem, part, k, min)? {
            return Ok(());
        }
        if traced {
            trace!("fm", "{part:?}");
        }
    }
}

/// Local search of a k-cut (module documentation).
fn cut_search(
    net: &Net,
    sched: &Sched,
    classes: &[Vec<usize>],
    part: &mut [usize],
    k: usize,
    min: usize,
) -> Result<(), Error> {
    let mut sizes = vec![0usize; k];
    for c in part.iter() {
        sizes[*c] += 1;
    }
    loop {
        let mut moved = 0;
        for class in classes {
            let snapshot = &*part;
            let moves = sched.map(|_, range| {
                let lo = class.partition_point(|v| *v < range.start);
                let hi = class.partition_point(|v| *v < range.end);
                let mut out = Vec::with_capacity(hi - lo);
                let mut to = vec![0.0f64; k];
                for &v in &class[lo..hi] {
                    to.fill(0.0);
                    for (u, w) in net.adj(v) {
                        to[snapshot[u]] += w;
                    }
                    let own = snapshot[v];
                    let mut best = (0.0, own);
                    for (c, x) in to.iter().enumerate() {
                        let gain = to[own] - x;
                        if c != own && gain > best.0 {
                            best = (gain, c);
                        }
                    }
                    if best.1 != own {
                        out.push((v, best.1));
                    }
                }
                out
            })?;
            for (v, c) in moves.into_iter().flatten() {
                let own = part[v];
                if sizes[own] <= min {
                    continue;
                }
                sizes[own] -= 1;
                sizes[c] += 1;
                part[v] = c;
                moved += 1;
            }
        }
        if moved == 0 {
            return Ok(());
        }
    }
}

fn max_k_cut<I: Ix>(p: &DiskProjection<I>, r: &mut Run<'_, '_>) -> Result<Output, Error> {
    let n = p.node_count();
    let k = usize::try_from(r.cfg.int("k")).unwrap_or(usize::MAX);
    if k > 127 {
        // GDS `ApproxMaxKCutBaseConfig.k`: at most `Byte.MAX_VALUE`.
        return Err(Error::new(
            codes::C22N11,
            "invalid argument: k must be at most 127",
        ));
    }
    let restarts = usize::try_from(r.cfg.int("iterations")).unwrap_or(usize::MAX);
    let order = usize::try_from(r.cfg.int("vnsMaxNeighborhoodOrder")).unwrap_or(0);
    let min = match r.cfg.get("minCommunitySize") {
        Value::Int(m) => usize::try_from(*m).unwrap_or(usize::MAX),
        _ => 0,
    };
    if k.saturating_mul(min) > n {
        return Err(Error::new(
            codes::C22N11,
            "invalid argument: k communities of minCommunitySize nodes need more nodes",
        ));
    }
    let seed = r.cfg.seed();
    let net = Net::of(p, r.mem, weighted(r), None)?;
    // The best and the current partition, the order, the colouring and its
    // classes, and the moves of a class or of a refinement.
    r.mem.grow(n * (72 + REFINE_NODE_BYTES))?;
    let sched = r.sched;
    let classes = net.colours(sched)?;
    let mut pace = Pace::new(sched);
    // The construction and the perturbations are sequential: one
    // generator, stream 0 (TS-25 Randomness, one worker).
    let mut g = rng(seed, 0);
    let mut best: Option<(f64, Vec<usize>)> = None;
    for _ in 0..restarts {
        r.mem.check_now()?;
        // GRASP construction: nodes in a random order, each into the
        // community holding the least weight of its placed neighbours.
        let mut perm: Vec<usize> = (0..n).collect();
        for i in 0..n {
            pace.step(1)?;
            let j = g.random_range(i..n);
            perm.swap(i, j);
        }
        trace!("perm", "{perm:?}");
        let mut part = vec![usize::MAX; n];
        let mut to = vec![0.0f64; k];
        for &v in &perm {
            pace.step(k + net.degree(v))?;
            to.fill(0.0);
            for (u, w) in net.adj(v) {
                if part[u] != usize::MAX {
                    to[part[u]] += w;
                }
            }
            let mut c = 0;
            for (i, x) in to.iter().enumerate() {
                if *x < to[c] {
                    c = i;
                }
            }
            part[v] = c;
        }
        // Meet `minCommunitySize`: move nodes, from the largest
        // communities, in node order, into the smallest.
        let mut sizes = vec![0usize; k];
        for c in &part {
            sizes[*c] += 1;
        }
        for slot in part.iter_mut() {
            pace.step(k)?;
            let (small, s) = sizes
                .iter()
                .enumerate()
                .min_by_key(|(c, s)| (**s, *c))
                .map(|(c, s)| (c, *s))
                .unwrap_or((0, 0));
            if s >= min {
                break;
            }
            let own = *slot;
            if sizes[own] > min && own != small {
                sizes[own] -= 1;
                sizes[small] += 1;
                *slot = small;
            }
        }
        trace!("construct", "{part:?}");
        cut_search(&net, sched, &classes, &mut part, k, min)?;
        trace!("search", "{part:?}");
        refine_cuts(&net, r.mem, &mut part, k, min, true)?;
        let mut value = cut(&net, &part, &|| r.mem.check_now())?;
        trace!("cut", "{value:?}");
        for o in 1..=order {
            let mut trial = part.clone();
            let mut sizes = vec![0usize; k];
            for c in &trial {
                sizes[*c] += 1;
            }
            for _ in 0..o {
                pace.step(1)?;
                let v = g.random_range(0..n);
                let c = g.random_range(0..k);
                if sizes[trial[v]] > min {
                    sizes[trial[v]] -= 1;
                    sizes[c] += 1;
                    trial[v] = c;
                }
            }
            cut_search(&net, sched, &classes, &mut trial, k, min)?;
            refine_cuts(&net, r.mem, &mut trial, k, min, false)?;
            let x = cut(&net, &trial, &|| r.mem.check_now())?;
            if x > value {
                value = x;
                part = trial;
            }
        }
        if best.as_ref().is_none_or(|(b, _)| value > *b) {
            best = Some((value, part));
        }
    }
    let part = best.map(|b| b.1).unwrap_or_default();
    let mut rows = OutRows::new();
    for (id, c) in p.ids().zip(&part) {
        r.emit(
            &mut rows,
            vec![Value::Int(id.cast_signed()), Value::Int(*c as i64)],
        )?;
    }
    Ok(Output::Rows {
        rows,
        extra: Vec::new(),
    })
}

/// The community of each node for ALG-082: the property's value as an
/// integer, `None` for NaN, and for a negative value unless `negative`
/// (GDS's modularity counts every value, `ModularityCalculator.create`;
/// its conductance skips a negative one, `Conductance.java:276-280`).
///
/// Reserves them and the maps of [`counts`]: a block's and the merged one
/// hold at most one entry per node each.
///
/// # Errors
///
/// As [`Mem::grow`]; the status check's error.
fn communities<I: Ix>(
    p: &DiskProjection<I>,
    r: &mut Run<'_, '_>,
    negative: bool,
) -> Result<Vec<Option<i64>>, Error> {
    let n = p.node_count();
    r.mem.grow(n * 2 * LEVEL_MAP_ENTRY)?;
    let mut comm = r.mem.vec(n, None)?;
    let mut pace = Pace::new(r.sched);
    for (v, c) in comm.iter_mut().enumerate() {
        pace.step(1)?;
        let x = p.node_prop(0, v);
        *c = (!x.is_nan() && (negative || x >= 0.0)).then_some(x as i64);
    }
    Ok(comm)
}

/// Per community: the weight of its inside edges, and of all edges
/// leaving its nodes or of those that leave it ([`counts`]).
type Counts = BTreeMap<i64, (f64, f64)>;

/// [`Counts`] by blocks merged in block order, and the total weight. With
/// `leaving`, the second weight is that of the edges to other communities,
/// and a community whose nodes have no edge has no entry.
fn counts<I: Ix>(
    p: &DiskProjection<I>,
    r: &Run<'_, '_>,
    comm: &[Option<i64>],
    leaving: bool,
) -> Result<(Counts, f64), Error> {
    let w = weighted(r);
    let parts = r.sched.map(|_, range| {
        let mut m: BTreeMap<i64, (f64, f64)> = BTreeMap::new();
        let mut total = 0.0;
        for v in range {
            let Some(c) = comm[v] else {
                // Its edges count in the whole's weight alone, as GDS's.
                if !leaving {
                    total += p
                        .out(v)
                        .map(|(_, slot)| if w { p.edge_prop(0, slot) } else { 1.0 })
                        .sum::<f64>();
                }
                continue;
            };
            if leaving && p.out_degree(v) == 0 {
                continue;
            }
            let e = m.entry(c).or_default();
            for (u, slot) in p.out(v) {
                let x = if w { p.edge_prop(0, slot) } else { 1.0 };
                let inside = comm[u.index()] == Some(c);
                if inside {
                    e.0 += x;
                }
                if !(leaving && inside) {
                    e.1 += x;
                }
                total += x;
            }
        }
        (m, total)
    })?;
    let mut out: BTreeMap<i64, (f64, f64)> = BTreeMap::new();
    let mut total = 0.0;
    for (m, t) in parts {
        total += t;
        for (c, (i, a)) in m {
            let e = out.entry(c).or_default();
            e.0 += i;
            e.1 += a;
        }
    }
    trace!(
        "counts",
        "{:?} {total:?}",
        out.iter()
            .map(|(c, (i, x))| (*c, (*i, if leaving { i + x } else { *x })))
            .collect::<Counts>()
    );
    Ok((out, total))
}

fn run_modularity(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => {
        let comm = communities(p, r, true)?;
        let (m, total) = counts(p, r, &comm, false)?;
        let mut rows = OutRows::new();
        for (c, (inside, all)) in m {
            let q = (inside - all * all * (1.0 / total)) / total;
            r.emit(&mut rows, vec![Value::Int(c), Value::Float(q)])?;
        }
        Ok(Output::Rows { rows, extra: Vec::new() })
    })
}

fn run_conductance(r: &mut Run<'_, '_>) -> Result<Output, Error> {
    with_projection!(r.graph, p => {
        let comm = communities(p, r, false)?;
        let (m, _) = counts(p, r, &comm, true)?;
        let mut rows = OutRows::new();
        // Without a weight to share, or with a missing one, the value is not
        // defined and has no row (rmp #483).
        for (c, (inside, external)) in m {
            let x = external / (external + inside);
            if !x.is_nan() {
                r.emit(&mut rows, vec![Value::Int(c), Value::Float(x)])?;
            }
        }
        Ok(Output::Rows { rows, extra: Vec::new() })
    })
}
