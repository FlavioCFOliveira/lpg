//! The run configuration: the properties header of an algorithm file and
//! its properties by round (TS-30 Benchmark framework, Algorithm files;
//! rmp #114).
//!
//! Ported from Apache Lucene `lucene/benchmark/src/java/org/apache/lucene/
//! benchmark/byTask/utils/Config.java` @ `3d903e3` (Apache-2.0, Copyright
//! The Apache Software Foundation): every line up to the last line holding
//! `=` is a property; the rest is the algorithm; `key=col:v1:v2` gives one
//! value per round, cycled by `NewRound`, reported as column `col`
//! (`Config.java:144-167`).
//!
//! Differences from Lucene, each recorded in the rmp #114 DECISION:
//!
//! * A value is by round only when it holds at least two `:` (a column and
//!   two values or more). Lucene treats any `:` as by round, which would
//!   read `graph.source=snb:quick` (`<dataset>:<tier>`, rmp #118) as a
//!   column `snb` with one value. A single-value column carries no
//!   information, so nothing is lost.
//! * A value holding `(` is never by round: a parameterised graph source
//!   (`graphalytics:kgs:subgraph(n=…)`, rmp #207) holds two `:` and is one
//!   value.
//! * By-round values are parsed eagerly and kept as text; each typed read
//!   parses the current round's value. Lucene parses on first read and
//!   fixes the type then.
//! * A property line is a line whose text before its first `=` is a
//!   property name; Lucene takes any line holding `=`. Task parameters
//!   `key=value` inside the algorithm therefore never end the header (rmp
//!   #124 DECISION).
//! * Columns are ordered by property name, not by `HashMap` order, so two
//!   runs print the same columns in the same order.
//! * A header line that is neither blank, a `#`/`!` comment nor
//!   `key=value` fails with its line number, where `java.util.Properties`
//!   would read a key with an empty value.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

/// A configuration error, with the file line where one applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    /// The 1-based line of the algorithm file, if the error has one.
    pub line: Option<usize>,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(l) => write!(f, "line {l}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for ConfigError {}

fn err(line: Option<usize>, message: impl Into<String>) -> ConfigError {
    ConfigError {
        line,
        message: message.into(),
    }
}

/// A property with one value per round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ByRound {
    /// The report column.
    pub column: String,
    /// The values, cycled by round.
    pub values: Vec<String>,
}

/// The resolved configuration of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    plain: BTreeMap<String, String>,
    by_round: BTreeMap<String, ByRound>,
    round: usize,
    algorithm: String,
    algorithm_line: usize,
}

/// Splits `value` into a by-round property when it holds a column and at
/// least two values (module documentation); `:/` and `:\` keep a path
/// whole, as in Lucene.
fn by_round(value: &str) -> Option<ByRound> {
    // A value holding `(` is a parameterised source
    // (`graphalytics:kgs:subgraph(n=…)`, rmp #207), never by round.
    if value.matches(':').count() < 2
        || value.contains(":/")
        || value.contains(":\\")
        || value.contains('(')
    {
        return None;
    }
    let mut parts = value.split(':');
    let column = parts.next()?.trim().to_owned();
    // Lucene's `StringTokenizer` drops empty tokens.
    let values: Vec<String> = parts
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    (!column.is_empty() && values.len() >= 2).then_some(ByRound { column, values })
}

/// Whether `line` is a property line: its text before the first `=` is a
/// property name (letters, digits, `_`, `.`, `-`, between blanks). Lucene
/// takes any line holding `=` (`Config.java`), which works because its
/// algorithms hold none; lpg's task parameters `key=value` (`SetLabel(
/// label=L)`, `Algorithm(083, nodeLabels=A)`, rmp #119, #120) sit in the
/// algorithm, after a `(`, so they never end the header (rmp #124
/// DECISION).
fn is_property_line(line: &str) -> bool {
    line.split_once('=').is_some_and(|(k, _)| {
        let k = k.trim();
        !k.is_empty()
            && k.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-'))
    })
}

impl Config {
    /// Parses the text of an algorithm file, then applies `overrides`
    /// (`--set key=value`, in order).
    ///
    /// # Errors
    ///
    /// A malformed header line, with its line number.
    pub fn parse(text: &str, overrides: &[(String, String)]) -> Result<Config, ConfigError> {
        let lines: Vec<&str> = text.lines().collect();
        let last = lines
            .iter()
            .rposition(|l| is_property_line(l))
            .map_or(0, |i| i + 1);
        let mut props = Vec::new();
        for (i, raw) in lines[..last].iter().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                return Err(err(
                    Some(i + 1),
                    format!("a header line must be `key=value` or a `#` comment: {line:?}"),
                ));
            };
            let k = k.trim();
            if k.is_empty() {
                return Err(err(
                    Some(i + 1),
                    format!("a property without a name: {line:?}"),
                ));
            }
            props.push((k.to_owned(), v.trim().to_owned()));
        }
        let mut algorithm = String::new();
        for l in &lines[last..] {
            algorithm.push_str(l);
            algorithm.push('\n');
        }
        let mut c = Config::from_properties(props)?;
        c.algorithm = algorithm;
        c.algorithm_line = last + 1;
        for (k, v) in overrides {
            c.insert(k, v);
        }
        Ok(c)
    }

    /// A configuration from properties, without an algorithm text: the
    /// programmatic form (Lucene `programmatic/Sample.java`).
    ///
    /// # Errors
    ///
    /// None at present; the signature leaves room for validation.
    pub fn from_properties(
        props: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Config, ConfigError> {
        let mut c = Config {
            plain: BTreeMap::new(),
            by_round: BTreeMap::new(),
            round: 0,
            algorithm: String::new(),
            algorithm_line: 1,
        };
        for (k, v) in props {
            c.insert(&k, &v);
        }
        Ok(c)
    }

    fn insert(&mut self, key: &str, value: &str) {
        self.plain.remove(key);
        self.by_round.remove(key);
        match by_round(value) {
            Some(b) => {
                self.by_round.insert(key.to_owned(), b);
            }
            None => {
                self.plain.insert(key.to_owned(), value.to_owned());
            }
        }
    }

    /// The algorithm text: the lines after the header.
    #[must_use]
    pub fn algorithm(&self) -> &str {
        &self.algorithm
    }

    /// The file line of the algorithm's first line (1-based).
    #[must_use]
    pub fn algorithm_line(&self) -> usize {
        self.algorithm_line
    }

    /// The current round, from 0.
    #[must_use]
    pub fn round(&self) -> usize {
        self.round
    }

    /// The value of `name` in the current round.
    #[must_use]
    pub fn get_str(&self, name: &str) -> Option<&str> {
        self.value_in(name, self.round)
    }

    /// The value of `name` in `round` (rmp #193: the `concurrency` and
    /// source size of each round).
    #[must_use]
    pub fn get_str_in(&self, name: &str, round: usize) -> Option<&str> {
        self.value_in(name, round)
    }

    /// `name=value` of every by-round property but `except` in `round`,
    /// ordered by property name: the settings two rounds must share for a
    /// comparison over `except` to hold the rest equal (rmp #193 scaling).
    #[must_use]
    pub fn round_settings_except(&self, except: &str, round: usize) -> Vec<String> {
        self.by_round
            .iter()
            .filter(|(k, _)| k.as_str() != except)
            .map(|(k, b)| format!("{k}={}", b.values[round % b.values.len()]))
            .collect()
    }

    /// Whether `name` is a by-round property.
    #[must_use]
    pub fn is_by_round(&self, name: &str) -> bool {
        self.by_round.contains_key(name)
    }

    fn value_in(&self, name: &str, round: usize) -> Option<&str> {
        if let Some(b) = self.by_round.get(name) {
            return Some(&b.values[round % b.values.len()]);
        }
        self.plain.get(name).map(String::as_str)
    }

    /// The value of `name` in the current round, parsed, or `default` when
    /// it is not set.
    ///
    /// # Errors
    ///
    /// A value that does not parse as `T`.
    pub fn get<T: FromStr>(&self, name: &str, default: T) -> Result<T, ConfigError>
    where
        T::Err: fmt::Display,
    {
        match self.get_str(name) {
            None => Ok(default),
            Some(v) => v
                .parse()
                .map_err(|e| err(None, format!("property {name}={v:?}: {e}"))),
        }
    }

    /// Sets `name` (`SetProp`). A by-round property cannot be changed, as
    /// in Lucene (`Config.set`).
    ///
    /// # Errors
    ///
    /// When `name` is a by-round property.
    pub fn set(&mut self, name: &str, value: &str) -> Result<(), ConfigError> {
        if self.by_round.contains_key(name) {
            return Err(err(
                None,
                format!("cannot modify the by-round property {name}"),
            ));
        }
        self.insert(name, value);
        Ok(())
    }

    /// Advances the round (`NewRound`) and returns Lucene's log line,
    /// `--> Round a-->b: name:x-->y …`.
    pub fn new_round(&mut self) -> String {
        self.round += 1;
        let (a, b) = (self.round - 1, self.round);
        let mut s = format!("--> Round {a}-->{b}");
        if !self.by_round.is_empty() {
            s.push(':');
            for (name, br) in &self.by_round {
                let n = br.values.len();
                s.push_str(&format!(
                    "  {name}:{}-->{}",
                    br.values[a % n],
                    br.values[b % n]
                ));
            }
        }
        s
    }

    /// The by-round report columns, ordered by property name.
    #[must_use]
    pub fn round_columns(&self) -> Vec<&str> {
        self.by_round.values().map(|b| b.column.as_str()).collect()
    }

    /// The values of the by-round columns in `round`; `-` for an
    /// aggregate over several rounds (`None`), as Lucene prints.
    #[must_use]
    pub fn round_values(&self, round: Option<usize>) -> Vec<String> {
        self.by_round
            .values()
            .map(|b| match round {
                Some(r) => b.values[r % b.values.len()].clone(),
                None => "-".to_owned(),
            })
            .collect()
    }

    /// Every property as written, by-round ones as `col:v1:v2`, sorted by
    /// name: what `print.props` prints and the results file stores.
    #[must_use]
    pub fn resolved(&self) -> BTreeMap<String, String> {
        let mut out = self.plain.clone();
        for (k, b) in &self.by_round {
            out.insert(k.clone(), format!("{}:{}", b.column, b.values.join(":")));
        }
        out
    }
}
