//! The data scale of a run (TS-30 Benchmark framework, Feeds; rmp #211):
//! `graph.scale=dev|full` selects, for every suite file, the development
//! subset or the full data of each dataset that `graph.source` names
//! without a tier, so that one property switches every file.
//!
//! | `graph.source` as written | `graph.scale=dev` (default) | `graph.scale=full` |
//! |---|---|---|
//! | `snb` | `snb:quick` (SF0.1) | `snb:monster` (SF1) |
//! | `portal-base` | `portal-base:dev` (the 2025 files and the entities) | `portal-base:full` |
//! | `graphalytics:<g>`, `<g>` one of [`DEV_PREFIX`] | `graphalytics:<g>:prefix(n=…)` | `graphalytics:<g>` |
//!
//! The same mapping applies to the dataset before a `:subgraph(` or
//! `:prefix(` sample (`snb:subgraph(…)` samples SF0.1 or SF1). A source
//! written with a tier (`snb:quick`, `portal-base:full`), a sample of a
//! named graph, a small Graphalytics graph and `synthetic` are taken as
//! written. The development sizes of the Graphalytics prefixes are the
//! measured choices of rmp #211 (TEST comment).

use crate::config::Config;

/// The property name.
pub const PROPERTY: &str = "graph.scale";

/// The vertex count `n` of the development prefix
/// ([`crate::feeds::subgraph`], `:prefix(n=…)`) of each large Graphalytics
/// graph (rmp #211 TEST: induced edges and database sizes measured).
pub const DEV_PREFIX: [(&str, u64); 3] = [
    ("wiki-Talk", 400_000),
    ("kgs", 25_000),
    ("dota-league", 3_000),
];

/// A data scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scale {
    /// The development subsets.
    Dev,
    /// The full datasets.
    Full,
}

impl Scale {
    /// Its property value.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Scale::Dev => "dev",
            Scale::Full => "full",
        }
    }
}

/// The scale `cfg` selects; `dev` when [`PROPERTY`] is not set.
///
/// # Errors
///
/// A value other than `dev` or `full`.
pub fn of(cfg: &Config) -> Result<Scale, String> {
    match cfg.get_str(PROPERTY).map(str::trim) {
        None | Some("dev") => Ok(Scale::Dev),
        Some("full") => Ok(Scale::Full),
        Some(v) => Err(format!("{PROPERTY}={v:?}: must be dev or full")),
    }
}

/// The source `spec` names at `scale` (module documentation).
#[must_use]
pub fn effective(spec: &str, scale: Scale) -> String {
    let spec = spec.trim();
    let cut = ["subgraph(", "prefix("]
        .iter()
        .filter_map(|m| spec.find(&format!(":{m}")))
        .min();
    let (base, sample) = match cut {
        Some(i) => (spec[..i].trim(), &spec[i..]),
        None => (spec, ""),
    };
    let scaled = match (base, scale) {
        ("snb", Scale::Dev) => "snb:quick".to_owned(),
        ("snb", Scale::Full) => "snb:monster".to_owned(),
        ("portal-base", Scale::Dev) => "portal-base:dev".to_owned(),
        ("portal-base", Scale::Full) => "portal-base:full".to_owned(),
        (b, Scale::Dev) if sample.is_empty() => match b
            .strip_prefix("graphalytics:")
            .and_then(|g| DEV_PREFIX.iter().find(|(name, _)| *name == g.trim()))
        {
            Some((g, n)) => format!("graphalytics:{g}:prefix(n={n})"),
            None => b.to_owned(),
        },
        (b, _) => b.to_owned(),
    };
    format!("{scaled}{sample}")
}

/// `graph.source` of `cfg` in its current round, at the scale `cfg`
/// selects; `None` when it is not set.
///
/// # Errors
///
/// An invalid [`PROPERTY`].
pub fn source(cfg: &Config) -> Result<Option<String>, String> {
    source_in(cfg, cfg.round())
}

/// `graph.source` of `cfg` in `round`, at the scale `cfg` selects.
///
/// # Errors
///
/// An invalid [`PROPERTY`].
pub fn source_in(cfg: &Config, round: usize) -> Result<Option<String>, String> {
    let scale = of(cfg)?;
    Ok(cfg
        .get_str_in("graph.source", round)
        .map(|s| effective(s, scale)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_maps_untiered_datasets_only() {
        let d = |s| effective(s, Scale::Dev);
        let f = |s| effective(s, Scale::Full);
        assert_eq!(d("snb"), "snb:quick");
        assert_eq!(f("snb"), "snb:monster");
        assert_eq!(d("portal-base"), "portal-base:dev");
        assert_eq!(f("portal-base"), "portal-base:full");
        assert_eq!(d("graphalytics:kgs"), "graphalytics:kgs:prefix(n=25000)");
        assert_eq!(f("graphalytics:kgs"), "graphalytics:kgs");
        assert_eq!(
            d("snb:subgraph(n=sizes.knows, seed=1, types=KNOWS)"),
            "snb:quick:subgraph(n=sizes.knows, seed=1, types=KNOWS)"
        );
        assert_eq!(f("snb:subgraph(n=10)"), "snb:monster:subgraph(n=10)");
        for written in [
            "snb:quick",
            "snb:monster",
            "snb-bi:monster",
            "portal-base:quick",
            "portal-base:full",
            "graphalytics:example-directed",
            "graphalytics:kgs:prefix(n=sizes.kgs)",
            "synthetic",
        ] {
            assert_eq!(d(written), written);
            assert_eq!(f(written), written);
        }
    }

    #[test]
    fn the_property_defaults_to_dev_and_refuses_other_values() {
        let c = |v: Option<&str>| {
            Config::from_properties(v.map(|v| (PROPERTY.to_owned(), v.to_owned())))
                .expect("a configuration")
        };
        assert_eq!(of(&c(None)), Ok(Scale::Dev));
        assert_eq!(of(&c(Some("full"))), Ok(Scale::Full));
        assert!(of(&c(Some("big"))).is_err());
    }
}
