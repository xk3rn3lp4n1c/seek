//! Generation lifecycle: immutable `gen-N` directories, the `current` pointer,
//! atomic publish, garbage collection and recovery (architecture §5.4).
//!
//! Only the `current` file points at the active generation. A build writes into
//! `gen-NNNNNNNNNN.tmp/`, fsyncs every file and the directory, renames it to
//! `gen-NNNNNNNNNN/`, then atomically replaces `current`. Readers never take a
//! lock; a reader that loses a GC race simply retries once from `current`.

mod meta;
mod open;
mod publish;
#[cfg(test)]
mod tests;

pub use meta::{
    CURRENT_FILE, FILES_FILE, GenerationMeta, META_FILE, TRIGRAMS_FILE, gen_dir_name,
    gen_tmp_dir_name, next_generation, read_current, write_meta,
};
pub use open::{Generation, OpenOutcome};
pub use publish::{begin_tmp, cleanup_tmp, gc, publish};
