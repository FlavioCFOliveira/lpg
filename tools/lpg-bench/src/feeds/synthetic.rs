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
//!
//! `synthetic.props=true` (default `false`, rmp #598) adds a fixed set of
//! typed properties, each a pure function of the static seed and of the
//! node's id or the edge's index, so that the elements themselves, their
//! order and the sampler's draws are those of the source without it:
//!
//! | Element | Property | Value |
//! |---|---|---|
//! | node | `num` | INT64 in `0..1000` |
//! | node | `amount` | FLOAT64, a multiple of 1/8 in `0..1000`: every sum of the values is exact, in any order |
//! | node | `name` | STRING, one of 500 (`n000` to `n499`) |
//! | node | `since` | DATE, one of the 3 650 days from 2000-01-01 |
//! | node | `opt` | INT64 in `0..100`; absent (null) on one node in four |
//! | edge | `weight` | FLOAT64, a multiple of 1/8 in 1/8 to 10 |

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use lpg::Value;

use crate::seeds::fmix64;

/// The typed node properties of `synthetic.props`, in the order of the CSV
/// columns, with their CSV types (TS-26).
pub const NODE_PROPS: [(&str, &str); 5] = [
    ("num", "long"),
    ("amount", "double"),
    ("name", "string"),
    ("since", "date"),
    ("opt", "long"),
];

/// The typed edge property of `synthetic.props`, with its CSV type.
pub const EDGE_PROP: (&str, &str) = ("weight", "double");

/// The properties of node `id` under `synthetic.props` (module
/// documentation), without the absent ones.
#[must_use]
pub fn node_props(seed: u64, id: u64) -> Vec<(String, Value)> {
    // One hash per property, so that the properties are independent.
    let h = |k: u64| fmix64(fmix64(seed ^ id.wrapping_mul(0x9e37_79b9_7f4a_7c15)) ^ k);
    let int = |v: u64| Value::Int(i64::try_from(v).unwrap_or(i64::MAX));
    #[allow(clippy::cast_precision_loss)]
    let amount = (h(2) % 8_000) as f64 / 8.0;
    let mut out = vec![
        int(h(1) % 1_000),
        Value::Float(amount),
        Value::string(&format!("n{:03}", h(3) % 500)),
        Value::Date(day(h(4) % 3_650)),
    ];
    let opt = h(5);
    if opt % 4 != 0 {
        out.push(int((opt >> 8) % 100));
    }
    NODE_PROPS
        .iter()
        .map(|(n, _)| (*n).to_owned())
        .zip(out)
        .collect()
}

/// The day `n` days after 2000-01-01.
fn day(n: u64) -> jiff::civil::Date {
    let first = jiff::civil::date(2000, 1, 1);
    first.saturating_add(jiff::Span::new().days(i64::try_from(n).unwrap_or(0)))
}

/// The weight of the edge drawn `index`-th under `synthetic.props`.
#[must_use]
pub fn edge_weight(seed: u64, index: u64) -> f64 {
    let h = fmix64(fmix64(seed ^ 0x65) ^ index);
    #[allow(clippy::cast_precision_loss)]
    let w = (1 + h % 80) as f64 / 8.0;
    w
}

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
