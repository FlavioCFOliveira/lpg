//! `lpg-bench run --check <file.alg>`: parses an algorithm file and
//! resolves every task name and its parameters without running anything
//! (rmp #124 to #127). It needs no `LPG_BENCH_WORK_DIR`, opens no database
//! and reads no dataset.
//!
//! Checked: the properties header, the algorithm grammar (TS-30 Algorithm
//! files), each task's name against the registry and its parameters
//! against its factory (as `exec::build` does, but every problem is
//! listed, not only the first; the parameter `timeout=` of any task is
//! checked as the executor reads it), `: Ns` on a parallel sequence, and every
//! task file a property names (`tasks.file`, `snb.tasks.file`: luceneutil's
//! `Category: <GQL>` form). Not checkable without a run: the GQL itself,
//! the parameter rows of a task file, and the datasets.

use std::collections::BTreeSet;
use std::path::Path;

use crate::alg::{self, Node, Repeat};
use crate::config::Config;
use crate::task::{Registry, TaskSpec};

/// The outcome of a check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckReport {
    /// Every problem, with its line where it has one.
    pub problems: Vec<String>,
    /// The task names the file uses, sorted.
    pub tasks: BTreeSet<String>,
    /// The task names the registry does not know, sorted.
    pub unknown: BTreeSet<String>,
}

impl CheckReport {
    /// Whether the file has no problem.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

/// Checks the text of an algorithm file with `--set` overrides; task files
/// are read relative to `base_dir`.
#[must_use]
pub fn check_text(
    text: &str,
    overrides: &[(String, String)],
    registry: &Registry,
    base_dir: &Path,
) -> CheckReport {
    let mut r = CheckReport::default();
    let config = match Config::parse(text, overrides) {
        Ok(c) => c,
        Err(e) => {
            r.problems.push(format!("properties: {e}"));
            return r;
        }
    };
    for key in ["tasks.file", "snb.tasks.file"] {
        if let Some(f) = config.get_str(key) {
            let path = base_dir.join(f);
            match std::fs::read_to_string(&path) {
                Ok(t) => {
                    if let Err(e) = crate::feeds::query_maker::parse_tasks(&t) {
                        r.problems.push(format!("{key} {}: {e}", path.display()));
                    }
                }
                Err(e) => r.problems.push(format!("{key} {}: {e}", path.display())),
            }
        }
    }
    let tree = match alg::parse(config.algorithm(), config.algorithm_line()) {
        Ok(t) => t,
        Err(e) => {
            r.problems.push(format!("algorithm: {e}"));
            return r;
        }
    };
    let names: BTreeSet<&str> = registry.names().into_iter().collect();
    walk(&tree, registry, &names, &mut r);
    r
}

fn walk(node: &Node, registry: &Registry, names: &BTreeSet<&str>, r: &mut CheckReport) {
    match node {
        Node::Task(t) => {
            r.tasks.insert(t.name.clone());
            if !names.contains(t.name.as_str()) {
                r.unknown.insert(t.name.clone());
                r.problems
                    .push(format!("line {}: unknown task {:?}", t.line, t.name));
                return;
            }
            let params = match crate::exec::split_timeout(t.params.as_deref()) {
                Ok((p, _)) => p,
                Err(e) => {
                    r.problems.push(format!("line {}: {}: {e}", t.line, t.name));
                    return;
                }
            };
            let spec = TaskSpec {
                name: t.name.clone(),
                params,
                prefix: t.prefix.clone(),
                line: t.line,
            };
            if let Err(e) = registry.make(&spec) {
                r.problems.push(e);
            }
        }
        Node::Seq(s) => {
            if s.parallel && matches!(s.repeat, Repeat::Seconds(_)) {
                r.problems.push(format!(
                    "line {}: `: Ns` (fixed time) applies to serial sequences only",
                    s.line
                ));
            }
            for c in &s.children {
                walk(c, registry, names, r);
            }
        }
    }
}

/// Reads and checks the algorithm file at `path`.
///
/// # Errors
///
/// The file cannot be read.
pub fn check_file(
    path: &Path,
    overrides: &[(String, String)],
    registry: &Registry,
) -> Result<CheckReport, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    Ok(check_text(&text, overrides, registry, base))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_every_unknown_task_and_bad_parameter() {
        let reg = Registry::builtin();
        let r = check_text(
            "a=1\n{ NoSuchTask Wait(xyz) [ Wait(1s) ] : 2 Other }\n",
            &[],
            &reg,
            Path::new("."),
        );
        assert_eq!(
            r.unknown,
            BTreeSet::from(["NoSuchTask".to_owned(), "Other".to_owned()])
        );
        assert_eq!(r.problems.len(), 3, "{:?}", r.problems);
        assert!(check_text("{ Wait(1s) } : 2\n", &[], &reg, Path::new(".")).ok());
        assert!(!check_text("{ Wait(1s)\n", &[], &reg, Path::new(".")).ok());
    }

    #[test]
    fn key_value_task_parameters_stay_in_the_algorithm() {
        let c = Config::parse(
            "# header\nlog.step = 5\n{ \"S\"\n  SetProp(a, b=c)\n  # n=1 in a comment\n}\n",
            &[],
        )
        .unwrap();
        assert_eq!(c.algorithm_line(), 3);
        assert!(c.algorithm().contains("SetProp(a, b=c)"));
        assert_eq!(c.get_str("log.step"), Some("5"));
        let reg = Registry::builtin();
        assert!(check_text("a=1\n{ SetProp(x, y=z) }\n", &[], &reg, Path::new(".")).ok());
    }
}
