//! How many statements of a run were drawn and how many judged, for each
//! feature and each pair of [`COMBINED`] (rmp #594).

use std::collections::BTreeMap;

use super::r#gen::Statement;
use super::run::Verdict;
use super::tests::COMBINED;

/// The statements that hold one feature, or one pair.
#[derive(Debug, Default, Clone)]
struct Share {
    drawn: usize,
    judged: usize,
    /// Why the others were left out.
    reasons: BTreeMap<String, usize>,
}

/// A statement that the evaluator leaves out proves nothing, so the two
/// numbers are kept apart.
#[derive(Debug, Default)]
pub(super) struct Tally {
    all: Share,
    features: BTreeMap<String, Share>,
    pairs: BTreeMap<String, Share>,
}

impl Share {
    fn add(&mut self, left_out: Option<&str>) {
        self.drawn += 1;
        match left_out {
            None => self.judged += 1,
            Some(why) => *self.reasons.entry(why.to_owned()).or_default() += 1,
        }
    }
}

/// The pairs of [`COMBINED`] whose constructs `seen` both has.
pub(super) fn pairs(seen: impl Fn(&str) -> bool) -> Vec<(usize, usize)> {
    let of: Vec<usize> = (0..COMBINED.len())
        .filter(|i| COMBINED[*i].iter().any(|n| seen(n)))
        .collect();
    let after = |n: usize| of[n + 1..].iter().copied();
    (of.iter().enumerate())
        .flat_map(|(n, i)| after(n).map(|j| (*i, j)))
        .collect()
}

impl Tally {
    /// Counts `s`, judged unless every verdict on it is a skip.
    pub(super) fn add<'v>(
        &mut self,
        s: &Statement,
        verdicts: impl IntoIterator<Item = &'v Verdict>,
    ) {
        let mut left_out = Some("no verdict");
        for v in verdicts {
            match v {
                Verdict::Skipped(why) if left_out.is_some() => left_out = Some(why),
                Verdict::Skipped(_) => {}
                _ => left_out = None,
            }
        }
        self.all.add(left_out);
        let seen = s.query.features();
        for (i, j) in pairs(|n| seen.contains(n)) {
            let name = format!("{} with {}", COMBINED[i][0], COMBINED[j][0]);
            self.pairs.entry(name).or_default().add(left_out);
        }
        for f in seen {
            self.features.entry(f).or_default().add(left_out);
        }
    }

    /// Prints one line for the run, each feature and each pair, which
    /// `TALLY` starts so that the lines of several runs can be added up.
    /// Panics when hardly any statement of a feature is judged.
    pub(super) fn finish(&self) {
        let show = |kind: &str, name: &str, s: &Share| {
            let why = s.reasons.iter().map(|(w, n)| format!("{w}={n}"));
            let why = why.collect::<Vec<_>>().join(";");
            println!("TALLY\t{kind}\t{name}\t{}\t{}\t{why}", s.judged, s.drawn);
        };
        show("all", "statements", &self.all);
        self.features
            .iter()
            .for_each(|(n, s)| show("feature", n, s));
        self.pairs.iter().for_each(|(n, s)| show("pair", n, s));
        let unseen =
            (self.features.iter()).find(|(_, s)| s.drawn >= 200 && s.judged * 20 < s.drawn);
        assert!(
            unseen.is_none(),
            "hardly any statement is judged: {unseen:?}"
        );
    }
}
