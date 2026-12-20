//! Root-relative search scope inside an enrolled root.

use std::path::Path;

// ── Scope ───────────────────────────────────────────────────────────────────

/// Root-relative search scope inside an enrolled root.
///
/// `rel_path` is `/`-separated raw bytes relative to the enrolled root; empty
/// means the whole root. `file_only` is set when the `PATH` argument resolved
/// to a single file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    pub rel_path: Vec<u8>,
    pub file_only: bool,
}

impl Scope {
    pub fn all() -> Self {
        Self::default()
    }

    pub fn from_rel(rel_path: Vec<u8>, file_only: bool) -> Self {
        Self {
            rel_path,
            file_only,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rel_path.is_empty()
    }

    /// True when `rel` (enrolled-root-relative bytes) is in this scope.
    pub fn contains_path(&self, rel: &[u8]) -> bool {
        if self.rel_path.is_empty() {
            return true;
        }
        if self.file_only {
            return rel == self.rel_path.as_slice();
        }
        contains_scope(&self.rel_path, rel)
    }

    /// True when directory `rel` is strictly below the scope (the search root
    /// directory itself is never reported, matching walker depth-0 semantics).
    pub fn contains_dir(&self, rel: &[u8]) -> bool {
        if self.file_only || rel.is_empty() {
            return false;
        }
        if self.rel_path.is_empty() {
            return true;
        }
        rel.len() > self.rel_path.len()
            && rel.starts_with(&self.rel_path)
            && rel[self.rel_path.len()] == b'/'
    }

    /// Enrolled-root-relative path of the scope's root directory. For a
    /// single-file scope this is the file's parent directory (empty when the
    /// file sits directly in the enrolled root).
    pub fn root_rel(&self) -> &[u8] {
        if !self.file_only {
            return &self.rel_path;
        }
        match self.rel_path.iter().rposition(|&byte| byte == b'/') {
            Some(index) => &self.rel_path[..index],
            None => b"",
        }
    }

    /// Path relative to the scope root directory (the explicit `PATH` root
    /// used for filtering): for an ordinary directory scope this strips
    /// `root_rel()`, and for a single-file scope it yields the file's basename.
    pub fn path_from_root<'a>(&self, rel: &'a [u8]) -> &'a [u8] {
        let root = self.root_rel();
        if root.is_empty() {
            rel
        } else if rel.len() > root.len() && rel.starts_with(root) && rel[root.len()] == b'/' {
            &rel[root.len() + 1..]
        } else {
            rel
        }
    }

    /// Strip the scope prefix, yielding a path relative to the search root
    /// (the `PATH` argument) for display.
    pub fn strip_for_display<'a>(&self, rel: &'a [u8]) -> &'a [u8] {
        if self.rel_path.is_empty() {
            return rel;
        }
        if rel == self.rel_path.as_slice() {
            return b"";
        }
        if rel.len() > self.rel_path.len()
            && rel.starts_with(&self.rel_path)
            && rel[self.rel_path.len()] == b'/'
        {
            return &rel[self.rel_path.len() + 1..];
        }
        rel
    }
}

fn contains_scope(scope: &[u8], rel: &[u8]) -> bool {
    if scope.is_empty() {
        return true;
    }
    if rel == scope {
        return true;
    }
    rel.len() > scope.len() && rel.starts_with(scope) && rel[scope.len()] == b'/'
}

/// Compute the scope of `canonical` inside `enrolled_root`.
pub fn scope_for_path(enrolled_root: &Path, canonical: &Path, file_only: bool) -> Scope {
    match canonical.strip_prefix(enrolled_root) {
        Ok(rel) => Scope::from_rel(crate::storage::path_to_rel_bytes(rel), file_only),
        Err(_) => Scope::all(),
    }
}
