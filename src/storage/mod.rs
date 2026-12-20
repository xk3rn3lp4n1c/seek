//! Persistent index storage (owned by WP2).
//!
//! WP1 defines only [`RootId`], its hex encoding, and the on-disk schema
//! constants that are shared with the rest of the crate. The binary formats,
//! registry, generation lifecycle, locking and readers live in the storage
//! submodules added by WP2.

use std::fmt;
use std::path::Path;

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
}
