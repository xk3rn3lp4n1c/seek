//! Shared synthetic corpora for criterion benchmarks (architecture §13.2).
//!
//! Everything is generated in memory from a seeded LCG so benchmarks are
//! reproducible and do not touch the network or a real project tree.

#![allow(dead_code)]

/// Deterministic 64-bit LCG.
pub struct Lcg(u64);

impl Lcg {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(6364136223846793005).wrapping_add(1))
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() >> 16) as usize % n.max(1)
    }
}

const WORDS: &[&str] = &[
    "fn",
    "let",
    "mut",
    "struct",
    "impl",
    "return",
    "match",
    "self",
    "value",
    "result",
    "alpha",
    "beta",
    "gamma",
    "delta",
    "controller",
    "service",
    "repository",
    "handler",
    "request",
    "response",
    "ticket",
    "user",
    "session",
    "token",
    "index",
    "search",
    "needle",
    "TODO",
    "FIXME",
    "if",
    "else",
    "for",
    "while",
    "loop",
    "pub",
    "use",
    "mod",
    "const",
    "static",
];

/// Generate deterministic pseudo-source text of roughly `bytes` bytes.
pub fn synthetic_text(bytes: usize, seed: u64) -> Vec<u8> {
    let mut rng = Lcg::new(seed);
    let mut out = Vec::with_capacity(bytes + 64);
    while out.len() < bytes {
        let words = 4 + rng.below(10);
        for i in 0..words {
            if i > 0 {
                out.push(b' ');
            }
            out.extend_from_slice(WORDS[rng.below(WORDS.len())].as_bytes());
        }
        out.push(b'\n');
    }
    out.truncate(bytes);
    out
}

/// Generate `count` documents of about `doc_len` bytes each.
pub fn synthetic_docs(count: usize, doc_len: usize) -> Vec<Vec<u8>> {
    (0..count)
        .map(|i| synthetic_text(doc_len, 0x9E37_79B9_7F4A_7C15 ^ (i as u64)))
        .collect()
}

/// Generate `count` synthetic repository paths.
pub fn synthetic_paths(count: usize) -> Vec<String> {
    (0..count)
        .map(|i| match i % 4 {
            0 => format!("app/Http/Controllers/UserController{i}.php"),
            1 => format!("src/modules/ticket_handlers/ticket_controller_{i}.rs"),
            2 => format!("src/main/resources/templates/page_{i}.html"),
            _ => format!("lib/util/helpers/session_helper_{i}.rs"),
        })
        .collect()
}
