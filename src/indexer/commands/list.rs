//! `seek index list` implementation.

use serde::Serialize;

use crate::config::{AppPaths, format_unix_ms, human_bytes};
use crate::error::{Result, SeekError};
use crate::output::escape_text;
use crate::storage::registry::Registry;

use super::super::inspect::{RootInspection, inspect_root};

// ── index list ──────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct ListRootJson {
    id: String,
    name: String,
    path: String,
    doc_count: Option<u64>,
    index_bytes: Option<u64>,
    generation: Option<u64>,
    built_at_unix_ms: Option<u64>,
    status: &'static str,
}

#[derive(Serialize)]
struct ListJson {
    roots: Vec<ListRootJson>,
}

pub(super) fn index_list(json: bool) -> Result<i32> {
    let paths = AppPaths::resolve()?;
    let registry = Registry::load(&paths)?;
    let inspections: Vec<RootInspection> = registry
        .sorted_by_path()
        .iter()
        .map(|root| inspect_root(&paths, root, false))
        .collect();

    if json {
        let records: Vec<ListRootJson> = inspections
            .iter()
            .map(|info| {
                let meta = info.meta.as_ref();
                ListRootJson {
                    id: info.root.id.clone(),
                    name: info.root.name.clone(),
                    path: info.root.path.clone(),
                    doc_count: meta.map(|m| m.doc_count),
                    index_bytes: info.index_bytes,
                    generation: info.generation,
                    built_at_unix_ms: meta.map(|m| m.built_at_unix_ms),
                    status: info.state,
                }
            })
            .collect();
        let doc = ListJson { roots: records };
        let line = serde_json::to_string(&doc)
            .map_err(|err| SeekError::Other(format!("cannot serialize JSON: {err}")))?;
        println!("{line}");
    } else {
        let header: Vec<String> = [
            "ID",
            "NAME",
            "PATH",
            "FILES",
            "SIZE",
            "GENERATION",
            "UPDATED",
            "STATUS",
        ]
        .iter()
        .map(|cell| cell.to_string())
        .collect();
        let rows: Vec<Vec<String>> = inspections
            .iter()
            .map(|info| {
                let meta = info.meta.as_ref();
                vec![
                    escape_text(&info.root.id),
                    escape_text(&info.root.name),
                    escape_text(&info.root.path),
                    meta.map(|m| m.doc_count.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    info.index_bytes
                        .map(human_bytes)
                        .unwrap_or_else(|| "-".to_string()),
                    info.generation
                        .map(|g| g.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    meta.map(|m| format_unix_ms(m.built_at_unix_ms))
                        .unwrap_or_else(|| "-".to_string()),
                    info.state.to_string(),
                ]
            })
            .collect();
        let mut widths = vec![0usize; header.len()];
        for (i, cell) in header.iter().enumerate() {
            widths[i] = cell.len();
        }
        for row in &rows {
            for (i, cell) in row.iter().enumerate() {
                widths[i] = widths[i].max(cell.chars().count());
            }
        }
        let mut out = String::new();
        print_table_row(&header, &widths, &mut out);
        for row in &rows {
            print_table_row(row, &widths, &mut out);
        }
        print!("{out}");
    }
    Ok(0)
}

fn print_table_row(cells: &[String], widths: &[usize], out: &mut String) {
    for (i, cell) in cells.iter().enumerate() {
        if i + 1 == cells.len() {
            out.push_str(cell);
        } else {
            out.push_str(cell);
            let pad = widths[i].saturating_sub(cell.chars().count());
            for _ in 0..pad {
                out.push(' ');
            }
            out.push_str("  ");
        }
    }
    out.push('\n');
}
