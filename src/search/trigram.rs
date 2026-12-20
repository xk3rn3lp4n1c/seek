//! Trigram extraction and posting-list helpers (architecture §6.2).
//!
//! Trigrams are over raw content bytes: every 3-byte window `i..i+3` encodes
//! `t = (b[i] << 16) | (b[i+1] << 8) | b[i+2]`. Windows containing `0x0A` are
//! never indexed (queries cannot contain a newline, so nothing is lost).
//! Per document the trigrams are deduplicated and sorted so posting lists are
//! strictly increasing doc-id sets.

/// Maximum number of candidate documents accepted from the trigram index.
/// Larger candidate sets fall back to a direct scan (architecture §6.2).
pub const MAX_CANDIDATES: usize = 4_000_000;

/// Sorted unique trigrams of `bytes`, skipping any window containing `\n`.
pub fn extract_trigrams(bytes: &[u8]) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    if bytes.len() < 3 {
        return out;
    }
    out.reserve((bytes.len() - 2).min(1 << 20));
    for window in bytes.windows(3) {
        if window[0] == b'\n' || window[1] == b'\n' || window[2] == b'\n' {
            continue;
        }
        out.push(((window[0] as u32) << 16) | ((window[1] as u32) << 8) | window[2] as u32);
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Sorted distinct trigrams of a query needle.
///
/// Queries validated by the CLI contain no `\n`, so every window is indexed
/// whenever the needle occurs (the newline skip in [`extract_trigrams`] still
/// applies defensively).
pub fn query_trigrams(needle: &[u8]) -> Vec<u32> {
    extract_trigrams(needle)
}

/// Intersection of two ascending unique doc-id slices.
pub fn intersect_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut j = 0usize;
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_sorts_dedups_and_skips_short_or_newline_windows() {
        assert!(extract_trigrams(b"").is_empty());
        assert!(extract_trigrams(b"ab").is_empty());
        assert_eq!(extract_trigrams(b"abc"), vec![0x616263]);
        assert_eq!(
            extract_trigrams(b"abcabc"),
            vec![0x616263, 0x626361, 0x636162]
        );
        assert_eq!(extract_trigrams(b"abcd"), vec![0x616263, 0x626364]);
        // Windows touching a newline are not indexed.
        assert_eq!(extract_trigrams(b"abc\ndef"), vec![0x616263, 0x646566]);
        assert!(extract_trigrams(b"ab\ncd").is_empty());
        assert!(extract_trigrams(b"a\nbcd").iter().all(|&t| {
            let b = [(t >> 16) as u8, (t >> 8) as u8, t as u8];
            !b.contains(&b'\n')
        }));
        // High bytes are preserved raw.
        let tris = extract_trigrams(&[0xFF, 0x00, 0x80, 0xFF]);
        assert_eq!(tris, vec![0x0080FF, 0xFF0080]);
    }

    #[test]
    fn query_trigrams_are_distinct_sorted() {
        assert!(query_trigrams(b"ab").is_empty());
        assert_eq!(query_trigrams(b"banana"), {
            let mut v = extract_trigrams(b"banana");
            v.sort_unstable();
            v.dedup();
            v
        });
        assert_eq!(query_trigrams(b"abcbc"), vec![0x616263, 0x626362, 0x636263]);
    }

    #[test]
    fn intersects_sorted_lists() {
        assert_eq!(intersect_sorted(&[], &[1, 2]), Vec::<u32>::new());
        assert_eq!(intersect_sorted(&[1, 2, 3], &[2, 3, 4]), vec![2, 3]);
        assert_eq!(intersect_sorted(&[1, 5, 9], &[5]), vec![5]);
        assert_eq!(intersect_sorted(&[1, 2], &[3, 4]), Vec::<u32>::new());
    }
}
