//! Persistent index storage (architecture §5).
//!
//! Layout under `<data_dir>` (see [`crate::config::AppPaths`]):
//!
//! ```text
//! roots.json                      Registry (0600, tmp+rename)
//! roots/<root_id>/
//!   current                       "7\n" (tmp+rename, fsync)
//!   gen-0000000007/
//!     meta.json                   GenerationMeta
//!     files.bin                   FilesTable
//!     trigrams.bin                TrigramIndex
//!   gen-0000000007.tmp/           in-progress build (removed on recovery)
//! locks/roots.lock, root-<root_id>.lock
//! ```
//!
//! All files are written 0600 and directories 0700 on Unix. Binary layouts are
//! little-endian and validated on load: a corrupt index never yields results and
//! never crashes the process.

pub mod files;
pub mod generation;
pub mod lock;
pub mod registry;
pub mod trigrams;

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{Result, SeekError};

/// Schema version stored in `meta.json`, `roots.json` and binary headers.
pub const SCHEMA_VERSION: u32 = 1;

/// Identifier of an enrolled root: 16 lowercase hex characters = the first
/// 8 bytes of `blake3(canonical_path_bytes)` (architecture §5.1).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct RootId(pub [u8; 8]);

impl RootId {
    /// Derive the id from a canonical root path.
    pub fn from_path(path: &Path) -> Self {
        let hash = blake3::hash(path.as_os_str().as_encoded_bytes());
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&hash.as_bytes()[..8]);
        Self(bytes)
    }

    /// 16-character lowercase hex representation.
    pub fn to_hex(self) -> String {
        let mut out = String::with_capacity(16);
        for byte in self.0 {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    /// Parse the 16-character lowercase (or uppercase) hex representation.
    pub fn from_hex(text: &str) -> Option<Self> {
        if text.len() != 16 || !text.is_ascii() {
            return None;
        }
        let mut bytes = [0u8; 8];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Self(bytes))
    }
}

impl fmt::Display for RootId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for RootId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RootId({})", self.to_hex())
    }
}

// ── Shared filesystem helpers ───────────────────────────────────────────────

/// Read exactly `buf.len()` bytes at `offset` without changing the file cursor.
#[cfg(unix)]
pub(crate) fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buf, offset)
}

/// Read exactly `buf.len()` bytes at `offset` without changing the file cursor.
#[cfg(windows)]
pub(crate) fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    let mut done = 0usize;
    while done < buf.len() {
        let read = file.seek_read(&mut buf[done..], offset + done as u64)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected end of file",
            ));
        }
        done += read;
    }
    Ok(())
}

/// Create or truncate a file readable only by the current user (0600 on Unix).
pub fn create_private_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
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
    tighten_file_permissions(path)?;
    Ok(file)
}

/// Ensure an existing file is 0600 on Unix (best effort, errors propagate).
#[cfg(unix)]
fn tighten_file_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = fs::metadata(path).map_err(|source| SeekError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if metadata.permissions().mode() & 0o077 != 0 {
        let mut permissions = metadata.permissions();
        permissions.set_mode(0o600);
        fs::set_permissions(path, permissions).map_err(|source| SeekError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    Ok(())
}

/// Write `bytes` to `path` atomically: temp file, fsync, rename, fsync parent.
///
/// The temporary sibling is `<file_name>.tmp`. The file is 0600 on Unix.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = tmp_sibling(path);
    let mut file = create_private_file(&tmp)?;
    file.write_all(bytes).map_err(|source| SeekError::Io {
        path: tmp.clone(),
        source,
    })?;
    file.sync_all().map_err(|source| SeekError::Io {
        path: tmp.clone(),
        source,
    })?;
    drop(file);
    rename_retry(&tmp, path)?;
    if let Some(parent) = path.parent() {
        let _ = sync_dir(parent);
    }
    Ok(())
}

/// `<dir>/<file>.tmp` sibling used by atomic writes.
pub fn tmp_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| format!("{}.tmp", n.to_string_lossy()))
        .unwrap_or_else(|| "tmp".to_string());
    match path.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    }
}

/// Rename `from` to `to`, retrying briefly on Windows sharing violations.
pub fn rename_retry(from: &Path, to: &Path) -> Result<()> {
    let mut attempts = 0u32;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) if cfg!(windows) && attempts < 20 => {
                let _ = err;
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(source) => {
                return Err(SeekError::Io {
                    path: to.to_path_buf(),
                    source,
                });
            }
        }
    }
}

/// Flush directory metadata (best effort; ignored where unsupported).
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    let file = File::open(dir)?;
    file.sync_all()
}

/// Current Unix time in milliseconds.
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

/// Current Unix time in nanoseconds.
pub fn now_unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

/// Convert a root-relative `/`-separated byte path to a platform `PathBuf`.
pub fn rel_bytes_to_path(rel: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(OsStr::from_bytes(rel))
    }
    #[cfg(not(unix))]
    {
        let text = String::from_utf8_lossy(rel);
        PathBuf::from(text.replace('/', std::path::MAIN_SEPARATOR_STR))
    }
}

/// Convert a root-relative filesystem path into `/`-separated raw bytes.
///
/// Components are joined with `/`; no leading `./` and no trailing slash. On
/// Unix the original bytes are preserved; on Windows the UTF-8 encoding is used.
pub fn path_to_rel_bytes(rel: &Path) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    for component in rel.components() {
        if let std::path::Component::Normal(name) = component {
            if !out.is_empty() {
                out.push(b'/');
            }
            out.extend_from_slice(name.as_encoded_bytes());
        }
    }
    out
}

/// True when `rel` (raw `/`-separated bytes) has no absolute prefix, no `..`
/// and no empty component.
///
/// The parsed path is also checked on every platform: every component must be
/// `Component::Normal`. On non-Unix platforms the stored separators and drive
/// prefixes of the host platform (`\`, `:`) are rejected outright, because
/// [`rel_bytes_to_path`] treats them as path syntax there and `a\..\x` or
/// `C:/x` would otherwise escape the enrolled root. On Unix, `\` and `:` are
/// ordinary filename bytes and remain valid.
pub fn validate_rel_path(rel: &[u8]) -> std::result::Result<(), &'static str> {
    if rel.is_empty() {
        return Err("empty path");
    }
    if rel[0] == b'/' {
        return Err("absolute path");
    }
    for component in rel.split(|&b| b == b'/') {
        if component.is_empty() {
            return Err("empty path component");
        }
        if component == b".." {
            return Err("parent traversal component");
        }
        if component == b"." {
            return Err("dot component");
        }
    }
    #[cfg(not(unix))]
    {
        if rel.contains(&b'\\') {
            return Err("backslash path separator");
        }
        if rel.contains(&b':') {
            return Err("colon is not allowed in a stored path");
        }
    }
    let parsed = rel_bytes_to_path(rel);
    for component in parsed.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err("non-normal path component");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_id_hex_round_trip() {
        let id = RootId([0x3f, 0x9c, 0x2a, 0x1b, 0x7d, 0x4e, 0x5f, 0x60]);
        assert_eq!(id.to_hex(), "3f9c2a1b7d4e5f60");
        assert_eq!(RootId::from_hex("3f9c2a1b7d4e5f60"), Some(id));
        assert_eq!(id.to_string(), "3f9c2a1b7d4e5f60");
    }

    #[test]
    fn root_id_rejects_bad_hex() {
        assert_eq!(RootId::from_hex("3f9c2a1b7d4e5f6"), None);
        assert_eq!(RootId::from_hex("3f9c2a1b7d4e5f60aa"), None);
        assert_eq!(RootId::from_hex("zzzzzzzzzzzzzzzz"), None);
    }

    #[test]
    fn root_id_is_deterministic() {
        let a = RootId::from_path(Path::new("/tmp/example"));
        let b = RootId::from_path(Path::new("/tmp/example"));
        let c = RootId::from_path(Path::new("/tmp/example2"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.to_hex().len(), 16);
    }

    #[test]
    fn rel_path_round_trip_and_validation() {
        let bytes = path_to_rel_bytes(Path::new("src/main.rs"));
        assert_eq!(bytes, b"src/main.rs");
        assert_eq!(rel_bytes_to_path(&bytes), PathBuf::from("src/main.rs"));
        assert!(validate_rel_path(b"src/main.rs").is_ok());
        assert!(validate_rel_path(b"").is_err());
        assert!(validate_rel_path(b"/abs").is_err());
        assert!(validate_rel_path(b"../x").is_err());
        assert!(validate_rel_path(b"a/../b").is_err());
        assert!(validate_rel_path(b"a//b").is_err());
        assert!(validate_rel_path(b"a/./b").is_err());
    }

    #[test]
    fn validate_rel_path_rejects_platform_escapes() {
        // Traversal and absolute forms are rejected on every platform.
        for bad in [
            b"/etc/passwd".as_slice(),
            b"a/../../x".as_slice(),
            b"a/..".as_slice(),
            b"..".as_slice(),
            b".",
            b"a//b",
        ] {
            assert!(
                validate_rel_path(bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
        // On Unix a backslash or colon is a legitimate filename byte, so those
        // byte sequences are valid relative paths there. On non-Unix platforms
        // they are path syntax (`a\..\..\x`, `C:/x`, UNC prefixes) and must be
        // rejected.
        #[cfg(unix)]
        {
            assert!(validate_rel_path(b"a\\b").is_ok());
            assert!(validate_rel_path(b"dir:name/file.txt").is_ok());
            assert!(validate_rel_path(&[b'a', 0, b'b']).is_ok());
        }
        #[cfg(not(unix))]
        {
            for bad in [
                b"C:/x".as_slice(),
                b"C:".as_slice(),
                b"a\\..\\..\\x".as_slice(),
                b"\\\\server\\share".as_slice(),
                b"dir:name/file.txt".as_slice(),
                b"a\\b".as_slice(),
            ] {
                assert!(
                    validate_rel_path(bad).is_err(),
                    "{bad:?} should be rejected on this platform"
                );
            }
        }
    }

    #[test]
    fn tmp_sibling_is_adjacent() {
        assert_eq!(
            tmp_sibling(Path::new("/a/b/roots.json")),
            PathBuf::from("/a/b/roots.json.tmp")
        );
        assert_eq!(
            tmp_sibling(Path::new("current")),
            PathBuf::from("current.tmp")
        );
    }
}
