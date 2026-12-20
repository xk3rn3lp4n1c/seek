//! Mapping `notify` events to root-relative watcher changes.

use std::path::Path;

use notify::{Event, EventKind};

use super::events::RawKind;

/// True for ignore files whose change alters the set of indexed files.
fn is_ignore_file(rel: &Path) -> bool {
    if let Some(name) = rel.file_name().and_then(|name| name.to_str())
        && matches!(name, ".gitignore" | ".ignore" | ".seekignore")
    {
        return true;
    }
    let bytes = crate::storage::path_to_rel_bytes(rel);
    bytes == b".git/info/exclude" || bytes.ends_with(b"/.git/info/exclude")
}

/// Map one `notify::Event` to raw changes relative to `root` (architecture §8).
///
/// - `Access` events are ignored.
/// - `need_rescan()` events become [`RawKind::RescanRoot`] (when relevant to
///   this root).
/// - Paths outside `root` are skipped.
/// - Changes to ignore files (`.gitignore`, `.ignore`, `.seekignore`,
///   `.git/info/exclude`) or events on the root itself become `RescanRoot`.
/// - Removed or no-longer-existing paths become `Remove(rel)`.
/// - Existing directories become `RescanDir(rel)`.
/// - Everything else becomes `Upsert(rel)`.
pub fn map_event(root: &Path, event: &Event) -> Vec<RawKind> {
    if matches!(event.kind, EventKind::Access(_)) {
        return Vec::new();
    }
    if event.need_rescan() {
        if event.paths.is_empty() {
            return vec![RawKind::RescanRoot];
        }
        let relevant = event
            .paths
            .iter()
            .any(|path| path.starts_with(root) || root.starts_with(path));
        return if relevant {
            vec![RawKind::RescanRoot]
        } else {
            Vec::new()
        };
    }

    let removed_kind = matches!(event.kind, EventKind::Remove(_));
    let mut out: Vec<RawKind> = Vec::new();
    for path in &event.paths {
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        if rel.as_os_str().is_empty() || is_ignore_file(rel) {
            return vec![RawKind::RescanRoot];
        }
        let exists = std::fs::symlink_metadata(path).is_ok();
        let kind = if removed_kind || !exists {
            RawKind::Remove(rel.to_path_buf())
        } else if std::fs::metadata(path)
            .map(|meta| meta.is_dir())
            .unwrap_or(false)
        {
            RawKind::RescanDir(rel.to_path_buf())
        } else {
            RawKind::Upsert(rel.to_path_buf())
        };
        if !out.contains(&kind) {
            out.push(kind);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, Flag, ModifyKind, RemoveKind};
    use std::path::PathBuf;

    #[test]
    fn ignore_files_are_detected() {
        assert!(is_ignore_file(Path::new(".gitignore")));
        assert!(is_ignore_file(Path::new("sub/.ignore")));
        assert!(is_ignore_file(Path::new("a/b/.seekignore")));
        assert!(is_ignore_file(Path::new(".git/info/exclude")));
        assert!(is_ignore_file(Path::new("repo/.git/info/exclude")));
        assert!(!is_ignore_file(Path::new("a.txt")));
        assert!(!is_ignore_file(Path::new(".git/config")));
    }

    #[test]
    fn access_and_outside_events_are_dropped() {
        let root = Path::new("/tmp/seek-watcher-unit-root");
        let mut event = Event::new(EventKind::Access(notify::event::AccessKind::Read));
        event.paths = vec![root.join("a.txt")];
        assert!(map_event(root, &event).is_empty());

        let mut event = Event::new(EventKind::Create(CreateKind::File));
        event.paths = vec![PathBuf::from("/somewhere/else/a.txt")];
        assert!(map_event(root, &event).is_empty());
    }

    #[test]
    fn rescan_flag_maps_to_root_rescan() {
        let root = Path::new("/tmp/seek-watcher-unit-root");
        let mut event = Event::new(EventKind::Other);
        event.attrs.set_flag(Flag::Rescan);
        assert_eq!(map_event(root, &event), vec![RawKind::RescanRoot]);
        // Unrelated path is ignored for this root.
        event.paths = vec![PathBuf::from("/somewhere/else")];
        assert!(map_event(root, &event).is_empty());
        // Ancestor of the root still triggers the rescan.
        event.paths = vec![PathBuf::from("/tmp")];
        assert_eq!(map_event(root, &event), vec![RawKind::RescanRoot]);
    }

    #[test]
    fn remove_kind_and_missing_paths_map_to_remove() {
        let root = Path::new("/tmp/seek-watcher-unit-root");
        let mut event = Event::new(EventKind::Remove(RemoveKind::File));
        event.paths = vec![root.join("gone.txt")];
        assert_eq!(
            map_event(root, &event),
            vec![RawKind::Remove(PathBuf::from("gone.txt"))]
        );
        // A non-remove kind for a path that no longer exists also means remove.
        let mut event = Event::new(EventKind::Modify(ModifyKind::Any));
        event.paths = vec![root.join("vanished.txt")];
        assert_eq!(
            map_event(root, &event),
            vec![RawKind::Remove(PathBuf::from("vanished.txt"))]
        );
    }

    #[test]
    fn ignore_file_changes_and_root_events_map_to_rescan_root() {
        let root = Path::new("/tmp/seek-watcher-unit-root");
        let mut event = Event::new(EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Content,
        )));
        event.paths = vec![root.join(".gitignore")];
        assert_eq!(map_event(root, &event), vec![RawKind::RescanRoot]);

        let mut event = Event::new(EventKind::Create(CreateKind::File));
        event.paths = vec![root.to_path_buf()];
        assert_eq!(map_event(root, &event), vec![RawKind::RescanRoot]);
    }

    #[test]
    fn existing_directory_maps_to_rescan_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.txt"), b"abc").unwrap();
        let mut event = Event::new(EventKind::Create(CreateKind::Folder));
        event.paths = vec![root.join("sub")];
        assert_eq!(
            map_event(&root, &event),
            vec![RawKind::RescanDir(PathBuf::from("sub"))]
        );
        let mut event = Event::new(EventKind::Create(CreateKind::File));
        event.paths = vec![root.join("sub/a.txt")];
        assert_eq!(
            map_event(&root, &event),
            vec![RawKind::Upsert(PathBuf::from("sub/a.txt"))]
        );
    }
}
