//! Loading in-memory state from a published generation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;

use crate::error::{Result, SeekError};
use crate::policy::IndexPolicy;
use crate::storage::generation::{Generation, TRIGRAMS_FILE};
use crate::storage::read_exact_at;
use crate::storage::trigrams::KEYS_OFF;

use super::state::{LiveDoc, MemoryIndex};

impl MemoryIndex {
    pub fn from_generation(generation: &Generation, policy: IndexPolicy) -> Result<Self> {
        let files = &generation.files;
        let mut docs_by_id: Vec<LiveDoc> = Vec::with_capacity(files.doc_count() as usize);
        for id in 0..files.doc_count() {
            let meta = files.meta(id);
            docs_by_id.push(LiveDoc {
                rel_path: files.doc_path(id).to_vec(),
                size: meta.size,
                mtime_ns: meta.mtime_ns,
                trigrams: Vec::new(),
            });
        }

        let entry_count = generation.trigrams.entry_count();
        if entry_count > 0 {
            let tri_path = generation.dir.join(TRIGRAMS_FILE);
            let file = File::open(&tri_path).map_err(|source| SeekError::Io {
                path: tri_path.clone(),
                source,
            })?;
            let keys_off = KEYS_OFF;
            let offs_off = keys_off
                .checked_add(entry_count.checked_mul(4).ok_or_else(|| {
                    SeekError::IndexCorrupt("trigrams.bin: key table overflow".into())
                })?)
                .ok_or_else(|| {
                    SeekError::IndexCorrupt("trigrams.bin: offset table overflow".into())
                })?;
            const CHUNK: u64 = 512;
            let mut keys_buf = vec![0u8; CHUNK as usize * 4];
            let mut offs_buf = vec![0u8; (CHUNK as usize + 1) * 8];
            let mut index = 0u64;
            while index < entry_count {
                let n = (entry_count - index).min(CHUNK) as usize;
                read_exact_at(&file, &mut keys_buf[..n * 4], keys_off + index * 4).map_err(
                    |err| SeekError::IndexCorrupt(format!("trigrams.bin: cannot read keys: {err}")),
                )?;
                read_exact_at(&file, &mut offs_buf[..(n + 1) * 8], offs_off + index * 8).map_err(
                    |err| {
                        SeekError::IndexCorrupt(format!("trigrams.bin: cannot read offsets: {err}"))
                    },
                )?;
                for j in 0..n {
                    let tri = u32::from_le_bytes(
                        keys_buf[j * 4..j * 4 + 4]
                            .try_into()
                            .expect("4-byte trigram key"),
                    );
                    let start = u64::from_le_bytes(
                        offs_buf[j * 8..j * 8 + 8]
                            .try_into()
                            .expect("8-byte offset"),
                    );
                    let end = u64::from_le_bytes(
                        offs_buf[(j + 1) * 8..(j + 1) * 8 + 8]
                            .try_into()
                            .expect("8-byte offset"),
                    );
                    let doc_ids = generation.trigrams.decode_range(start, end)?;
                    for doc_id in doc_ids {
                        match docs_by_id.get_mut(doc_id as usize) {
                            Some(doc) => doc.trigrams.push(tri),
                            None => {
                                return Err(SeekError::IndexCorrupt(format!(
                                    "trigrams.bin: posting doc id {doc_id} is out of range"
                                )));
                            }
                        }
                    }
                }
                index += n as u64;
            }
        }

        let mut docs = BTreeMap::new();
        for doc in docs_by_id {
            docs.insert(doc.rel_path.clone(), doc);
        }
        let mut dirs = BTreeSet::new();
        for id in 0..files.dir_count() {
            dirs.insert(files.dir_path(id).to_vec());
        }
        Ok(Self { policy, docs, dirs })
    }
}
