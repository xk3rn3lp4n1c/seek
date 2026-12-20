//! Global configuration: data directory layout, shared constants and size parsing.

use std::path::{Path, PathBuf};

use crate::error::{Result, SeekError};
use crate::storage::RootId;

/// Maximum byte length of a rendered snippet before windowing (see architecture §2.3).
pub const SNIPPET_MAX_BYTES: usize = 400;
/// Bytes of leading context kept before the first match when windowing long lines.
pub const SNIPPET_PRE_WINDOW: usize = 120;
/// Default `--max-file-size`: 4 MiB.
pub const DEFAULT_MAX_FILE_SIZE: u64 = 4 * 1024 * 1024;
/// Default result limit for fuzzy searches when `--limit` is not given.
pub const FUZZY_DEFAULT_LIMIT: usize = 100;
/// Upper bound used when auto-detecting the worker count.
pub const MAX_AUTO_THREADS: usize = 32;
/// Upper bound for an explicit `--threads N` value. Larger values are clamped
/// so a huge request cannot exhaust thread stacks or abort pool creation.
pub const MAX_THREADS: usize = 256;
/// Environment variable overriding the data directory (tests, power users).
pub const DATA_DIR_ENV: &str = "SEEK_DATA_DIR";
/// Application directory name under the platform data directory.
pub const APP_DIR_NAME: &str = "seek";

/// Resolved on-disk locations used by the storage layer, daemon and CLI.
///
/// Layout (architecture §5.1):
///
/// ```text
/// <data_dir>/
/// ├── roots.json
/// ├── roots/<root_id>/...
/// ├── locks/roots.lock, root-<root_id>.lock
/// └── daemon/daemon.lock, daemon.pid, daemon.log, state.json, seek.sock
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppPaths {
    data_dir: PathBuf,
}

impl AppPaths {
    /// Resolve the data directory from `SEEK_DATA_DIR` or the platform data dir.
    ///
    /// Nothing is created until [`AppPaths::ensure_layout`] is called.
    pub fn resolve() -> Result<Self> {
        match std::env::var_os(DATA_DIR_ENV) {
            Some(value) if !value.is_empty() => {
                let path = PathBuf::from(value);
                if !path.is_absolute() {
                    return Err(SeekError::InvalidArgs(format!(
                        "{DATA_DIR_ENV} must be an absolute path: '{}'",
                        path.display()
                    )));
                }
                Ok(Self::from_data_dir(path))
            }
            _ => {
                let base = dirs::data_dir().ok_or_else(|| {
                    SeekError::Other(format!(
                        "cannot determine the platform data directory; set {DATA_DIR_ENV}"
                    ))
                })?;
                Ok(Self::from_data_dir(base.join(APP_DIR_NAME)))
            }
        }
    }

    pub fn from_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn registry_path(&self) -> PathBuf {
        self.data_dir.join("roots.json")
    }

    pub fn roots_dir(&self) -> PathBuf {
        self.data_dir.join("roots")
    }

    pub fn root_dir(&self, id: &RootId) -> PathBuf {
        self.roots_dir().join(id.to_hex())
    }

    pub fn locks_dir(&self) -> PathBuf {
        self.data_dir.join("locks")
    }

    pub fn registry_lock_path(&self) -> PathBuf {
        self.locks_dir().join("roots.lock")
    }

    pub fn root_lock_path(&self, id: &RootId) -> PathBuf {
        self.locks_dir().join(format!("root-{}.lock", id.to_hex()))
    }

    pub fn daemon_dir(&self) -> PathBuf {
        self.data_dir.join("daemon")
    }

    pub fn daemon_lock_path(&self) -> PathBuf {
        self.daemon_dir().join("daemon.lock")
    }

    pub fn daemon_pid_path(&self) -> PathBuf {
        self.daemon_dir().join("daemon.pid")
    }

    pub fn daemon_log_path(&self) -> PathBuf {
        self.daemon_dir().join("daemon.log")
    }

    pub fn daemon_state_path(&self) -> PathBuf {
        self.daemon_dir().join("state.json")
    }

    pub fn daemon_socket_path(&self) -> PathBuf {
        self.daemon_dir().join("seek.sock")
    }

    /// Create the private data directory tree (0700 on Unix).
    pub fn ensure_layout(&self) -> Result<()> {
        create_private_dir_all(&self.data_dir)?;
        create_private_dir_all(&self.roots_dir())?;
        create_private_dir_all(&self.locks_dir())?;
        create_private_dir_all(&self.daemon_dir())?;
        Ok(())
    }
}

/// Create a directory tree readable only by the current user (0700 on Unix).
///
/// An existing directory with looser permissions is tightened to 0700.
pub fn create_private_dir_all(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        match builder.create(path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(SeekError::Io {
                    path: path.to_path_buf(),
                    source: err,
                });
            }
        }
        let metadata = std::fs::symlink_metadata(path).map_err(|err| SeekError::Io {
            path: path.to_path_buf(),
            source: err,
        })?;
        if metadata.is_dir() && metadata.permissions().mode() & 0o077 != 0 {
            let mut permissions = metadata.permissions();
            permissions.set_mode(0o700);
            std::fs::set_permissions(path, permissions).map_err(|err| SeekError::Io {
                path: path.to_path_buf(),
                source: err,
            })?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path).map_err(|err| SeekError::Io {
            path: path.to_path_buf(),
            source: err,
        })
    }
}

/// Parse a human-friendly binary size: `1024`, `4K`, `4M`, `1G` (case-insensitive suffix).
///
/// Multipliers are binary (1K = 1024). `0` means unlimited where accepted.
pub fn parse_size(input: &str) -> std::result::Result<u64, String> {
    let text = input.trim();
    if text.is_empty() {
        return Err(format!(
            "invalid size '{input}': expected an integer with an optional K, M, or G suffix (e.g. 1024, 4K, 4M, 1G)"
        ));
    }
    let bytes = text.as_bytes();
    let (digits, multiplier) = match bytes[bytes.len() - 1] {
        b'k' | b'K' => (&text[..text.len() - 1], 1024u64),
        b'm' | b'M' => (&text[..text.len() - 1], 1024u64 * 1024),
        b'g' | b'G' => (&text[..text.len() - 1], 1024u64 * 1024 * 1024),
        _ => (text, 1u64),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "invalid size '{input}': expected an integer with an optional K, M, or G suffix (e.g. 1024, 4K, 4M, 1G)"
        ));
    }
    let value: u64 = digits
        .parse()
        .map_err(|_| format!("invalid size '{input}': number is too large"))?;
    value
        .checked_mul(multiplier)
        .ok_or_else(|| format!("invalid size '{input}': number is too large"))
}

/// Format a Unix millisecond timestamp as `YYYY-MM-DD HH:MM:SS` in UTC.
///
/// Uses the civil-from-days algorithm (no external date dependency); status
/// output is deterministic across time zones.
pub fn format_unix_ms(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 → (year, month, day).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// Render a byte count for the stats block (`24 B`, `18.4 KiB`, `1.2 MiB`).
pub fn human_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else if bytes < GIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_size_units() {
        assert_eq!(parse_size("0"), Ok(0));
        assert_eq!(parse_size("1024"), Ok(1024));
        assert_eq!(parse_size("4K"), Ok(4 * 1024));
        assert_eq!(parse_size("4k"), Ok(4 * 1024));
        assert_eq!(parse_size("4M"), Ok(4 * 1024 * 1024));
        assert_eq!(parse_size("1g"), Ok(1024 * 1024 * 1024));
        assert_eq!(parse_size(" 2M "), Ok(2 * 1024 * 1024));
    }

    #[test]
    fn parse_size_rejects_garbage() {
        for bad in ["", "M", "4X", "-1", "4MB", "1.5M", "4 M"] {
            assert!(parse_size(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn parse_size_rejects_overflow() {
        assert!(parse_size("99999999999999999999999").is_err());
        assert!(parse_size("18446744073709551615G").is_err());
    }

    #[test]
    fn human_bytes_units() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(24), "24 B");
        assert_eq!(human_bytes(1024), "1.0 KiB");
        assert_eq!(human_bytes(18 * 1024 * 1024), "18.0 MiB");
    }

    #[test]
    fn unix_ms_datetime_formatting() {
        assert_eq!(format_unix_ms(0), "1970-01-01 00:00:00");
        assert_eq!(format_unix_ms(1_700_000_000_000), "2023-11-14 22:13:20");
        assert_eq!(format_unix_ms(1_000), "1970-01-01 00:00:01");
        assert_eq!(format_unix_ms(86_400_000), "1970-01-02 00:00:00");
        // 2024 is a leap year: 2024-02-29.
        assert_eq!(format_unix_ms(1_709_164_800_000), "2024-02-29 00:00:00");
    }
}
