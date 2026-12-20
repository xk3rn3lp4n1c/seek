//! Indexer explicit flush handling.

use std::time::Instant;

use crate::daemon::protocol::{ErrorPayload, FlushResult};
use crate::daemon::server::state::{RootPhase, RootRuntime};

use super::Indexer;
use super::elapsed_ms;

impl Indexer {
    pub(super) fn flush_root(
        &mut self,
        i: usize,
        now: u64,
    ) -> std::result::Result<u64, ErrorPayload> {
        if !matches!(self.roots[i].phase, RootPhase::Watching) || self.roots[i].memory.is_none() {
            if matches!(self.roots[i].phase, RootPhase::Missing) {
                return Ok(0);
            }
            let message = self.roots[i].last_error.clone().unwrap_or_else(|| {
                format!(
                    "root {} is in {} state",
                    self.roots[i].root.path,
                    self.roots[i].phase.as_str()
                )
            });
            return Err(ErrorPayload::internal(message));
        }
        let changes = self.roots[i].debouncer.take();
        let mut applied = 0u64;
        if !changes.is_empty() {
            let _guard = self.shared.busy();
            let result = {
                let RootRuntime {
                    memory, root_abs, ..
                } = &mut self.roots[i];
                match memory.as_mut() {
                    Some(memory) => memory
                        .apply_changes(root_abs, &changes)
                        .map_err(|err| err.to_string()),
                    None => Err("root index is not loaded".to_string()),
                }
            };
            match result {
                Ok(count) => {
                    applied = count;
                    if count > 0 {
                        self.roots[i].dirty = true;
                    }
                }
                Err(message) => {
                    self.set_error(i, message.clone(), now);
                    return Err(ErrorPayload::internal(message));
                }
            }
        }
        if self.roots[i].dirty {
            let _guard = self.shared.busy();
            self.publish_root(i, now)?;
        }
        self.publish_status();
        Ok(applied)
    }

    pub(super) fn flush_cmd(
        &mut self,
        root: Option<String>,
        now: u64,
    ) -> std::result::Result<FlushResult, ErrorPayload> {
        self.shared.touch();
        let started = Instant::now();
        match root {
            Some(root_hex) => {
                let Some(i) = self.roots.iter().position(|rt| rt.root.id == root_hex) else {
                    return Err(ErrorPayload::bad_request(format!(
                        "unknown root: {root_hex}"
                    )));
                };
                let applied = self.flush_root(i, now)?;
                let rt = &self.roots[i];
                Ok(FlushResult {
                    root_id: Some(rt.root.id.clone()),
                    generation: rt.generation,
                    applied,
                    duration_ms: elapsed_ms(started),
                })
            }
            None => {
                let mut applied = 0u64;
                for i in 0..self.roots.len() {
                    applied += self.flush_root(i, now)?;
                }
                Ok(FlushResult {
                    root_id: None,
                    generation: None,
                    applied,
                    duration_ms: elapsed_ms(started),
                })
            }
        }
    }
}
