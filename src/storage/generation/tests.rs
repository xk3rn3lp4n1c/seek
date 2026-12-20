use super::meta::parse_gen_dir_name;
use super::*;
use crate::policy::IndexPolicy;
use crate::storage::files::{DirRecord, DocRecord, FilesTable};
use crate::storage::trigrams::TrigramIndexBuilder;
use crate::storage::{RootId, SCHEMA_VERSION};
use std::fs;
use std::path::Path;

fn sample_meta(root_id: RootId, generation: u64, built_at_ns: u64) -> GenerationMeta {
    GenerationMeta {
        schema_version: SCHEMA_VERSION,
        root_id: root_id.to_hex(),
        root_path: "/tmp/root".to_string(),
        generation,
        built_at_unix_ms: built_at_ns / 1_000_000,
        built_at_unix_ns: built_at_ns,
        build_duration_ms: 3,
        built_by: "test".to_string(),
        doc_count: 1,
        dir_count: 1,
        total_bytes: 5,
        trigram_count: 2,
        posting_count: 3,
        files_bytes: 0,
        trigrams_bytes: 0,
        policy: IndexPolicy::default(),
    }
}

fn write_generation(root_dir: &Path, root_id: RootId, generation: u64, built_at_ns: u64) {
    let tmp = begin_tmp(root_dir, generation).unwrap();
    let docs = vec![DocRecord {
        rel_path: b"a.txt".to_vec(),
        size: 5,
        mtime_ns: 1,
        has_trigrams: true,
    }];
    let dirs = vec![DirRecord {
        rel_path: b"sub".to_vec(),
    }];
    let files_path = tmp.join(FILES_FILE);
    FilesTable::write(&files_path, &docs, &dirs).unwrap();
    let mut builder = TrigramIndexBuilder::new();
    builder.add_doc(0, &[0x414243, 0x424344]);
    let tri_path = tmp.join(TRIGRAMS_FILE);
    let stats = builder.finish(&tri_path).unwrap();
    let mut meta = sample_meta(root_id, generation, built_at_ns);
    meta.files_bytes = fs::metadata(&files_path).unwrap().len();
    meta.trigrams_bytes = stats.bytes;
    meta.trigram_count = stats.entry_count;
    meta.posting_count = stats.posting_count;
    write_meta(&tmp, &meta).unwrap();
    publish(root_dir, generation, &tmp).unwrap();
}

#[test]
fn publish_open_and_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let root_dir = tmp.path().join("root");
    let root_id = RootId([7u8; 8]);
    // No generation yet.
    assert!(matches!(
        Generation::open_current(&root_dir, root_id).unwrap(),
        OpenOutcome::Missing
    ));
    assert_eq!(next_generation(&root_dir).unwrap(), 1);

    write_generation(&root_dir, root_id, 1, 1_000_000_000);
    assert_eq!(read_current(&root_dir), Some(1));
    let generation = match Generation::open_current(&root_dir, root_id).unwrap() {
        OpenOutcome::Valid(generation) => generation,
        other => panic!("expected valid, got {other:?}"),
    };
    assert_eq!(generation.generation, 1);
    assert_eq!(generation.files.doc_count(), 1);
    assert_eq!(generation.trigrams.entry_count(), 2);
    drop(generation);

    // Second and third generations: GC keeps current + previous.
    write_generation(&root_dir, root_id, 2, 2_000_000_000);
    write_generation(&root_dir, root_id, 3, 3_000_000_000);
    assert_eq!(next_generation(&root_dir).unwrap(), 4);
    assert!(root_dir.join(gen_dir_name(3)).is_dir());
    assert!(root_dir.join(gen_dir_name(2)).is_dir());
    assert!(!root_dir.join(gen_dir_name(1)).exists());
    assert_eq!(read_current(&root_dir), Some(3));

    // Stale tmp dirs are removed by the next build.
    let stale = root_dir.join("gen-0000000099.tmp");
    fs::create_dir_all(stale.join("nested")).unwrap();
    assert_eq!(cleanup_tmp(&root_dir), 1);
    assert!(!stale.exists());
}

#[test]
fn open_reports_incompatible_and_corrupt() {
    let tmp = tempfile::tempdir().unwrap();
    let root_dir = tmp.path().join("root");
    let root_id = RootId([9u8; 8]);
    write_generation(&root_dir, root_id, 1, 1_000_000_000);

    // Incompatible schema version in meta.json.
    let meta_path = root_dir.join(gen_dir_name(1)).join(META_FILE);
    let mut meta: serde_json::Value =
        serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
    meta["schema_version"] = serde_json::json!(2);
    fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
    match Generation::open_current(&root_dir, root_id).unwrap() {
        OpenOutcome::Incompatible { found, expected } => {
            assert_eq!(found, 2);
            assert_eq!(expected, 1);
        }
        other => panic!("expected incompatible, got {other:?}"),
    }
}

#[test]
fn open_reports_corrupt_current_and_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root_dir = tmp.path().join("root");
    let root_id = RootId([1u8; 8]);
    write_generation(&root_dir, root_id, 1, 1_000_000_000);

    // Invalid current pointer.
    fs::write(root_dir.join(CURRENT_FILE), b"not-a-number\n").unwrap();
    assert!(matches!(
        Generation::open_current(&root_dir, root_id).unwrap(),
        OpenOutcome::Corrupt(_)
    ));

    // Pointing at a missing generation directory.
    fs::write(root_dir.join(CURRENT_FILE), b"42\n").unwrap();
    assert!(matches!(
        Generation::open_current(&root_dir, root_id).unwrap(),
        OpenOutcome::Corrupt(_)
    ));

    // Restore pointer and corrupt files.bin magic.
    fs::write(root_dir.join(CURRENT_FILE), b"1\n").unwrap();
    let files_path = root_dir.join(gen_dir_name(1)).join(FILES_FILE);
    let mut bytes = fs::read(&files_path).unwrap();
    bytes[0] = b'Z';
    fs::write(&files_path, bytes).unwrap();
    assert!(matches!(
        Generation::open_current(&root_dir, root_id).unwrap(),
        OpenOutcome::Corrupt(_)
    ));

    // Missing current file → Missing.
    fs::remove_file(root_dir.join(CURRENT_FILE)).unwrap();
    assert!(matches!(
        Generation::open_current(&root_dir, root_id).unwrap(),
        OpenOutcome::Missing
    ));
}

#[test]
fn next_generation_treats_corrupt_or_missing_current_as_zero() {
    let tmp = tempfile::tempdir().unwrap();
    let root_dir = tmp.path().join("root");
    let root_id = RootId([3u8; 8]);
    fs::create_dir_all(&root_dir).unwrap();
    // No current and no gen dirs.
    assert_eq!(next_generation(&root_dir).unwrap(), 1);
    write_generation(&root_dir, root_id, 1, 1_000_000_000);
    write_generation(&root_dir, root_id, 2, 2_000_000_000);
    // Corrupt pointer: readers still report corruption, writers take the
    // max existing generation + 1.
    fs::write(root_dir.join(CURRENT_FILE), b"not-a-generation\n").unwrap();
    assert!(matches!(
        Generation::open_current(&root_dir, root_id).unwrap(),
        OpenOutcome::Corrupt(_)
    ));
    assert_eq!(next_generation(&root_dir).unwrap(), 3);
    // Empty pointer file behaves the same.
    fs::write(root_dir.join(CURRENT_FILE), b"").unwrap();
    assert_eq!(next_generation(&root_dir).unwrap(), 3);
    // Missing pointer behaves the same.
    fs::remove_file(root_dir.join(CURRENT_FILE)).unwrap();
    assert_eq!(next_generation(&root_dir).unwrap(), 3);
}

#[test]
fn gen_dir_names_are_ten_digits() {
    assert_eq!(gen_dir_name(7), "gen-0000000007");
    assert_eq!(gen_tmp_dir_name(7), "gen-0000000007.tmp");
    assert_eq!(parse_gen_dir_name("gen-0000000007"), Some(7));
    assert_eq!(parse_gen_dir_name("gen-0000000007.tmp"), None);
    assert_eq!(parse_gen_dir_name("gen-7"), None);
}
