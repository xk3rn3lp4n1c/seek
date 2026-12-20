use super::*;
use crate::error::SeekError;
use std::fs;

fn doc(path: &str, size: u64, mtime_ns: i64, has_trigrams: bool) -> DocRecord {
    DocRecord {
        rel_path: path.as_bytes().to_vec(),
        size,
        mtime_ns,
        has_trigrams,
    }
}

fn dir(path: &str) -> DirRecord {
    DirRecord {
        rel_path: path.as_bytes().to_vec(),
    }
}

fn sample() -> (Vec<DocRecord>, Vec<DirRecord>) {
    let docs = vec![
        doc("a.txt", 10, 100, true),
        doc("src-old/x.rs", 30, 300, false),
        doc("src/main.rs", 20, 200, true),
        doc("src/sub/lib.rs", 40, 400, true),
        doc("z.txt", 50, 500, true),
    ];
    let dirs = vec![dir("docs"), dir("src"), dir("src-old"), dir("src/sub")];
    (docs, dirs)
}

#[test]
fn write_load_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("files.bin");
    let (docs, dirs) = sample();
    FilesTable::write(&path, &docs, &dirs).unwrap();
    let table = FilesTable::load(&path).unwrap();
    assert_eq!(table.doc_count(), 5);
    assert_eq!(table.dir_count(), 4);
    for (i, d) in docs.iter().enumerate() {
        let id = i as u32;
        assert_eq!(table.doc_path(id), d.rel_path.as_slice());
        let got = table.doc(id);
        assert_eq!(got.size, d.size);
        assert_eq!(got.mtime_ns, d.mtime_ns);
        assert_eq!(got.has_trigrams(), d.has_trigrams);
    }
    for (i, d) in dirs.iter().enumerate() {
        assert_eq!(table.dir_path(i as u32), d.rel_path.as_slice());
    }
    assert_eq!(table.lookup_doc(b"src/main.rs"), Some(2));
    assert_eq!(table.lookup_doc(b"missing"), None);
    assert_eq!(table.lookup_dir(b"src/sub"), Some(3));
    assert_eq!(table.lookup_dir(b"nope"), None);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn empty_table_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("files.bin");
    FilesTable::write(&path, &[], &[]).unwrap();
    let table = FilesTable::load(&path).unwrap();
    assert_eq!(table.doc_count(), 0);
    assert_eq!(table.dir_count(), 0);
    assert_eq!(table.doc_range_for_scope(""), 0..0);
    assert_eq!(table.dir_range_for_scope(""), 0..0);
    assert_eq!(table.lookup_doc(b"x"), None);
}

#[test]
fn scope_ranges_and_guards() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("files.bin");
    let (docs, dirs) = sample();
    FilesTable::write(&path, &docs, &dirs).unwrap();
    let table = FilesTable::load(&path).unwrap();

    // "src" range includes the sibling "src-old/x.rs" (guard rejects it).
    let range = table.doc_range_for_scope("src");
    let docs_in: Vec<u32> = range
        .clone()
        .filter(|&id| scope_contains("src", table.doc_path(id)))
        .collect();
    assert_eq!(docs_in, vec![2, 3]);
    assert!(range.contains(&1));
    assert!(!scope_contains("src", b"src-old/x.rs"));

    // Exact file scope.
    let file_range = table.doc_range_for_scope("src/main.rs");
    let found: Vec<u32> = file_range
        .filter(|&id| scope_contains("src/main.rs", table.doc_path(id)))
        .collect();
    // "src/main.rs" exact plus nothing else (src/main.rs0 upper bound
    // excludes src/sub/...).
    assert_eq!(found, vec![2]);

    // Directory ranges exclude the scope dir itself and any sibling.
    let dir_range = table.dir_range_for_scope("src");
    let dirs_in: Vec<u32> = dir_range.collect();
    assert_eq!(dirs_in, vec![3]);
    assert!(scope_contains_dir("src", b"src/sub"));
    assert!(!scope_contains_dir("src", b"src"));
    assert!(!scope_contains_dir("src", b"src-old"));
    assert_eq!(table.dir_range_for_scope("").count(), 4);
    assert_eq!(table.dir_range_for_scope("src/sub").count(), 0);
    assert_eq!(table.doc_range_for_scope("").count(), 5);
}

#[test]
fn rejects_corrupt_images() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("files.bin");
    let (docs, dirs) = sample();
    FilesTable::write(&path, &docs, &dirs).unwrap();
    let good = fs::read(&path).unwrap();

    // Truncated.
    assert!(FilesTable::from_bytes(&good[..10]).is_err());
    assert!(FilesTable::from_bytes(&good[..good.len() - 1]).is_err());
    // Bad magic.
    let mut bad = good.clone();
    bad[0] = b'X';
    assert!(FilesTable::from_bytes(&bad).is_err());
    // Bad version.
    let mut bad = good.clone();
    bad[8..12].copy_from_slice(&2u32.to_le_bytes());
    assert!(FilesTable::from_bytes(&bad).is_err());
    // Nonzero header flags.
    let mut bad = good.clone();
    bad[20..24].copy_from_slice(&1u32.to_le_bytes());
    assert!(FilesTable::from_bytes(&bad).is_err());
    // Flipped total length.
    let mut bad = good.clone();
    bad[48..56].copy_from_slice(&(good.len() as u64 + 1).to_le_bytes());
    assert!(FilesTable::from_bytes(&bad).is_err());
    // Non-monotonic path offset.
    let mut bad = good.clone();
    let path_index_off = u64::from_le_bytes(good[32..40].try_into().unwrap()) as usize;
    bad[path_index_off + 4..path_index_off + 8].copy_from_slice(&0u32.to_le_bytes());
    assert!(FilesTable::from_bytes(&bad).is_err());
    // Nonzero reserved doc meta field.
    let mut bad = good.clone();
    let meta_off = u64::from_le_bytes(good[40..48].try_into().unwrap()) as usize;
    bad[meta_off + 20..meta_off + 24].copy_from_slice(&7u32.to_le_bytes());
    assert!(FilesTable::from_bytes(&bad).is_err());
    // Unknown doc flags.
    let mut bad = good.clone();
    bad[meta_off + 16..meta_off + 20].copy_from_slice(&2u32.to_le_bytes());
    assert!(FilesTable::from_bytes(&bad).is_err());
}

#[test]
fn rejects_traversal_paths_written_in_blob() {
    // Build a valid image, then patch a path to "../evil" of the same length.
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("files.bin");
    let docs = vec![doc("ab/cd", 1, 1, false)];
    FilesTable::write(&path, &docs, &[]).unwrap();
    let mut bytes = fs::read(&path).unwrap();
    let blob_off = FILES_HEADER_LEN;
    bytes[blob_off..blob_off + 5].copy_from_slice(b"../cd");
    let err = FilesTable::from_bytes(&bytes).unwrap_err();
    assert!(err.to_string().contains("corrupt"), "{err}");

    // Same for an absolute path.
    let mut bytes = fs::read(&path).unwrap();
    bytes[blob_off..blob_off + 5].copy_from_slice(b"/ab/c");
    assert!(FilesTable::from_bytes(&bytes).is_err());

    // Empty path via patched offsets is rejected too.
    let mut bytes = fs::read(&path).unwrap();
    let path_index_off = u64::from_le_bytes(bytes[32..40].try_into().unwrap()) as usize;
    bytes[path_index_off + 4..path_index_off + 8].copy_from_slice(&0u32.to_le_bytes());
    assert!(FilesTable::from_bytes(&bytes).is_err());
}

#[test]
fn write_rejects_unsorted_or_invalid_records() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("files.bin");
    let unsorted = vec![doc("b", 1, 1, false), doc("a", 1, 1, false)];
    assert!(FilesTable::write(&path, &unsorted, &[]).is_err());
    let traversal = vec![doc("../x", 1, 1, false)];
    assert!(FilesTable::write(&path, &traversal, &[]).is_err());
    let absolute = vec![doc("/x", 1, 1, false)];
    assert!(FilesTable::write(&path, &absolute, &[]).is_err());
    let dup = vec![doc("a", 1, 1, false), doc("a", 1, 1, false)];
    assert!(FilesTable::write(&path, &dup, &[]).is_err());
}

#[test]
fn crafted_headers_are_rejected_without_panic_or_oom() {
    fn header(
        doc_count: u32,
        dir_count: u32,
        path_blob_off: u64,
        path_index_off: u64,
        meta_off: u64,
        total_len: u64,
    ) -> Vec<u8> {
        let mut bytes = vec![0u8; FILES_HEADER_LEN];
        bytes[0..8].copy_from_slice(FILES_MAGIC);
        bytes[8..12].copy_from_slice(&FILES_VERSION.to_le_bytes());
        bytes[12..16].copy_from_slice(&doc_count.to_le_bytes());
        bytes[16..20].copy_from_slice(&dir_count.to_le_bytes());
        bytes[24..32].copy_from_slice(&path_blob_off.to_le_bytes());
        bytes[32..40].copy_from_slice(&path_index_off.to_le_bytes());
        bytes[40..48].copy_from_slice(&meta_off.to_le_bytes());
        bytes[48..56].copy_from_slice(&total_len.to_le_bytes());
        bytes
    }
    let cases = [
        // Original repro: path_index_off = 2^64 - 4, meta_off = 64.
        header(0, 16, 64, u64::MAX - 4, 64, 64),
        // Saturating offsets.
        header(0, 16, 64, u64::MAX, u64::MAX, 64),
        header(0, 16, 64, u64::MAX - 3, 64, 64),
        header(0, 16, 64, 64, u64::MAX, 64),
        // Huge doc/dir counts with a tiny file.
        header(u32::MAX, u32::MAX, 64, 64, 64, 64),
        header(64, 64, 64, 64, 64, 64),
        header(1000, 0, 64, 64, 64, 64),
        // Offsets out of order.
        header(0, 0, 64, 0, 0, 64),
        header(1, 0, 64, 76, 68, 92),
        header(1, 0, 32, 64, 68, 92),
        // Length mismatches.
        header(0, 0, 64, 68, 68, u64::MAX),
        header(0, 0, 64, 68, 68, 67),
    ];
    for bytes in cases {
        let err = FilesTable::from_bytes(&bytes).unwrap_err();
        assert!(
            matches!(err, SeekError::IndexCorrupt(_)),
            "expected IndexCorrupt, got {err:?}"
        );
    }
    assert!(matches!(
        FilesTable::from_bytes(&[0u8; 8]).unwrap_err(),
        SeekError::IndexCorrupt(_)
    ));
    // A valid empty table still loads.
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("files.bin");
    FilesTable::write(&path, &[], &[]).unwrap();
    let table = FilesTable::load(&path).unwrap();
    assert_eq!(table.doc_count(), 0);
}
