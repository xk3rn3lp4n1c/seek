//! Randomized trigram-index properties (architecture §6.2, §13):
//! candidate supersets, indexed verification == direct scan, no-match needles,
//! and newline queries never reaching the index.

use std::fs;
use std::path::Path;

use seek::config::AppPaths;
use seek::indexer::{IndexBuildOptions, build_index};
use seek::policy::IndexPolicy;
use seek::search::literal::LiteralMatcher;
use seek::search::trigram::{MAX_CANDIDATES, extract_trigrams, query_trigrams};
use seek::search::{
    ColorMode, ContentMatcher, Engine, EventSource, ExecMode, Freshness, Query, SearchEvent,
    SearchMode, SearchOptions, Target,
};
use seek::storage::RootId;
use seek::storage::generation::{Generation, OpenOutcome, next_generation};
use seek::storage::registry::{EnrolledRoot, Registry};
use seek::storage::trigrams::{Candidates, TrigramIndexBuilder, TrigramIndexReader};

/// Small deterministic xorshift64* RNG (no external rand dependency).
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below(hi - lo + 1)
    }

    fn bytes(&mut self, alphabet: &[u8], len: usize) -> Vec<u8> {
        (0..len)
            .map(|_| alphabet[self.below(alphabet.len())])
            .collect()
    }
}

fn random_content(rng: &mut Rng, alphabet: &[u8], len: usize) -> Vec<u8> {
    let mut content = rng.bytes(alphabet, len);
    // Sprinkle newlines so the "windows containing 0x0A are skipped" path is
    // exercised heavily; queries never contain '\n'.
    for byte in &mut content {
        if rng.below(12) == 0 {
            *byte = b'\n';
        }
    }
    content
}

#[test]
fn trigram_candidates_are_a_superset_of_brute_force() {
    let tmp = tempfile::tempdir().unwrap();
    let index_path = tmp.path().join("trigrams.bin");
    let mut rng = Rng::new(0x9E37_79B9_7F4A_7C15);
    let alphabet = b"abcde\n";
    let query_alphabet = b"abcde";

    let doc_count = rng.range(50, 120);
    let mut docs: Vec<Vec<u8>> = Vec::with_capacity(doc_count);
    for _ in 0..doc_count {
        let len = rng.range(0, 180);
        docs.push(random_content(&mut rng, alphabet, len));
    }

    let mut builder = TrigramIndexBuilder::new();
    for (doc_id, content) in docs.iter().enumerate() {
        builder.add_doc(doc_id as u32, &extract_trigrams(content));
    }
    let stats = builder.finish(&index_path).unwrap();
    let reader = TrigramIndexReader::open(&index_path, Some(stats.entry_count)).unwrap();

    // Every indexed trigram appears in its document's content (property check).
    for (doc_id, content) in docs.iter().enumerate() {
        let tris = extract_trigrams(content);
        for &tri in &tris {
            let bytes = [
                ((tri >> 16) & 0xFF) as u8,
                ((tri >> 8) & 0xFF) as u8,
                (tri & 0xFF) as u8,
            ];
            assert!(!bytes.contains(&b'\n'));
            assert!(
                content.windows(3).any(|window| window == bytes),
                "doc {doc_id} claims trigram {tri:#x} that is not in its bytes"
            );
        }
    }

    let mut hit_needles = 0usize;
    for _ in 0..300 {
        let needle_len = rng.range(3, 8);
        let needle = rng.bytes(query_alphabet, needle_len);
        let tris = query_trigrams(&needle);
        assert!(!tris.is_empty());
        let found = reader.candidates(&tris, MAX_CANDIDATES).unwrap();

        // Brute-force: docs whose raw content contains the needle.
        let brute: Vec<u32> = docs
            .iter()
            .enumerate()
            .filter(|(_, content)| {
                content
                    .windows(needle.len())
                    .any(|window| window == needle.as_slice())
            })
            .map(|(i, _)| i as u32)
            .collect();
        if !brute.is_empty() {
            hit_needles += 1;
        }
        match &found {
            Candidates::Docs(ids) => {
                assert!(
                    ids.windows(2).all(|pair| pair[0] < pair[1]),
                    "candidates must be strictly ascending"
                );
                for &doc in &brute {
                    assert!(
                        ids.binary_search(&doc).is_ok(),
                        "candidate set {ids:?} missing brute-force doc {doc} for needle {:?}",
                        String::from_utf8_lossy(&needle)
                    );
                }
            }
            Candidates::Empty => {
                assert!(
                    brute.is_empty(),
                    "Empty candidate set but brute force found {brute:?} for {:?}",
                    String::from_utf8_lossy(&needle)
                );
            }
            Candidates::TooMany { .. } => panic!("candidate cap exceeded for a small corpus"),
        }

        // Line-oriented matcher on candidate docs gives exactly brute force.
        let matcher = ContentMatcher::Literal(
            LiteralMatcher::new(std::str::from_utf8(&needle).unwrap(), false).unwrap(),
        );
        let matched_docs: Vec<u32> = docs
            .iter()
            .enumerate()
            .filter(|(_, content)| !matcher.find_line_matches(content).is_empty())
            .map(|(i, _)| i as u32)
            .collect();
        assert_eq!(matched_docs, brute);
    }
    assert!(hit_needles > 10, "seeded corpus should produce hits");

    // A needle that cannot occur → Empty or zero verified.
    let absent = b"zzzzzz";
    let found = reader
        .candidates(&query_trigrams(absent), MAX_CANDIDATES)
        .unwrap();
    match found {
        Candidates::Empty => {}
        Candidates::Docs(ids) => assert!(ids.is_empty()),
        Candidates::TooMany { .. } => panic!("absent needle should not exceed the candidate cap"),
    }

    // A needle containing a newline can never be sent to the index: the query
    // compiler rejects it before planning.
    assert!(Query::literal("a\nb", false).is_err());
}

fn corpus_opts(mode: SearchMode, root: &Path, query: &str) -> SearchOptions {
    SearchOptions {
        query: query.to_string(),
        target: Target::Content,
        regex: false,
        ignore_case: false,
        paths: vec![root.to_path_buf()],
        global: false,
        ext: Vec::new(),
        hidden: false,
        no_ignore: false,
        include_sensitive: false,
        follow_links: false,
        max_file_size: 4 * 1024 * 1024,
        threads: 1,
        limit: 0,
        context: 0,
        mode,
        json: true,
        color: ColorMode::Never,
        stats: false,
    }
}

#[allow(clippy::type_complexity)]
fn match_tuples(events: &[SearchEvent]) -> Vec<(String, u64, u64, String, Vec<(u32, u32)>)> {
    let mut out: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            SearchEvent::Match(hit) => Some((
                hit.path.display.clone(),
                hit.line,
                hit.col,
                String::from_utf8_lossy(&hit.line_bytes).into_owned(),
                hit.ranges.clone(),
            )),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

#[test]
fn indexed_and_auto_result_sets_equal_direct_scan() {
    let data_dir = tempfile::tempdir().unwrap();
    let root_tmp = tempfile::tempdir().unwrap();
    let root = root_tmp.path().canonicalize().unwrap();
    let mut rng = Rng::new(0xD1CE_5EED_1234_5678);
    let alphabet = b"abcdeXYZ \n";

    let dirs = ["", "src", "src/nested", "docs"];
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for i in 0..36 {
        let dir = dirs[rng.below(dirs.len())];
        let name = if dir.is_empty() {
            format!("file_{i:02}.txt")
        } else {
            format!("{dir}/file_{i:02}.txt")
        };
        let content_len = rng.range(0, 220);
        let mut content = random_content(&mut rng, alphabet, content_len);
        // Insert recognizable tokens so queries hit meaningfully.
        if i % 2 == 0 {
            content.extend_from_slice(b"\nalpha token\n");
        }
        if i % 3 == 0 {
            content.extend_from_slice(b"beta gamma\n");
        }
        if i == 3 {
            content.extend_from_slice(b"\nneedlephrase\n");
        }
        files.push((name, content));
    }
    for (rel, content) in &files {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
    }

    let paths = AppPaths::from_data_dir(data_dir.path());
    paths.ensure_layout().unwrap();
    let id = RootId::from_path(&root);
    let mut registry = Registry::new();
    registry.roots.push(EnrolledRoot {
        id: id.to_hex(),
        path: root.to_string_lossy().into_owned(),
        name: "corpus".to_string(),
        added_at_unix_ms: 1,
    });
    registry.save(&paths).unwrap();

    let generation_number = next_generation(&paths.root_dir(&id)).unwrap();
    let build = IndexBuildOptions {
        paths: &paths,
        root_abs: &root,
        root_id: id,
        generation: generation_number,
        policy: IndexPolicy::default(),
        threads: 2,
        built_by: "test",
        progress: None,
    };
    let report = build_index(&build).unwrap();
    assert_eq!(report.doc_count, files.len() as u64);

    // Also validate both readers directly.
    match Generation::open_current(&paths.root_dir(&id), id).unwrap() {
        OpenOutcome::Valid(generation) => {
            assert_eq!(generation.files.doc_count(), files.len() as u32);
            assert_eq!(generation.trigrams.entry_count(), report.trigram_count);
            for doc in 0..generation.files.doc_count() {
                let rel = generation.files.doc_path(doc);
                let meta = generation.files.meta(doc);
                assert!(generation.files.lookup_doc(rel).is_some());
                assert_eq!(
                    generation.files.doc(doc).has_trigrams(),
                    meta.has_trigrams()
                );
            }
        }
        other => panic!("expected valid generation, got {other:?}"),
    }

    let engine = Engine::new(&paths, 1);
    let mut queries: Vec<String> = vec![
        "alpha".into(),
        "beta".into(),
        "gamma".into(),
        "alpha token".into(),
        "zzzzz".into(),
    ];
    let token_alphabet = b"abcdeXYZ ";
    for _ in 0..20 {
        let len = rng.range(3, 8);
        let mut needle = String::from_utf8(rng.bytes(token_alphabet, len)).unwrap();
        if needle.contains('\n') {
            needle = needle.replace('\n', "x");
        }
        queries.push(needle);
    }
    // A token that exists in one indexed document.
    queries.push("needlephrase".into());

    let mut total_hits = 0usize;
    for query in &queries {
        let scan_opts = corpus_opts(SearchMode::Scan, &root, query);
        let indexed_opts = corpus_opts(SearchMode::Indexed, &root, query);
        let auto_opts = corpus_opts(SearchMode::Auto, &root, query);

        let (scan_events, scan_summary) = engine.collect(&scan_opts, 0).unwrap();
        let (indexed_events, indexed_summary) = engine.collect(&indexed_opts, 0).unwrap();
        let (auto_events, auto_summary) = engine.collect(&auto_opts, 0).unwrap();

        let scan = match_tuples(&scan_events);
        let indexed = match_tuples(&indexed_events);
        let auto = match_tuples(&auto_events);
        total_hits += scan.len();
        assert_eq!(
            indexed, scan,
            "indexed result set differs from scan for query {query:?}"
        );
        assert_eq!(
            auto, scan,
            "auto result set differs from scan for query {query:?}"
        );

        // Summary contract.
        assert_eq!(scan_summary.mode, ExecMode::Scan);
        assert!(matches!(scan_summary.freshness, Freshness::Live));
        assert_eq!(indexed_summary.mode, ExecMode::Indexed);
        assert!(matches!(indexed_summary.freshness, Freshness::Snapshot(_)));
        let snapshot = match &indexed_summary.freshness {
            Freshness::Snapshot(Some(info)) => info,
            other => panic!("strict indexed must carry a snapshot record, got {other:?}"),
        };
        assert_eq!(snapshot.generation, generation_number);
        assert_eq!(indexed_summary.roots.len(), 1);
        assert_eq!(indexed_summary.roots[0].generation, Some(generation_number));
        assert!(indexed_summary.roots[0].reconcile.is_none());
        assert_eq!(auto_summary.mode, ExecMode::IndexedScan);
        assert!(matches!(auto_summary.freshness, Freshness::Live));
        assert!(auto_summary.roots[0].reconcile.is_some());

        // Verification always reads live bytes; every indexed match event has
        // source "index" and every auto match has "index" or "scan".
        for event in &indexed_events {
            if let SearchEvent::Match(hit) = event {
                assert_eq!(hit.source, EventSource::Index);
            }
        }
        for event in &auto_events {
            if let SearchEvent::Match(hit) = event {
                assert!(matches!(hit.source, EventSource::Index | EventSource::Scan));
            }
        }
    }
    assert!(total_hits > 20, "corpus queries should produce matches");
}
