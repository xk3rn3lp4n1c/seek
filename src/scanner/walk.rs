//! Walker configuration, entry classification and candidate file reading.

use std::fs;
use std::io::Read;
use std::path::{Component, Path};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use ignore::{DirEntry, WalkBuilder};

use crate::policy::{
    FilterConfig, is_default_skip_dir_name, is_sensitive_dir_name, is_sensitive_file_name,
};
use crate::search::{DisplayPath, PruneCounts, SearchRoot, SkipCounts};

/// Number of leading file bytes probed for a NUL byte (binary detection).
pub const BINARY_PROBE_LEN: usize = 8192;

/// Initial capacity when reading a candidate file (larger files grow the buffer).
const READ_INITIAL_CAP: u64 = 1024 * 1024;

/// Reason a path was excluded from results (classification precedence, §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// Sensitive directory (prunes) or sensitive file basename.
    Sensitive,
    /// Directory in the default-skip list (unless `--no-ignore`).
    DefaultDir,
    /// Symlink entry when `follow_links` is off.
    Symlink,
    /// Not a regular file or directory (FIFO, socket, device).
    NonRegular,
    /// File extension not in the active `--ext` filter.
    Ext,
    /// File larger than `max_file_size`.
    TooLarge,
    /// One of the first 8192 bytes is NUL.
    Binary,
    /// Opening or reading the file failed (warning + count, never fatal).
    Unreadable,
}

/// Atomic skip counters shared by the walker's `filter_entry` predicate.
///
/// Counts entries pruned or skipped before opening. Binary/unreadable files are
/// counted by the scan visitor instead (they require an open/read).
#[derive(Debug, Default)]
pub struct WalkCounters {
    pub sensitive: AtomicU64,
    pub default_dir: AtomicU64,
    pub symlink: AtomicU64,
    pub ext: AtomicU64,
    pub too_large: AtomicU64,
}

impl WalkCounters {
    pub fn record(&self, reason: &SkipReason) {
        let counter = match reason {
            SkipReason::Sensitive => &self.sensitive,
            SkipReason::DefaultDir => &self.default_dir,
            SkipReason::Symlink => &self.symlink,
            SkipReason::Ext => &self.ext,
            SkipReason::TooLarge => &self.too_large,
            SkipReason::NonRegular | SkipReason::Binary | SkipReason::Unreadable => return,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Pruned-directory/entry counts collected so far.
    pub fn pruned(&self) -> PruneCounts {
        PruneCounts {
            sensitive: self.sensitive.load(Ordering::Relaxed),
            default_dir: self.default_dir.load(Ordering::Relaxed),
            symlink: self.symlink.load(Ordering::Relaxed),
        }
    }

    /// Skipped-file counts collected so far (binary/unreadable are always zero here).
    pub fn skipped(&self) -> SkipCounts {
        SkipCounts {
            ext: self.ext.load(Ordering::Relaxed),
            too_large: self.too_large.load(Ordering::Relaxed),
            binary: 0,
            unreadable: 0,
        }
    }
}

/// True when `root` lies inside a git repository: any ancestor (including
/// `root` itself) contains a `.git` entry.
///
/// The entry may be a directory (regular repository) or a file (worktree or
/// submodule), so existence is checked rather than `is_dir()`. A root that
/// cannot be canonicalized falls back to the raw path.
pub(crate) fn in_git_repo(root: &Path) -> bool {
    let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    canonical
        .ancestors()
        .any(|dir| fs::symlink_metadata(dir.join(".git")).is_ok())
}

/// Apply the shared walker policy configuration to `builder`.
///
/// One builder per root, never multi-root: it gives root attribution, correct
/// ignore-file anchoring and Windows drive safety.
///
/// Git semantics are hybrid: inside a repository, `.gitignore` rules from the
/// root and its parent directories up to the repository boundary apply
/// (ripgrep parity), so searching a subdirectory respects the repository's
/// `.gitignore`. Outside a repository, ignore files at or under `root` still
/// apply, but ancestor ignore files (for example a home-directory
/// `.gitignore` containing `*`) are never loaded.
pub(crate) fn configure_walk_builder(builder: &mut WalkBuilder, root: &Path, f: &FilterConfig) {
    builder.threads(f.threads.max(1));
    builder.hidden(!f.hidden);
    builder.ignore(!f.no_ignore);
    builder.git_ignore(!f.no_ignore);
    builder.git_global(!f.no_ignore);
    builder.git_exclude(!f.no_ignore);
    if in_git_repo(root) {
        builder.parents(true);
        builder.require_git(true);
    } else {
        builder.parents(false);
        builder.require_git(false);
    }
    builder.follow_links(f.follow_links);
    builder.max_filesize(None);
    if !f.no_ignore {
        builder.add_custom_ignore_filename(".seekignore");
    }
}

/// Build a configured walker for `root` with the policy filter predicate.
pub fn walk_builder(root: &Path, f: &FilterConfig) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    configure_walk_builder(&mut builder, root, f);
    let cfg = f.clone();
    builder.filter_entry(move |entry| classify_entry(entry, &cfg).is_none());
    builder
}

/// Like [`walk_builder`], but also returns the counters recorded by the
/// `filter_entry` predicate (policy-pruned entries and pre-open skips).
pub fn walk_builder_counted(root: &Path, f: &FilterConfig) -> (WalkBuilder, Arc<WalkCounters>) {
    let counters = Arc::new(WalkCounters::default());
    let builder = walk_builder_with_counters(root, f, counters.clone());
    (builder, counters)
}

pub(super) fn walk_builder_with_counters(
    root: &Path,
    f: &FilterConfig,
    counters: Arc<WalkCounters>,
) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    configure_walk_builder(&mut builder, root, f);
    let cfg = f.clone();
    builder.filter_entry(move |entry| match classify_entry(entry, &cfg) {
        None => true,
        Some(reason) => {
            counters.record(&reason);
            false
        }
    });
    builder
}

/// Policy-level classification of a walk entry (first hit wins, §4).
///
/// Hidden filtering and ignore files are applied by the `ignore` crate before
/// this predicate runs. Returns `None` when the entry may be visited.
///
/// This is also used for explicit single-file roots, which the ignore walker
/// never passes through `filter_entry`.
pub fn classify_entry(entry: &DirEntry, f: &FilterConfig) -> Option<SkipReason> {
    let file_type = entry.file_type();
    let is_dir = file_type.map(|t| t.is_dir()).unwrap_or(false);
    let is_symlink = file_type.map(|t| t.is_symlink()).unwrap_or(false) || entry.path_is_symlink();
    let name = entry.path().file_name().and_then(|n| n.to_str());

    // 1. Sensitive directory (prunes) or sensitive file basename.
    if !f.include_sensitive
        && let Some(name) = name
        && ((is_dir && is_sensitive_dir_name(name)) || (!is_dir && is_sensitive_file_name(name)))
    {
        return Some(SkipReason::Sensitive);
    }

    // (2. hidden is handled by the ignore crate's hidden filter.)

    // 3. Default-skip directories, unless --no-ignore.
    if is_dir
        && !f.no_ignore
        && let Some(name) = name
        && is_default_skip_dir_name(name)
    {
        return Some(SkipReason::DefaultDir);
    }

    // (4. ignore files are handled by the ignore crate.)

    // 5. Symlinks, unless --follow.
    if !f.follow_links && is_symlink {
        return Some(SkipReason::Symlink);
    }

    // 6. Anything that is neither a regular file nor a directory.
    let is_file = file_type.map(|t| t.is_file()).unwrap_or(false);
    if !is_file && !is_dir {
        return Some(SkipReason::NonRegular);
    }

    // 7. Extension filter (files only; directories are never filtered by ext).
    if is_file
        && !f.ext.is_empty()
        && !file_ext(entry.path()).is_some_and(|ext| f.ext.iter().any(|allowed| allowed == &ext))
    {
        return Some(SkipReason::Ext);
    }

    // 8. Size limit (files only, 0 = unlimited).
    if is_file
        && f.max_file_size > 0
        && let Ok(metadata) = entry.metadata()
        && metadata.len() > f.max_file_size
    {
        return Some(SkipReason::TooLarge);
    }

    None
}

/// Content of a successfully read candidate file.
#[derive(Clone, Debug)]
pub struct FileContent {
    pub bytes: Vec<u8>,
    pub size: u64,
    pub mtime_ns: i64,
}

/// Failure while reading a candidate: a classified skip or an I/O error.
#[derive(Debug)]
pub enum SkipReasonOrIo {
    Skip(SkipReason),
    Io(std::io::Error),
}

impl From<std::io::Error> for SkipReasonOrIo {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Stat, size check, read and NUL-probe a candidate file.
///
/// Reads at most `max_file_size + 1` bytes when a limit is set, so a file that
/// grows between stat and read cannot exhaust memory. With `max_file_size == 0`
/// the file is read in full (documented as unlimited).
pub fn read_candidate(path: &Path, max_file_size: u64) -> Result<FileContent, SkipReasonOrIo> {
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(SkipReasonOrIo::Skip(SkipReason::NonRegular));
    }
    let meta_size = metadata.len();
    if max_file_size > 0 && meta_size > max_file_size {
        return Err(SkipReasonOrIo::Skip(SkipReason::TooLarge));
    }
    let mtime_ns = mtime_ns(&metadata);
    let file = fs::File::open(path)?;
    let mut bytes: Vec<u8> = Vec::with_capacity(meta_size.min(READ_INITIAL_CAP) as usize);
    if max_file_size > 0 {
        let limit = max_file_size.saturating_add(1);
        file.take(limit).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max_file_size {
            return Err(SkipReasonOrIo::Skip(SkipReason::TooLarge));
        }
    } else {
        let mut file = file;
        file.read_to_end(&mut bytes)?;
    }
    let probe_len = bytes.len().min(BINARY_PROBE_LEN);
    if memchr::memchr(0, &bytes[..probe_len]).is_some() {
        return Err(SkipReasonOrIo::Skip(SkipReason::Binary));
    }
    let size = bytes.len() as u64;
    Ok(FileContent {
        bytes,
        size,
        mtime_ns,
    })
}

/// Lowercased file extension without the dot, or `None` when there is none.
pub fn file_ext(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_lowercase())
}

/// Modification time in nanoseconds since the Unix epoch (0 when unavailable or pre-1970).
pub fn mtime_ns(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// Build the display/absolute path record for a walker entry.
pub(crate) fn display_path_for(root: &SearchRoot, entry: &DirEntry) -> DisplayPath {
    let abs = entry.path().to_path_buf();
    let rel = entry
        .path()
        .strip_prefix(&root.abs_path)
        .unwrap_or(Path::new(""));
    let display = join_display(&root.display_prefix, &rel_display(rel));
    DisplayPath {
        display,
        abs,
        root: root.abs_path.clone(),
        root_id: root.root_id,
    }
}

/// Join a cleaned display prefix and a `/`-separated relative path.
pub(crate) fn join_display(prefix: &str, rel: &str) -> String {
    if rel.is_empty() {
        return prefix.to_string();
    }
    if prefix.is_empty() {
        return rel.to_string();
    }
    if prefix.ends_with('/') {
        format!("{prefix}{rel}")
    } else {
        format!("{prefix}/{rel}")
    }
}

/// Render a root-relative path using `/` separators (lossy for non-UTF-8 names).
pub(crate) fn rel_display(rel: &Path) -> String {
    let mut out = String::new();
    for component in rel.components() {
        if let Component::Normal(name) = component {
            if !out.is_empty() {
                out.push('/');
            }
            out.push_str(&name.to_string_lossy());
        }
    }
    out
}

/// Clean a `PATH` argument into a display prefix (§2.3):
/// strips leading `./` and trailing `/`; `.` becomes the empty string; on
/// Windows `\` is normalized to `/`.
pub(crate) fn clean_display_prefix(arg: &Path) -> String {
    let raw = arg.to_string_lossy();
    #[cfg(windows)]
    let raw: String = raw.replace('\\', "/");
    let mut text: &str = &raw;
    while let Some(rest) = text.strip_prefix("./") {
        text = rest;
    }
    if text == "." {
        return String::new();
    }
    while text.len() > 1 && text.ends_with('/') {
        text = &text[..text.len() - 1];
    }
    text.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_display_prefix_rules() {
        assert_eq!(clean_display_prefix(Path::new(".")), "");
        assert_eq!(clean_display_prefix(Path::new("./")), "");
        assert_eq!(clean_display_prefix(Path::new("./.")), "");
        assert_eq!(clean_display_prefix(Path::new("./src")), "src");
        assert_eq!(clean_display_prefix(Path::new("./src/")), "src");
        assert_eq!(
            clean_display_prefix(Path::new("src/main.rs")),
            "src/main.rs"
        );
        assert_eq!(clean_display_prefix(Path::new("/abs/dir/")), "/abs/dir");
        assert_eq!(join_display("", "a/b.rs"), "a/b.rs");
        assert_eq!(join_display("src", "a/b.rs"), "src/a/b.rs");
        assert_eq!(join_display("/abs", "a.rs"), "/abs/a.rs");
        assert_eq!(join_display("", ""), "");
        assert_eq!(join_display("file.txt", ""), "file.txt");
    }
}
