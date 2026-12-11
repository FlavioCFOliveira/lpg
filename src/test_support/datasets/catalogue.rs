//! The dataset catalogue and the cache of its files (TS-30 Datasets).
//!
//! `tests/datasets/catalogue.json` lists each file of each public dataset:
//! its name, dataset, tier, URL, checksum, size, licence and source page.
//! It holds metadata only. `.config/datasets.sh fetch` downloads the files
//! into the cache, [`cache_dir`]; a test finds them there with
//! [`TestContext::dataset_files`], as Lucene's `LineFileDocs` reads a large
//! file that a build task fetched outside the build and that a property
//! selects (Lucene @ `3d903e3`, `lucene/benchmark/build.gradle:102-220`,
//! `tests/util/LuceneTestCaseParent.java:228`, Apache-2.0).

use std::fmt;
use std::path::{Path, PathBuf};

use super::super::TestContext;
use super::super::lifecycle::skip;
use super::super::random::Datasets;

/// The catalogue's path in the repository.
pub(crate) const CATALOGUE: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/datasets/catalogue.json");

/// A dataset tier (TS-30 Groups): `quick` runs with `LPG_TEST_DATASETS=1`,
/// `full` with `LPG_TEST_DATASETS=full`, `monster` with
/// `LPG_TEST_DATASETS=full` and `LPG_TEST_MONSTER=1`. Each tier includes
/// the tiers below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Tier {
    /// The small files of each dataset.
    Quick,
    /// The large files.
    Full,
    /// The scale runs.
    Monster,
}

impl Tier {
    /// Its name in the catalogue and in the fetch command.
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        match self {
            Tier::Quick => "quick",
            Tier::Full => "full",
            Tier::Monster => "monster",
        }
    }

    fn parse(text: &str) -> Option<Tier> {
        Some(match text {
            "quick" => Tier::Quick,
            "full" => Tier::Full,
            "monster" => Tier::Monster,
            _ => return None,
        })
    }

    /// Whether the variables of a run enable this tier (sprint 9
    /// DECISION 130).
    #[must_use]
    pub(crate) fn enabled(self, datasets: Datasets, monster: bool) -> bool {
        match self {
            Tier::Quick => datasets != Datasets::Off,
            Tier::Full => datasets == Datasets::Full,
            Tier::Monster => datasets == Datasets::Full && monster,
        }
    }
}

/// A file's checksum: SHA-1 (Portal BASE, from the dados.gov.pt API) or
/// SHA-256 (LDBC, pinned at the first verified fetch), or a SHA-256 not
/// yet pinned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Checksum {
    /// `sha1:<40 hex digits>`.
    Sha1(String),
    /// `sha256:<64 hex digits>`.
    Sha256(String),
    /// `sha256:pending`: the file cannot be verified yet.
    Pending,
}

impl Checksum {
    /// Parses `sha1:<hex>`, `sha256:<hex>` or `sha256:pending`, the hex
    /// digits in lower case.
    ///
    /// # Errors
    ///
    /// A message naming the text, for any other text.
    pub(crate) fn parse(text: &str) -> Result<Checksum, String> {
        let hex = |s: &str, n: usize| {
            s.len() == n
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        match text.split_once(':') {
            Some(("sha256", "pending")) => Ok(Checksum::Pending),
            Some(("sha1", h)) if hex(h, 40) => Ok(Checksum::Sha1(h.to_owned())),
            Some(("sha256", h)) if hex(h, 64) => Ok(Checksum::Sha256(h.to_owned())),
            _ => Err(format!("not a catalogue checksum: {text:?}")),
        }
    }

    /// The program that computes it, and the expected digest.
    fn program(&self) -> Option<(&'static str, &str)> {
        match self {
            Checksum::Sha1(h) => Some(("sha1sum", h)),
            Checksum::Sha256(h) => Some(("sha256sum", h)),
            Checksum::Pending => None,
        }
    }

    /// Checks the content of `path`, with `sha1sum` or `sha256sum`, the
    /// programs the fetch script uses.
    ///
    /// # Errors
    ///
    /// A message for a pending checksum, a program that fails, or a
    /// different digest.
    pub(crate) fn verify(&self, path: &Path) -> Result<(), String> {
        let Some((program, want)) = self.program() else {
            return Err(format!(
                "the checksum of {} is pending: `.config/datasets.sh fetch` prints it; pin it \
                 in tests/datasets/catalogue.json",
                path.display()
            ));
        };
        let out = std::process::Command::new(program)
            .arg(path)
            .output()
            .map_err(|e| format!("run {program}: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "{program} {} failed: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let got = text.split_whitespace().next().unwrap_or("");
        if got == want {
            Ok(())
        } else {
            Err(format!(
                "{} fails its checksum: {program} gives {got}, the catalogue {want}",
                path.display()
            ))
        }
    }
}

impl fmt::Display for Checksum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Checksum::Sha1(h) => write!(f, "sha1:{h}"),
            Checksum::Sha256(h) => write!(f, "sha256:{h}"),
            Checksum::Pending => f.write_str("sha256:pending"),
        }
    }
}

/// One file of the catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// The file name: the last segment of its URL, and its name in the
    /// cache.
    pub(crate) name: String,
    /// The dataset: `portal-base`, `snb` or `graphalytics`.
    pub(crate) dataset: String,
    pub(crate) tier: Tier,
    pub(crate) url: String,
    pub(crate) checksum: Checksum,
    /// Its size in bytes.
    pub(crate) size: u64,
    pub(crate) licence: String,
    /// The page that publishes it.
    pub(crate) source: String,
}

/// The catalogue: its files in catalogue order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Catalogue {
    pub(crate) files: Vec<Entry>,
}

impl Catalogue {
    /// Reads the repository's catalogue.
    ///
    /// # Panics
    ///
    /// If it cannot be read or is invalid.
    #[must_use]
    pub(crate) fn load() -> Catalogue {
        let text =
            std::fs::read_to_string(CATALOGUE).unwrap_or_else(|e| panic!("read {CATALOGUE}: {e}"));
        Catalogue::parse(&text).unwrap_or_else(|e| panic!("{CATALOGUE}: {e}"))
    }

    /// Parses a catalogue and checks each entry: every field present and
    /// non-empty, a known tier, an `https` URL whose last segment is the
    /// name, a valid checksum, a positive size, unique names.
    ///
    /// # Errors
    ///
    /// A message naming the first invalid entry and field.
    pub(crate) fn parse(text: &str) -> Result<Catalogue, String> {
        let doc: serde_json::Value =
            serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
        let files = doc
            .get("files")
            .and_then(serde_json::Value::as_array)
            .ok_or("no `files` array")?;
        let mut out: Vec<Entry> = Vec::with_capacity(files.len());
        for (i, f) in files.iter().enumerate() {
            let field = |name: &str| -> Result<String, String> {
                f.get(name)
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| format!("file {i}: no `{name}` text"))
            };
            let name = field("name")?;
            let url = field("url")?;
            if !url.starts_with("https://") || url.rsplit('/').next() != Some(name.as_str()) {
                return Err(format!(
                    "file {i} ({name}): the URL is not https or does not end with the name"
                ));
            }
            if name.contains('/') || name.starts_with('.') || name.ends_with(".part") {
                return Err(format!("file {i} ({name}): not a plain file name"));
            }
            let tier = Tier::parse(&field("tier")?)
                .ok_or_else(|| format!("file {i} ({name}): unknown tier"))?;
            let checksum = Checksum::parse(&field("checksum")?)
                .map_err(|e| format!("file {i} ({name}): {e}"))?;
            let size = f
                .get("size")
                .and_then(serde_json::Value::as_u64)
                .filter(|&s| s > 0)
                .ok_or_else(|| format!("file {i} ({name}): no positive `size`"))?;
            if out.iter().any(|e| e.name == name) {
                return Err(format!("file {i}: the name {name} is not unique"));
            }
            // Read for presence: the fetch script and the readers use it.
            field("verified")?;
            out.push(Entry {
                dataset: field("dataset")?,
                tier,
                url,
                checksum,
                size,
                licence: field("licence")?,
                source: field("source")?,
                name,
            });
        }
        Ok(Catalogue { files: out })
    }

    /// The files of `dataset` whose tier is at most `tier`, in catalogue
    /// order: the files `.config/datasets.sh fetch <dataset> <tier>`
    /// fetches.
    #[must_use]
    pub(crate) fn files(&self, dataset: &str, tier: Tier) -> Vec<&Entry> {
        self.files
            .iter()
            .filter(|e| e.dataset == dataset && e.tier <= tier)
            .collect()
    }
}

/// The dataset cache: `LPG_DATASETS_DIR`, else `~/.cache/lpg/datasets`.
///
/// # Panics
///
/// If neither `LPG_DATASETS_DIR` nor `HOME` is set, or the directory lies
/// under the repository or in `/tmp/lpgram` (TS-30 Datasets, Cache).
#[must_use]
pub(crate) fn cache_dir() -> PathBuf {
    let dir = std::env::var_os("LPG_DATASETS_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache/lpg/datasets")))
        .expect("LPG_DATASETS_DIR or HOME is set");
    check_cache_location(&dir).unwrap_or_else(|e| panic!("{e}"));
    dir
}

/// Fails if `dir` lies under the repository or in `/tmp/lpgram`, after
/// resolving its symbolic links where it exists.
///
/// # Errors
///
/// A message naming the directory.
pub(crate) fn check_cache_location(dir: &Path) -> Result<(), String> {
    let resolved = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let repo = std::fs::canonicalize(env!("CARGO_MANIFEST_DIR"))
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    if resolved.starts_with(&repo) {
        return Err(format!(
            "the dataset cache {} is under the repository: no dataset content may live there",
            dir.display()
        ));
    }
    if resolved.starts_with(super::super::GRAPH_DIR) {
        return Err(format!(
            "the dataset cache {} is in {}, which holds graph data files only",
            dir.display(),
            super::super::GRAPH_DIR
        ));
    }
    Ok(())
}

/// The fetch command of `dataset` up to `tier`, as a failure prints it.
#[must_use]
pub(crate) fn fetch_command(dataset: &str, tier: Tier) -> String {
    format!(".config/datasets.sh fetch {dataset} {}", tier.name())
}

/// A cached file of the catalogue.
#[derive(Debug, Clone)]
pub(crate) struct DatasetFile {
    pub(crate) entry: Entry,
    /// Its path in the cache: `<cache>/<dataset>/<name>`.
    pub(crate) path: PathBuf,
}

/// The cached files of `dataset` up to `tier` in `cache`: each must exist
/// with its catalogue size and a pinned checksum. The content is checked
/// against the checksum where it is read (`prepare`), since hashing every
/// file on every run costs time for nothing once its preparation is
/// cached.
///
/// # Errors
///
/// A message that names the missing, short or unpinned file and the fetch
/// command.
pub(crate) fn cached_files(
    catalogue: &Catalogue,
    cache: &Path,
    dataset: &str,
    tier: Tier,
) -> Result<Vec<DatasetFile>, String> {
    let entries = catalogue.files(dataset, tier);
    if entries.is_empty() {
        return Err(format!(
            "the catalogue holds no file of dataset {dataset:?} up to tier {}",
            tier.name()
        ));
    }
    let fetch = fetch_command(dataset, tier);
    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        let path = cache.join(&e.dataset).join(&e.name);
        match std::fs::metadata(&path) {
            Err(_) => {
                return Err(format!(
                    "the dataset file {} is missing; run `{fetch}`",
                    path.display()
                ));
            }
            Ok(m) if m.len() != e.size => {
                return Err(format!(
                    "the dataset file {} has {} bytes, the catalogue {}; run `{fetch}`, which \
                     fetches it again",
                    path.display(),
                    m.len(),
                    e.size
                ));
            }
            Ok(_) => {}
        }
        if e.checksum == Checksum::Pending {
            return Err(format!(
                "the checksum of {} is pending; run `{fetch}`, which prints it, and pin it in \
                 tests/datasets/catalogue.json",
                e.name
            ));
        }
        out.push(DatasetFile {
            entry: e.clone(),
            path,
        });
    }
    Ok(out)
}

impl TestContext {
    /// The cached files of `dataset` up to `tier` (TS-30 Datasets, Runs).
    /// A tier the run does not enable skips the test (`SKIPPED
    /// datasets-<tier>`); the group `datasets` itself is checked by
    /// `lpg_test!`. A missing file fails the test with the fetch command:
    /// a dataset test never passes without its files.
    ///
    /// # Panics
    ///
    /// If a file is missing, has another size or an unpinned checksum.
    pub(crate) fn dataset_files(&mut self, dataset: &str, tier: Tier) -> Vec<DatasetFile> {
        if !tier.enabled(self.config.datasets, self.config.monster) {
            skip(&format!("datasets-{}", tier.name()));
        }
        cached_files(&Catalogue::load(), &cache_dir(), dataset, tier)
            .unwrap_or_else(|e| panic!("{e}"))
    }
}
