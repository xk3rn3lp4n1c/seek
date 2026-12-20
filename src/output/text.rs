//! Text-mode summary, stats block and styled snippet rendering.

use crate::config::human_bytes;
use crate::search::{Freshness, RunSummary, SearchOptions, Target};

use super::snippet::SnippetView;
use super::style::{STYLE_MATCH, STYLE_RESET};

pub(super) fn summary_text(opts: &SearchOptions, summary: &RunSummary) -> String {
    let noun = match opts.target {
        Target::Content => {
            if summary.results == 1 {
                "match"
            } else {
                "matches"
            }
        }
        Target::FileName => "files",
        Target::DirName => "dirs",
        Target::FuzzyPath | Target::FuzzyFile | Target::FuzzyDir => "paths",
    };
    let mut line = format!(
        "{} {} | {} | elapsed: {:.1} ms",
        summary.results,
        noun,
        summary.mode.as_str(),
        summary.elapsed.as_secs_f64() * 1000.0
    );
    if let Freshness::Snapshot(Some(info)) = &summary.freshness {
        line.push_str(&format!(
            " | snapshot: generation {}, age {}s",
            info.generation,
            info.age.as_secs()
        ));
    }
    line
}

pub(super) fn stats_block(summary: &RunSummary) -> String {
    let stats = &summary.stats;
    let reconcile = stats.reconcile.unwrap_or_default();
    format!(
        "seek stats:\n  mode: {} | freshness: {} | limit reached: {} | threads: {}\n  visited: {} files, {} dirs | searched: {} files, {}\n  skipped: ext={} too_large={} binary={} unreadable={}\n  pruned: sensitive={} default_dir={} symlink={}\n  index: {} candidates, {} verified, new={} changed={} removed={}\n  elapsed: {:.1} ms (walk {:.1}, scan {:.1}, verify {:.1}, index {:.1})\n",
        summary.mode.as_str(),
        summary.freshness.as_str(),
        if summary.limit_reached { "yes" } else { "no" },
        stats.threads,
        stats.files_visited,
        stats.dirs_visited,
        stats.files_searched,
        human_bytes(stats.bytes_searched),
        stats.skipped.ext,
        stats.skipped.too_large,
        stats.skipped.binary,
        stats.skipped.unreadable,
        stats.pruned.sensitive,
        stats.pruned.default_dir,
        stats.pruned.symlink,
        stats.sorted_candidates,
        stats.verified,
        reconcile.added,
        reconcile.changed,
        reconcile.removed,
        stats.elapsed.as_secs_f64() * 1000.0,
        stats.elapsed_walk.as_secs_f64() * 1000.0,
        stats.elapsed_scan.as_secs_f64() * 1000.0,
        stats.elapsed_verify.as_secs_f64() * 1000.0,
        stats.elapsed_index.as_secs_f64() * 1000.0,
    )
}

pub(super) fn push_styled_snippet(out: &mut String, view: &SnippetView) {
    let mut cursor = 0usize;
    for &(start, end) in &view.ranges {
        let start = (start as usize).max(cursor).min(view.text.len());
        let end = (end as usize).max(start).min(view.text.len());
        if end <= start {
            continue;
        }
        if !view.text.is_char_boundary(start) || !view.text.is_char_boundary(end) {
            continue;
        }
        out.push_str(&view.text[cursor..start]);
        out.push_str(STYLE_MATCH);
        out.push_str(&view.text[start..end]);
        out.push_str(STYLE_RESET);
        cursor = end;
    }
    out.push_str(&view.text[cursor..]);
}
