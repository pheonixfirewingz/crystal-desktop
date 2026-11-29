//! Start's file search: a low-power index of file names (and, if chosen,
//! the words in small text files) under the home folder.
//!
//! - The index is one file, `$XDG_CACHE_HOME/crystal/search-index`, built
//!   on a background thread at idle priority — only when Start opens and
//!   the index is older than [`STALE_AFTER`]. Nothing runs on a timer and
//!   nothing watches the file system, so an idle desktop does no work.
//! - A query streams the index on a worker thread and keeps the best
//!   [`MAX_RESULTS`] matches. The shell holds no index in memory.
//! - Hidden folders, caches, build output, and VCS data are skipped, and
//!   the walk stops at [`MAX_FILES`] entries.
//!
//! `desktop_search` in `config.json` (Refract › Privacy & Security) is
//! `names` (default), `contents`, or `off`; `off` also deletes the index.

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::Waker;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

pub const MAX_RESULTS: usize = 6;
const MAX_FILES: usize = 200_000;
const MAX_DEPTH: usize = 16;
const STALE_AFTER: Duration = Duration::from_secs(30 * 60);
/// Text files indexed for their words at most this large.
const MAX_TEXT_FILE: u64 = 256 * 1024;
/// Distinct words kept per file.
const MAX_WORDS: usize = 2_000;
/// The whole index never grows past this.
const MAX_INDEX_BYTES: u64 = 64 * 1024 * 1024;

const SKIPPED_DIRS: [&str; 10] = [
    "node_modules",
    "target",
    "__pycache__",
    "venv",
    ".venv",
    "build",
    "dist",
    "Trash",
    "snap",
    "go",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Names,
    Contents,
}

impl Mode {
    pub fn from_config(config: &crystal_config::Config) -> Self {
        match config.preference("desktop_search", "names") {
            "off" => Self::Off,
            "contents" => Self::Contents,
            _ => Self::Names,
        }
    }
}

fn index_path() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .map(|cache| cache.join("crystal/search-index"))
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn text_extension(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        ".txt",
        ".md",
        ".markdown",
        ".org",
        ".rst",
        ".tex",
        ".csv",
        ".json",
        ".toml",
        ".yaml",
        ".yml",
        ".ini",
        ".conf",
        ".log",
        ".rs",
        ".py",
        ".js",
        ".ts",
        ".c",
        ".h",
        ".cpp",
        ".go",
        ".java",
        ".sh",
        ".html",
        ".css",
        ".xml",
        ".srt",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

/// The distinct lowercase words (3+ letters) of `text`, at most
/// [`MAX_WORDS`].
pub fn words(text: &str) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 3 && word.len() <= 40)
    {
        seen.insert(word.to_lowercase());
        if seen.len() >= MAX_WORDS {
            break;
        }
    }
    seen.into_iter().collect()
}

/// One index line: `D` or `F`, a tab, the path relative to home, and for
/// text files a tab and their words.
fn write_index(
    root: &Path,
    out: &mut impl Write,
    mode: Mode,
    cancel: &AtomicBool,
) -> std::io::Result<()> {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let (mut count, mut bytes) = (0usize, 0u64);
    while let Some((dir, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) || count >= MAX_FILES || bytes >= MAX_INDEX_BYTES {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.starts_with('.') || name.contains(['\t', '\n']) {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let relative = relative.to_string_lossy();
            if kind.is_dir() {
                if SKIPPED_DIRS.contains(&name) || depth >= MAX_DEPTH {
                    continue;
                }
                let line = format!("D\t{relative}\n");
                bytes += line.len() as u64;
                out.write_all(line.as_bytes())?;
                stack.push((path, depth + 1));
            } else if kind.is_file() {
                let mut line = format!("F\t{relative}");
                if mode == Mode::Contents
                    && text_extension(name)
                    && entry
                        .metadata()
                        .is_ok_and(|meta| meta.len() <= MAX_TEXT_FILE)
                    && let Ok(text) = std::fs::read_to_string(&path)
                {
                    line.push('\t');
                    line.push_str(&words(&text).join(" "));
                }
                line.push('\n');
                bytes += line.len() as u64;
                out.write_all(line.as_bytes())?;
            }
            count += 1;
            if count >= MAX_FILES || bytes >= MAX_INDEX_BYTES {
                break;
            }
        }
    }
    Ok(())
}

static BUILDING: AtomicBool = AtomicBool::new(false);

/// Rebuilds the index in the background when it is missing or stale, or
/// deletes it when search is off. Called as Start opens.
pub fn refresh(mode: Mode) {
    let (Some(path), Some(root)) = (index_path(), home()) else {
        return;
    };
    if mode == Mode::Off {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let fresh = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| SystemTime::now().duration_since(time).ok())
        .is_some_and(|age| age < STALE_AFTER);
    let wanted_contents = mode == Mode::Contents;
    let has_contents = path.with_extension("contents").exists();
    if fresh && wanted_contents == has_contents {
        return;
    }
    if BUILDING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("shell-search-index".into())
        .spawn(move || {
            // Background work: let the kernel batch its wakeups.
            let _ = crystal_sys::process::set_timer_slack(Duration::from_millis(50));
            let cancel = AtomicBool::new(false);
            let staging = path.with_extension("new");
            let built = (|| {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                let mut out = BufWriter::new(std::fs::File::create(&staging)?);
                write_index(&root, &mut out, mode, &cancel)?;
                out.flush()?;
                drop(out);
                std::fs::rename(&staging, &path)?;
                let marker = path.with_extension("contents");
                if wanted_contents {
                    std::fs::write(marker, b"")?;
                } else {
                    let _ = std::fs::remove_file(marker);
                }
                Ok::<_, std::io::Error>(())
            })();
            if built.is_err() {
                let _ = std::fs::remove_file(&staging);
            }
            BUILDING.store(false, Ordering::Release);
        });
}

/// A file Start found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub path: PathBuf,
    pub name: String,
    pub directory: bool,
    /// Matched by the words inside, not the name.
    pub by_contents: bool,
}

/// How well a line matches; lower is better, `None` is no match.
pub fn score(line: &str, query: &str) -> Option<(u8, bool)> {
    let mut fields = line.splitn(3, '\t');
    let _kind = fields.next()?;
    let path = fields.next()?;
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    if name.starts_with(query) {
        return Some((0, false));
    }
    if name.contains(query) {
        return Some((1, false));
    }
    if path.to_lowercase().contains(query) {
        return Some((2, false));
    }
    let words = fields.next()?;
    let terms: Vec<&str> = query.split_whitespace().collect();
    (!terms.is_empty()
        && terms
            .iter()
            .all(|term| words.split(' ').any(|word| word.starts_with(term))))
    .then_some((3, true))
}

fn run_query(
    index: &Path,
    root: &Path,
    query: &str,
    generation: u64,
    current: &AtomicU64,
) -> Vec<Hit> {
    let Ok(file) = std::fs::File::open(index) else {
        return Vec::new();
    };
    let mut best: Vec<(u8, usize, Hit)> = Vec::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if current.load(Ordering::Relaxed) != generation {
            return Vec::new();
        }
        let Some((rank, by_contents)) = score(&line, query) else {
            continue;
        };
        let mut fields = line.splitn(3, '\t');
        let directory = fields.next() == Some("D");
        let Some(relative) = fields.next() else {
            continue;
        };
        let depth = relative.matches('/').count();
        if best.len() == MAX_RESULTS
            && best
                .last()
                .is_some_and(|(r, d, _)| (*r, *d) <= (rank, depth))
        {
            continue;
        }
        let path = root.join(relative);
        best.push((
            rank,
            depth,
            Hit {
                name: path
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                path,
                directory,
                by_contents,
            },
        ));
        best.sort_by_key(|(rank, depth, _)| (*rank, *depth));
        best.truncate(MAX_RESULTS);
    }
    best.into_iter()
        .map(|(_, _, hit)| hit)
        .filter(|hit| hit.path.exists())
        .collect()
}

/// A query's generation and its hits.
type Generation = (u64, Vec<Hit>);

/// Runs queries one at a time on a worker; a newer query cancels the
/// older one.
pub struct Search {
    waker: Arc<Waker>,
    generation: Arc<AtomicU64>,
    results: Arc<Mutex<Option<Generation>>>,
    pub hits: Vec<Hit>,
    pub query: String,
}

impl std::fmt::Debug for Search {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Search")
            .field("query", &self.query)
            .field("hits", &self.hits.len())
            .finish()
    }
}

impl Search {
    pub fn new() -> Option<Self> {
        Some(Self {
            waker: Arc::new(Waker::new().ok()?),
            generation: Arc::new(AtomicU64::new(0)),
            results: Arc::new(Mutex::new(None)),
            hits: Vec::new(),
            query: String::new(),
        })
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.waker.as_fd()
    }

    /// Searches for `query` (at least two characters) in the background.
    pub fn start(&mut self, query: &str) {
        let query = query.trim().to_lowercase();
        if query == self.query {
            return;
        }
        self.query.clone_from(&query);
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.hits.clear();
        if query.chars().count() < 2 {
            return;
        }
        let (Some(index), Some(root)) = (index_path(), home()) else {
            return;
        };
        let (current, results, waker) = (
            Arc::clone(&self.generation),
            Arc::clone(&self.results),
            Arc::clone(&self.waker),
        );
        let _ = std::thread::Builder::new()
            .name("shell-search".into())
            .spawn(move || {
                let hits = run_query(&index, &root, &query, generation, &current);
                if current.load(Ordering::Relaxed) == generation {
                    if let Ok(mut slot) = results.lock() {
                        *slot = Some((generation, hits));
                    }
                    waker.wake();
                }
            });
    }

    /// Takes the newest results; returns whether they changed.
    pub fn ready(&mut self) -> bool {
        let _ = self.waker.drain();
        let Some((generation, hits)) = self.results.lock().ok().and_then(|mut slot| slot.take())
        else {
            return false;
        };
        if generation != self.generation.load(Ordering::Acquire) || hits == self.hits {
            return false;
        }
        self.hits = hits;
        true
    }

    pub fn clear(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.query.clear();
        self.hits.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_names_and_words_and_ranks_matches() {
        let root = std::env::temp_dir().join(format!("shell-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Documents/taxes")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::create_dir_all(root.join("project/node_modules/pkg")).unwrap();
        std::fs::write(root.join("Documents/taxes/receipts-2026.pdf"), b"").unwrap();
        std::fs::write(
            root.join("Documents/recipe.md"),
            "Lemon drizzle cake with poppy seeds",
        )
        .unwrap();
        std::fs::write(root.join(".hidden/secret-taxes.txt"), b"x").unwrap();
        std::fs::write(root.join("project/node_modules/pkg/taxes.js"), b"x").unwrap();
        let mut index = Vec::new();
        write_index(&root, &mut index, Mode::Contents, &AtomicBool::new(false)).unwrap();
        let text = String::from_utf8(index).unwrap();
        assert!(!text.contains("secret"));
        assert!(!text.contains("node_modules"));
        assert!(text.contains("F\tDocuments/recipe.md\tcake drizzle lemon poppy seeds with"));
        let path = root.join("index");
        std::fs::write(&path, &text).unwrap();
        let generation = AtomicU64::new(1);
        let hits = run_query(&path, &root, "tax", 1, &generation);
        assert_eq!(hits[0].name, "taxes");
        assert!(hits[0].directory);
        assert_eq!(hits[1].name, "receipts-2026.pdf");
        let hits = run_query(&path, &root, "poppy cake", 1, &generation);
        assert_eq!(hits.len(), 1);
        assert!(hits[0].by_contents);
        // A newer query stops an older one.
        assert!(run_query(&path, &root, "tax", 0, &generation).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scores_lines() {
        assert_eq!(score("F\tDocuments/Report.pdf", "rep"), Some((0, false)));
        assert_eq!(score("F\tDocuments/Report.pdf", "port"), Some((1, false)));
        assert_eq!(score("F\tDocuments/Report.pdf", "docu"), Some((2, false)));
        assert_eq!(score("F\ta.txt\tapple banana", "ban app"), Some((3, true)));
        assert_eq!(score("F\ta.txt\tapple", "cherry"), None);
        assert_eq!(words("The the THE cat sat"), ["cat", "sat", "the"]);
    }
}
