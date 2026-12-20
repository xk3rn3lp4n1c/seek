//! Advisory writer locks (`locks/roots.lock`, `locks/root-<id>.lock`).
//!
//! Uses the standard library file locking API (`File::try_lock`, stable since
//! Rust 1.89) polled every 25 ms up to a timeout. Locks are only held by
//! writers (`index add/rebuild/remove/clear`, and the daemon's indexer); readers
//! never lock. Lock files are created 0600 and never deleted.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::RootId;
use crate::config::{AppPaths, create_private_dir_all};
use crate::error::{Result, SeekError};

/// Default wait for a root writer lock (`index rebuild` waits up to 5 s).
pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Exclusive writer lock for one root's index generations.
#[derive(Debug)]
pub struct RootLock {
    file: File,
    #[allow(dead_code)]
    path: PathBuf,
}

/// Exclusive lock serializing `roots.json` mutations.
#[derive(Debug)]
pub struct RegistryLock {
    file: File,
    #[allow(dead_code)]
    path: PathBuf,
}

impl RootLock {
    /// Acquire the writer lock for `root_id`, waiting up to `timeout`.
    pub fn acquire(paths: &AppPaths, root_id: RootId, timeout: Duration) -> Result<Self> {
        let display = paths.root_dir(&root_id);
        Self::acquire_for(paths, root_id, &display, timeout)
    }

    /// Like [`RootLock::acquire`] but reports `root_display` in busy errors.
    pub fn acquire_for(
        paths: &AppPaths,
        root_id: RootId,
        root_display: &Path,
        timeout: Duration,
    ) -> Result<Self> {
        create_private_dir_all(&paths.locks_dir())?;
        let path = paths.root_lock_path(&root_id);
        let file = open_lock_file(&path)?;
        wait_for_lock(&file, &path, timeout, || SeekError::IndexBusy {
            root: root_display.to_path_buf(),
            message: "another seek process is updating this index".to_string(),
        })?;
        Ok(Self { file, path })
    }
}

impl RegistryLock {
    /// Acquire the registry writer lock, waiting up to `timeout`.
    pub fn acquire(paths: &AppPaths, timeout: Duration) -> Result<Self> {
        create_private_dir_all(&paths.locks_dir())?;
        let path = paths.registry_lock_path();
        let file = open_lock_file(&path)?;
        wait_for_lock(&file, &path, timeout, || SeekError::IndexBusy {
            root: paths.data_dir().to_path_buf(),
            message: "another seek process is updating the root registry".to_string(),
        })?;
        Ok(Self { file, path })
    }
}

// `File::unlock`/`try_lock` are stable since Rust 1.89; the crate MSRV is 1.85
// but the architecture (§5.4, §11) mandates the std file-locking API.
#[allow(clippy::incompatible_msrv)]
impl Drop for RootLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[allow(clippy::incompatible_msrv)]
impl Drop for RegistryLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn open_lock_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).map_err(|source| SeekError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = file.metadata() {
            let mode = metadata.permissions().mode();
            if mode & 0o077 != 0 {
                let mut permissions = metadata.permissions();
                permissions.set_mode(0o600);
                let _ = file.set_permissions(permissions);
            }
        }
    }
    Ok(file)
}

#[allow(clippy::incompatible_msrv)]
fn wait_for_lock(
    file: &File,
    path: &Path,
    timeout: Duration,
    busy: impl FnOnce() -> SeekError,
) -> Result<()> {
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) => {
                if started.elapsed() >= timeout {
                    return Err(busy());
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(TryLockError::Error(source)) => {
                return Err(SeekError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_lock_is_exclusive_and_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_data_dir(dir.path());
        let id = RootId([5u8; 8]);
        let first = RootLock::acquire(&paths, id, Duration::from_millis(50)).unwrap();
        let start = Instant::now();
        let err = RootLock::acquire(&paths, id, Duration::from_millis(120)).unwrap_err();
        assert!(start.elapsed() >= Duration::from_millis(100));
        match err {
            SeekError::IndexBusy { message, .. } => {
                assert!(message.contains("another seek process"));
            }
            other => panic!("unexpected error: {other}"),
        }
        drop(first);
        // Releasing allows a new writer.
        let _second = RootLock::acquire(&paths, id, Duration::from_millis(50)).unwrap();
        // Different roots have independent locks.
        let _other =
            RootLock::acquire(&paths, RootId([6u8; 8]), Duration::from_millis(50)).unwrap();
    }

    #[test]
    fn registry_lock_is_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_data_dir(dir.path());
        let first = RegistryLock::acquire(&paths, Duration::from_millis(50)).unwrap();
        assert!(RegistryLock::acquire(&paths, Duration::from_millis(80)).is_err());
        drop(first);
        let _second = RegistryLock::acquire(&paths, Duration::from_millis(50)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(paths.registry_lock_path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
