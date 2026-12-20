//! Enrolled-root registry (`roots.json`, architecture §5.1).
//!
//! ```json
//! { "schema_version": 1, "roots": [ { "id": "3f9c2a1b7d4e5f60",
//!   "path": "/Users/x/Projects/sora", "name": "sora",
//!   "added_at_unix_ms": 1797777777000 } ] }
//! ```
//!
//! Registry mutations are performed under [`super::lock::RegistryLock`] by the
//! indexer commands. Readers take no lock.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{RootId, SCHEMA_VERSION, write_atomic};
use crate::config::AppPaths;
use crate::error::{Result, SeekError};

/// One enrolled root as stored in `roots.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrolledRoot {
    /// 16 lowercase hex characters ([`RootId`]).
    pub id: String,
    /// Absolute canonical directory path.
    pub path: String,
    /// Basename used for display and selectors.
    pub name: String,
    pub added_at_unix_ms: u64,
}

impl EnrolledRoot {
    pub fn root_id(&self) -> Option<RootId> {
        RootId::from_hex(&self.id)
    }

    pub fn path_buf(&self) -> PathBuf {
        PathBuf::from(&self.path)
    }
}

/// The full registry document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registry {
    pub schema_version: u32,
    pub roots: Vec<EnrolledRoot>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl Registry {
    pub fn new() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            roots: Vec::new(),
        }
    }

    /// Load `<data_dir>/roots.json`; a missing file is an empty registry.
    pub fn load(paths: &AppPaths) -> Result<Self> {
        Self::load_from(&paths.registry_path())
    }

    /// Load a registry document from an explicit path.
    pub fn load_from(path: &Path) -> Result<Self> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::new()),
            Err(source) => {
                return Err(SeekError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        let parsed: Registry = serde_json::from_slice(&bytes).map_err(|err| {
            SeekError::Other(format!("cannot parse registry {}: {err}", path.display()))
        })?;
        if parsed.schema_version != SCHEMA_VERSION {
            return Err(SeekError::Other(format!(
                "incompatible registry {} schema version {} (expected {SCHEMA_VERSION})",
                path.display(),
                parsed.schema_version
            )));
        }
        for root in &parsed.roots {
            if root.root_id().is_none() {
                return Err(SeekError::Other(format!(
                    "invalid root id {:?} in registry {}",
                    root.id,
                    path.display()
                )));
            }
            if root.path.is_empty() {
                return Err(SeekError::Other(format!(
                    "empty root path in registry {}",
                    path.display()
                )));
            }
        }
        Ok(parsed)
    }

    /// Atomically rewrite `<data_dir>/roots.json` (caller holds the registry lock).
    pub fn save(&self, paths: &AppPaths) -> Result<()> {
        let mut doc = self.clone();
        doc.schema_version = SCHEMA_VERSION;
        let mut bytes = serde_json::to_vec_pretty(&doc)
            .map_err(|err| SeekError::Other(format!("cannot serialize registry: {err}")))?;
        bytes.push(b'\n');
        write_atomic(&paths.registry_path(), &bytes)
    }

    /// Enrolled root that is the longest ancestor of `canonical` (including
    /// equality). Paths are compared component-wise.
    pub fn enrolled_ancestor(&self, canonical: &Path) -> Option<&EnrolledRoot> {
        let mut best: Option<&EnrolledRoot> = None;
        let mut best_len = 0usize;
        for root in &self.roots {
            let root_path = root.path_buf();
            if canonical.starts_with(&root_path) {
                let len = root_path.components().count();
                if best.is_none() || len > best_len {
                    best = Some(root);
                    best_len = len;
                }
            }
        }
        best
    }

    /// Exact canonical-path match.
    pub fn find_by_path(&self, canonical: &Path) -> Option<&EnrolledRoot> {
        self.roots.iter().find(|root| root.path_buf() == canonical)
    }

    pub fn find_by_id(&self, id: RootId) -> Option<&EnrolledRoot> {
        self.roots.iter().find(|root| root.root_id() == Some(id))
    }

    /// Roots sorted by path string (global display order).
    pub fn sorted_by_path(&self) -> Vec<&EnrolledRoot> {
        let mut roots: Vec<&EnrolledRoot> = self.roots.iter().collect();
        roots.sort_by(|a, b| a.path.cmp(&b.path));
        roots
    }

    /// Existing root that equals, contains, or is contained by `canonical`.
    pub fn conflict_with(&self, canonical: &Path) -> Option<&EnrolledRoot> {
        self.roots.iter().find(|root| {
            let root_path = root.path_buf();
            canonical == root_path
                || canonical.starts_with(&root_path)
                || root_path.starts_with(canonical)
        })
    }

    /// Display name for a root path (final path component, lossy).
    pub fn name_for_path(path: &Path) -> String {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned())
    }

    /// Resolve an `index status` / `remove` / `rebuild` selector.
    ///
    /// Order: exact root id, canonical path (exact or inside), then a unique
    /// root name. Missing paths that match a root's stored path lexically also
    /// resolve (so a deleted root can still be inspected or removed).
    pub fn resolve_selector(&self, selector: &Path) -> Result<&EnrolledRoot> {
        let text = selector.to_string_lossy();
        if let Some(id) = RootId::from_hex(&text)
            && let Some(root) = self.find_by_id(id)
        {
            return Ok(root);
        }

        let canonical = std::fs::canonicalize(selector).ok();
        if let Some(canonical) = &canonical {
            if let Some(root) = self.find_by_path(canonical) {
                return Ok(root);
            }
            if let Some(root) = self.enrolled_ancestor(canonical) {
                return Ok(root);
            }
        }
        if let Some(root) = self.roots.iter().find(|root| root.path_buf() == selector) {
            return Ok(root);
        }

        // Unique name match (raw selector or, if canonicalized, its basename).
        let name_match = {
            let raw = text.as_ref();
            let mut matches: Vec<&EnrolledRoot> =
                self.roots.iter().filter(|root| root.name == raw).collect();
            if matches.is_empty()
                && let Some(canonical) = &canonical
                && let Some(base) = canonical.file_name()
            {
                let base = base.to_string_lossy();
                matches = self.roots.iter().filter(|root| root.name == base).collect();
            }
            matches
        };
        match name_match.len() {
            1 => Ok(name_match[0]),
            0 => Err(SeekError::RootNotEnrolled {
                path: selector.to_path_buf(),
            }),
            _ => Err(SeekError::InvalidArgs(format!(
                "root selector '{}' is ambiguous; use the root id or full path",
                selector.display()
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(id: &str, path: &str, name: &str) -> EnrolledRoot {
        EnrolledRoot {
            id: id.to_string(),
            path: path.to_string(),
            name: name.to_string(),
            added_at_unix_ms: 1,
        }
    }

    #[test]
    fn registry_round_trip_and_missing_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_data_dir(dir.path());
        let empty = Registry::load(&paths).unwrap();
        assert!(empty.roots.is_empty());
        assert_eq!(empty.schema_version, SCHEMA_VERSION);

        let mut registry = Registry::new();
        registry
            .roots
            .push(root("3f9c2a1b7d4e5f60", "/tmp/proj", "proj"));
        paths.ensure_layout().unwrap();
        registry.save(&paths).unwrap();
        let loaded = Registry::load(&paths).unwrap();
        assert_eq!(loaded, registry);
        // File mode is private on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(paths.registry_path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn enrolled_ancestor_picks_longest_prefix() {
        let mut registry = Registry::new();
        registry.roots.push(root("aaaaaaaaaaaaaaaa", "/a", "a"));
        registry.roots.push(root("bbbbbbbbbbbbbbbb", "/a/b", "b"));
        let found = registry
            .enrolled_ancestor(Path::new("/a/b/c/d.rs"))
            .unwrap();
        assert_eq!(found.name, "b");
        let found = registry.enrolled_ancestor(Path::new("/a/other")).unwrap();
        assert_eq!(found.name, "a");
        assert!(registry.enrolled_ancestor(Path::new("/x")).is_none());
        // Component-wise: "/ab" is not inside "/a".
        assert!(registry.enrolled_ancestor(Path::new("/ab")).is_none());
    }

    #[test]
    fn conflict_detection_equality_inside_and_containing() {
        let mut registry = Registry::new();
        registry
            .roots
            .push(root("aaaaaaaaaaaaaaaa", "/x/proj", "proj"));
        assert!(registry.conflict_with(Path::new("/x/proj")).is_some());
        assert!(registry.conflict_with(Path::new("/x/proj/sub")).is_some());
        assert!(registry.conflict_with(Path::new("/x")).is_some());
        assert!(registry.conflict_with(Path::new("/x/proj2")).is_none());
        assert!(registry.conflict_with(Path::new("/y")).is_none());
    }
}
