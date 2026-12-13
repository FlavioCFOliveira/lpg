//! The synthetic source (TS-30 Benchmark framework, Feeds; rmp #118): the
//! seeded Zipf generator of lpg's `src/lab/generator.rs` (`Sampler`,
//! derived from M-LAYOUT's `layout-bench/src/generator.rs`), ported, since
//! `src/lab` is `cfg(test)` and is removed by rmp #122. Node ranks are
//! drawn from a Zipf distribution (P(rank r) ∝ 1 / r^α), or uniformly for
//! α = 0, then mapped through a seeded permutation so that node id and
//! degree are uncorrelated.
//!
//! Properties: `synthetic.nodes`, `synthetic.edges`, `synthetic.types`
//! (edge types `T0`..), `synthetic.skew` (α). Nodes are `(:N {id})`; edges
//! join two distinct nodes drawn from the sampler, with a uniform type and
//! a uniform direction (`Sampler::adj_key`).

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

/// Draws node ids from `0..n` (`generator.rs` `Sampler`).
pub struct Sampler {
    cdf: Option<Vec<f64>>,
    perm: Vec<u64>,
    rng: ChaCha8Rng,
}

impl Sampler {
    /// Zipf-distributed nodes with exponent `alpha` (uniform when
    /// `alpha` is 0).
    #[must_use]
    pub fn new(n: u64, alpha: f64, seed: u64) -> Sampler {
        let cdf = (alpha != 0.0).then(|| {
            let mut sum = 0.0;
            (1..=n)
                .map(|r| {
                    #[allow(clippy::cast_precision_loss)]
                    let rf = r as f64;
                    sum += 1.0 / rf.powf(alpha);
                    sum
                })
                .collect()
        });
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let mut perm: Vec<u64> = (0..n).collect();
        for i in (1..perm.len()).rev() {
            perm.swap(i, rng.random_range(0..=i));
        }
        Sampler { cdf, perm, rng }
    }

    /// Next node id.
    pub fn node(&mut self) -> u64 {
        let rank = match &self.cdf {
            None => self.rng.random_range(0..self.perm.len()),
            Some(c) => {
                let u = self.rng.random::<f64>() * c[c.len() - 1];
                c.partition_point(|&x| x < u).min(c.len() - 1)
            }
        };
        self.perm[rank]
    }

    /// The start, end and type of the next edge: two distinct nodes from
    /// this sampler, a uniform direction and a uniform type below `types`.
    pub fn edge(&mut self, types: u32) -> (u64, u64, u32) {
        let node = self.node();
        let mut neighbour = self.node();
        while neighbour == node {
            neighbour = self.node();
        }
        let direction = self.rng.random_range(0..2u8);
        let ty = self.rng.random_range(0..types.max(1));
        if direction == 0 {
            (node, neighbour, ty)
        } else {
            (neighbour, node, ty)
        }
    }
}
