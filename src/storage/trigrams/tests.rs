use super::*;
use crate::error::SeekError;
use std::path::Path;

fn build(path: &Path, docs: &[&[u32]]) -> TrigramStats {
    let mut builder = TrigramIndexBuilder::new();
    for (i, tris) in docs.iter().enumerate() {
        builder.add_doc(i as u32, tris);
    }
    builder.finish(path).unwrap()
}

#[test]
fn varint_round_trip() {
    for value in [
        0u64,
        1,
        127,
        128,
        255,
        300,
        16_383,
        16_384,
        u32::MAX as u64,
        u64::MAX,
    ] {
        let mut buf = Vec::new();
        encode_uleb128(value, &mut buf);
        let mut pos = 0;
        assert_eq!(decode_uleb128(&buf, &mut pos), Some(value));
        assert_eq!(pos, buf.len());
        if value <= u32::MAX as u64 {
            assert!(buf.len() <= 5, "u32 varint should be ≤ 5 bytes");
        }
    }
    // Truncated / overflowing encodings fail cleanly.
    assert_eq!(decode_uleb128(&[0x80], &mut 0), None);
    let mut pos = 0;
    assert_eq!(decode_uleb128(&[0xFF; 11], &mut pos), None);
    let mut pos = 0;
    assert_eq!(decode_uleb128(&[], &mut pos), None);
}

#[test]
fn empty_index_and_header_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("trigrams.bin");
    let stats = build(&path, &[]);
    assert_eq!(stats.entry_count, 0);
    assert_eq!(stats.posting_count, 0);
    // 64 header + 2056 directory + 0 keys + 8 offsets, aligned to 8 => 2128.
    assert_eq!(stats.bytes, 2128);
    let reader = TrigramIndexReader::open(&path, Some(0)).unwrap();
    assert_eq!(reader.entry_count(), 0);
    assert_eq!(reader.posting_count(), 0);
    assert_eq!(reader.posting_range(0x414243).unwrap(), None);
    assert_eq!(
        reader.candidates(&[0x414243], 100).unwrap(),
        Candidates::Empty
    );
}

#[test]
fn postings_round_trip_and_intersection() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("trigrams.bin");
    let tri_a = 0x010203;
    let tri_b = 0xA0B0C0;
    let tri_c = 0xFFFFFF;
    // Doc 0: a,b ; Doc 1: a ; Doc 2: b,c ; Doc 3: a,b,c ; Doc 5: c
    let docs: Vec<Vec<u32>> = vec![
        vec![tri_a, tri_b],
        vec![tri_a],
        vec![tri_b, tri_c],
        vec![tri_a, tri_b, tri_c],
        vec![],
        vec![tri_c],
    ];
    let refs: Vec<&[u32]> = docs.iter().map(|d| d.as_slice()).collect();
    let stats = build(&path, &refs);
    assert_eq!(stats.entry_count, 3);
    assert_eq!(stats.posting_count, 9);

    let reader = TrigramIndexReader::open(&path, Some(3)).unwrap();
    assert_eq!(reader.posting_count(), 9);
    for (tri, expected) in [
        (tri_a, vec![0u32, 1, 3]),
        (tri_b, vec![0, 2, 3]),
        (tri_c, vec![2, 3, 5]),
    ] {
        let (start, end) = reader.posting_range(tri).unwrap().unwrap();
        assert_eq!(reader.decode_range(start, end).unwrap(), expected);
    }
    assert_eq!(reader.posting_range(0x010204).unwrap(), None);
    assert_eq!(reader.posting_range(0xFFFFFFFF).unwrap(), None);

    assert_eq!(
        reader.candidates(&[tri_a], 100).unwrap(),
        Candidates::Docs(vec![0, 1, 3])
    );
    assert_eq!(
        reader.candidates(&[tri_a, tri_b], 100).unwrap(),
        Candidates::Docs(vec![0, 3])
    );
    assert_eq!(
        reader.candidates(&[tri_a, tri_b, tri_c], 100).unwrap(),
        Candidates::Docs(vec![3])
    );
    assert_eq!(
        reader.candidates(&[tri_b, tri_c], 100).unwrap(),
        Candidates::Docs(vec![2, 3])
    );
    assert_eq!(
        reader.candidates(&[tri_a, tri_c], 100).unwrap(),
        Candidates::Docs(vec![3])
    );
    // No doc contains both 0x010203 and a missing trigram.
    assert_eq!(
        reader.candidates(&[tri_a, 0x010204], 100).unwrap(),
        Candidates::Empty
    );
    // Duplicate query trigrams are deduplicated.
    assert_eq!(
        reader.candidates(&[tri_a, tri_a], 100).unwrap(),
        Candidates::Docs(vec![0, 1, 3])
    );
    // Candidate cap → TooMany with the smallest list's count.
    assert_eq!(
        reader.candidates(&[tri_a, tri_b], 2).unwrap(),
        Candidates::TooMany { smallest: 3 }
    );
    assert_eq!(
        reader.candidates(&[tri_a, tri_b], 3).unwrap(),
        Candidates::Docs(vec![0, 3])
    );
}

#[test]
fn many_docs_across_buckets() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("trigrams.bin");
    let mut builder = TrigramIndexBuilder::new();
    let mut keys = Vec::new();
    for i in 0..500u32 {
        // Spread keys across all 256 buckets by top byte.
        let tri = ((i % 256) << 16) | (i << 4) | (i & 0xF);
        keys.push((tri, i));
    }
    for (doc, (tri, _)) in keys.iter().enumerate() {
        builder.add_doc(doc as u32, &[*tri]);
    }
    builder.finish(&path).unwrap();
    let reader = TrigramIndexReader::open(&path, None).unwrap();
    for (doc, (tri, _)) in keys.iter().enumerate() {
        let range = reader.posting_range(*tri).unwrap().unwrap();
        assert_eq!(
            reader.decode_range(range.0, range.1).unwrap(),
            vec![doc as u32]
        );
    }
    // Key that falls between stored keys in a bucket resolves to None.
    assert_eq!(reader.posting_range(0xFF0000).unwrap(), None);
}

#[test]
fn reader_rejects_corrupt_headers_and_bounds() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("trigrams.bin");
    let docs: [&[u32]; 2] = [&[0x111111, 0x222222], &[0x111111]];
    build(&path, &docs);
    let good = std::fs::read(&path).unwrap();

    assert!(TrigramIndexReader::open(&path, Some(99)).is_err());

    let tmp2 = tempfile::tempdir().unwrap();
    let check = |name: &str, mutate: &dyn Fn(&mut Vec<u8>)| {
        let p = tmp2.path().join(name);
        let mut bytes = good.clone();
        mutate(&mut bytes);
        std::fs::write(&p, &bytes).unwrap();
        assert!(
            TrigramIndexReader::open(&p, None).is_err(),
            "{name} should be rejected"
        );
    };
    check("bad_magic", &|b| b[0] = b'X');
    check("bad_version", &|b| {
        b[8..12].copy_from_slice(&2u32.to_le_bytes())
    });
    check("reserved", &|b| {
        b[12..16].copy_from_slice(&1u32.to_le_bytes())
    });
    check("dir_off", &|b| {
        b[32..40].copy_from_slice(&128u64.to_le_bytes())
    });
    check("keys_off", &|b| {
        b[40..48].copy_from_slice(&64u64.to_le_bytes())
    });
    check("offs_off", &|b| {
        b[48..56].copy_from_slice(&64u64.to_le_bytes())
    });
    check("postings_off", &|b| {
        b[56..64].copy_from_slice(&8u64.to_le_bytes())
    });
    check("truncated", &|b| b.truncate(100));
    check("dir_last", &|b| {
        let at = 64 + 256 * 8;
        b[at..at + 8].copy_from_slice(&99u64.to_le_bytes());
    });
    check("dir_non_monotonic", &|b| {
        let at = 64 + 8;
        b[at..at + 8].copy_from_slice(&99u64.to_le_bytes());
    });

    // A posting offset that points past the file is detected at lookup time.
    let p = tmp2.path().join("bad_offset");
    let mut bytes = good.clone();
    let offs_off = u64::from_le_bytes(bytes[48..56].try_into().unwrap()) as usize;
    bytes[offs_off + 8..offs_off + 16].copy_from_slice(&999_999u64.to_le_bytes());
    std::fs::write(&p, &bytes).unwrap();
    let reader = TrigramIndexReader::open(&p, None).unwrap();
    assert!(reader.posting_range(0x111111).is_err());
}

#[test]
fn decoder_rejects_malformed_postings() {
    // Empty range is malformed for an existing key.
    let mut dec = PostingDecoder::new(&[]);
    assert!(dec.next_doc().is_err());
    // Truncated varint.
    let mut dec = PostingDecoder::new(&[0x80]);
    assert!(dec.next_doc().is_err());
    // Zero delta.
    let mut dec = PostingDecoder::new(&[1, 0]);
    assert!(dec.next_doc().unwrap() == Some(1));
    assert!(dec.next_doc().is_err());
    // Doc id beyond u32::MAX.
    let mut v = Vec::new();
    encode_uleb128(u32::MAX as u64 + 1, &mut v);
    let mut dec = PostingDecoder::new(&v);
    assert!(dec.next_doc().is_err());
}

#[test]
fn builder_rejects_out_of_order_docs() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("t.bin");
    let mut builder = TrigramIndexBuilder::new();
    builder.add_doc(5, &[0x010203]);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        builder.add_doc(3, &[0x010203]);
    }));
    assert!(result.is_err());
    let _ = path;
}

#[test]
fn crafted_headers_are_rejected_without_panic_or_oom() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("trigrams.bin");
    let cases = [
        // Overflowing entry count (formerly panicked at entry_count + 1).
        (u64::MAX, 0, KEYS_OFF, KEYS_OFF, KEYS_OFF),
        (u64::MAX, u64::MAX, KEYS_OFF, u64::MAX, u64::MAX),
        // keys region overflow.
        (1u64 << 62, 0, KEYS_OFF, KEYS_OFF + 4, KEYS_OFF),
        // Offsets not matching the computed layout.
        (1, 0, KEYS_OFF, KEYS_OFF + 4, KEYS_OFF),
        (1, 0, KEYS_OFF, KEYS_OFF, 0),
        // Postings offset past end of the 64-byte file.
        (0, 0, KEYS_OFF, KEYS_OFF, 1 << 32),
    ];
    for (entry_count, posting_count, keys_off, offs_off, postings_off) in cases {
        let mut bytes = vec![0u8; TRIGRAMS_HEADER_LEN];
        bytes[0..8].copy_from_slice(TRIGRAMS_MAGIC);
        bytes[8..12].copy_from_slice(&TRIGRAMS_VERSION.to_le_bytes());
        bytes[16..24].copy_from_slice(&entry_count.to_le_bytes());
        bytes[24..32].copy_from_slice(&posting_count.to_le_bytes());
        bytes[32..40].copy_from_slice(&DIRECTORY_OFF.to_le_bytes());
        bytes[40..48].copy_from_slice(&keys_off.to_le_bytes());
        bytes[48..56].copy_from_slice(&offs_off.to_le_bytes());
        bytes[56..64].copy_from_slice(&postings_off.to_le_bytes());
        std::fs::write(&path, &bytes).unwrap();
        match TrigramIndexReader::open(&path, None) {
            Err(err) => assert!(
                matches!(err, SeekError::IndexCorrupt(_)),
                "expected IndexCorrupt, got {err:?}"
            ),
            Ok(_) => panic!("crafted header must be rejected"),
        }
    }
}
