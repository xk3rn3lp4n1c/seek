//! Execution planner: root resolution, strategy selection and policy checks.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::AppPaths;
use crate::error::{Result, SeekError};
use crate::indexer::Scope;
use crate::policy::IndexPolicy;
use crate::scanner;
use crate::storage::RootId;
use crate::storage::generation::{Generation, OpenOutcome};
use crate::storage::registry::{EnrolledRoot, Registry};

use super::events::SearchRoot;
use super::options::{SearchMode, SearchOptions};

// ── Planner (architecture §2.7, §6.3, §6.4) ────────────────────────────────

/// Per-root execution strategy chosen by the planner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Strategy {
    Scan,
    /// Strict snapshot (`reconcile == false`) or `indexed+scan`
    /// (`reconcile == true`).
    Index {
        generation: u64,
        reconcile: bool,
    },
}

/// A resolved search root plus its planned strategy and (when indexed) the
/// already-opened generation.
pub(crate) struct PlannedRoot {
    pub root: SearchRoot,
    pub scope: Scope,
    pub strategy: Strategy,
    pub generation: Option<Generation>,
}

impl PlannedRoot {
    fn scan(root: SearchRoot, scope: Scope) -> Self {
        Self {
            root,
            scope,
            strategy: Strategy::Scan,
            generation: None,
        }
    }
}

pub(super) struct PlanResult {
    pub(super) roots: Vec<PlannedRoot>,
    pub(super) warnings: Vec<String>,
}

/// Resolve search roots and their execution strategies (architecture §6.3).
#[allow(dead_code)]
pub(crate) fn plan(opts: &SearchOptions, paths: &AppPaths) -> Result<Vec<(SearchRoot, Strategy)>> {
    let planned = plan_detailed(opts, paths)?;
    Ok(planned
        .roots
        .into_iter()
        .map(|entry| (entry.root, entry.strategy))
        .collect())
}

pub(super) fn plan_detailed(opts: &SearchOptions, paths: &AppPaths) -> Result<PlanResult> {
    let registry = Registry::load(paths)?;
    let mut warnings: Vec<String> = Vec::new();
    let mut search_roots: Vec<(SearchRoot, Scope)> = Vec::new();

    if opts.global {
        let enrolled = registry.sorted_by_path();
        let prefixes = compute_root_prefixes(&enrolled);
        for (entry, prefix) in enrolled.iter().zip(prefixes) {
            let Some(id) = entry.root_id() else {
                continue;
            };
            let abs = entry.path_buf();
            search_roots.push((
                SearchRoot {
                    abs_path: abs.clone(),
                    display_prefix: prefix,
                    root_id: Some(id),
                    enrolled_root: Some(abs),
                },
                Scope::all(),
            ));
        }
    } else {
        let default_path = [PathBuf::from(".")];
        let args: &[PathBuf] = if opts.paths.is_empty() {
            &default_path
        } else {
            &opts.paths
        };
        let mut seen: HashSet<PathBuf> = HashSet::new();
        for arg in args {
            let canonical = fs::canonicalize(arg).map_err(|err| match err.kind() {
                std::io::ErrorKind::NotFound => SeekError::PathNotFound { path: arg.clone() },
                _ => SeekError::Io {
                    path: arg.clone(),
                    source: err,
                },
            })?;
            if !seen.insert(canonical.clone()) {
                continue;
            }
            let file_only = fs::metadata(&canonical)
                .map(|m| m.is_file())
                .unwrap_or(false);
            let (root_id, enrolled_root, scope) = match registry.enrolled_ancestor(&canonical) {
                Some(enrolled) => match enrolled.root_id() {
                    Some(id) => {
                        let enrolled_path = enrolled.path_buf();
                        let scope =
                            crate::indexer::scope_for_path(&enrolled_path, &canonical, file_only);
                        (Some(id), Some(enrolled_path), scope)
                    }
                    None => (None, None, Scope::all()),
                },
                None => (None, None, Scope::all()),
            };
            search_roots.push((
                SearchRoot {
                    abs_path: canonical,
                    display_prefix: scanner::clean_display_prefix(arg),
                    root_id,
                    enrolled_root,
                },
                scope,
            ));
        }
    }

    let query_eligible = opts.index_query_eligible();
    let mut planned: Vec<PlannedRoot> = Vec::with_capacity(search_roots.len());
    let mut strict_errors: Vec<String> = Vec::new();

    for (root, scope) in search_roots {
        match opts.mode {
            SearchMode::Scan => planned.push(PlannedRoot::scan(root, scope)),
            SearchMode::Indexed => {
                match plan_strict_root(opts, paths, root, scope, query_eligible) {
                    Ok(entry) => planned.push(entry),
                    Err(err) => {
                        if opts.global {
                            strict_errors.push(err.to_string());
                        } else {
                            return Err(err);
                        }
                    }
                }
            }
            SearchMode::Auto => {
                let entry =
                    plan_auto_root(opts, paths, root, scope, query_eligible, &mut warnings)?;
                planned.push(entry);
            }
        }
    }

    if !strict_errors.is_empty() {
        return Err(SeekError::Other(strict_errors.join("; ")));
    }
    Ok(PlanResult {
        roots: planned,
        warnings,
    })
}

fn open_outcome_for(paths: &AppPaths, root_id: RootId) -> Result<OpenOutcome> {
    Generation::open_current(&paths.root_dir(&root_id), root_id)
}

fn plan_strict_root(
    opts: &SearchOptions,
    paths: &AppPaths,
    root: SearchRoot,
    scope: Scope,
    query_eligible: bool,
) -> Result<PlannedRoot> {
    let Some(id) = root.root_id else {
        return Err(SeekError::NotEnrolled {
            path: root.abs_path.clone(),
        });
    };
    if !query_eligible {
        return Err(SeekError::QueryNotEligible);
    }
    match open_outcome_for(paths, id)? {
        OpenOutcome::Valid(generation) => {
            if let Some((detail, flag)) = policy_incompatibility(&generation.meta.policy, opts) {
                return Err(SeekError::PolicyIncompatible {
                    root: root.abs_path.clone(),
                    detail,
                    flag,
                });
            }
            let gen_number = generation.generation;
            Ok(PlannedRoot {
                root,
                scope,
                strategy: Strategy::Index {
                    generation: gen_number,
                    reconcile: false,
                },
                generation: Some(generation),
            })
        }
        OpenOutcome::Missing => Err(SeekError::IndexUnavailable {
            root: root.abs_path.clone(),
            state: "missing a published generation".to_string(),
        }),
        OpenOutcome::Corrupt(detail) => Err(SeekError::IndexUnavailable {
            root: root.abs_path.clone(),
            state: format!("corrupt ({detail})"),
        }),
        OpenOutcome::Incompatible { found, expected } => Err(SeekError::IncompatibleIndex {
            root: root.abs_path.clone(),
            found,
            expected,
        }),
    }
}

fn plan_auto_root(
    opts: &SearchOptions,
    paths: &AppPaths,
    root: SearchRoot,
    scope: Scope,
    query_eligible: bool,
    warnings: &mut Vec<String>,
) -> Result<PlannedRoot> {
    let Some(id) = root.root_id else {
        return Ok(PlannedRoot::scan(root, scope));
    };
    if !query_eligible {
        return Ok(PlannedRoot::scan(root, scope));
    }
    match open_outcome_for(paths, id)? {
        OpenOutcome::Valid(generation) => {
            let gen_number = generation.generation;
            let fuzzy = opts.target.is_fuzzy();
            Ok(PlannedRoot {
                root,
                scope,
                strategy: Strategy::Index {
                    generation: gen_number,
                    // Fuzzy auto uses the path table without reconcile (§7).
                    reconcile: !fuzzy,
                },
                generation: Some(generation),
            })
        }
        OpenOutcome::Missing => Ok(PlannedRoot::scan(root, scope)),
        OpenOutcome::Corrupt(detail) => {
            warnings.push(format!(
                "index for {} is corrupt ({detail}); falling back to direct scan",
                root.abs_path.display()
            ));
            Ok(PlannedRoot::scan(root, scope))
        }
        OpenOutcome::Incompatible { found, expected } => {
            warnings.push(format!(
                "index for {} has incompatible schema version {} (expected {}); falling back to direct scan",
                root.abs_path.display(),
                found,
                expected
            ));
            Ok(PlannedRoot::scan(root, scope))
        }
    }
}

/// Strict-indexed subset rule (architecture §6.4).
///
/// Returns `(detail, rebuild flag)` when the query's policy is looser than the
/// index policy (the strict snapshot could miss allowed files).
fn policy_incompatibility(policy: &IndexPolicy, opts: &SearchOptions) -> Option<(String, String)> {
    if opts.hidden && !policy.hidden {
        return Some(("without hidden files".to_string(), "--hidden".to_string()));
    }
    if opts.no_ignore && !policy.no_ignore {
        return Some((
            "with ignore rules enabled".to_string(),
            "--no-ignore".to_string(),
        ));
    }
    if opts.include_sensitive && !policy.include_sensitive {
        return Some((
            "without sensitive paths".to_string(),
            "--include-sensitive".to_string(),
        ));
    }
    if opts.follow_links && !policy.follow_links {
        return Some((
            "without following symlinks".to_string(),
            "--follow".to_string(),
        ));
    }
    if opts.max_file_size == 0 && policy.max_file_size != 0 {
        return Some((
            format!(
                "with a maximum file size of {}",
                crate::config::human_bytes(policy.max_file_size)
            ),
            "--max-file-size 0".to_string(),
        ));
    }
    if opts.max_file_size > 0
        && policy.max_file_size > 0
        && opts.max_file_size > policy.max_file_size
    {
        return Some((
            format!(
                "with a smaller maximum file size ({})",
                crate::config::human_bytes(policy.max_file_size)
            ),
            format!("--max-file-size {}", opts.max_file_size),
        ));
    }
    None
}

/// Display prefixes for `--global`: unique basename, else shortest unique
/// trailing component sequence, else the full path.
fn compute_root_prefixes(roots: &[&EnrolledRoot]) -> Vec<String> {
    let components: Vec<Vec<String>> = roots
        .iter()
        .map(|root| {
            Path::new(&root.path)
                .components()
                .filter_map(|component| match component {
                    std::path::Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect()
        })
        .collect();
    let mut out = Vec::with_capacity(roots.len());
    for (index, comps) in components.iter().enumerate() {
        if comps.is_empty() {
            out.push(roots[index].path.clone());
            continue;
        }
        let mut chosen: Option<String> = None;
        for k in 1..=comps.len() {
            let candidate = comps[comps.len() - k..].join("/");
            let unique = components.iter().enumerate().all(|(other_index, other)| {
                if other_index == index {
                    return true;
                }
                let other_candidate = if other.len() >= k {
                    other[other.len() - k..].join("/")
                } else {
                    other.join("/")
                };
                other_candidate != candidate
            });
            if unique {
                chosen = Some(candidate);
                break;
            }
        }
        out.push(chosen.unwrap_or_else(|| roots[index].path.clone()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{ColorMode, Target};
    use std::path::PathBuf;

    #[test]
    fn policy_subset_checks() {
        let policy = IndexPolicy::default();
        let mut opts = SearchOptions {
            query: "needle".to_string(),
            target: Target::Content,
            regex: false,
            ignore_case: false,
            paths: vec![PathBuf::from(".")],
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
            mode: SearchMode::Indexed,
            json: false,
            color: ColorMode::Never,
            stats: false,
        };
        assert!(policy_incompatibility(&policy, &opts).is_none());
        // Stricter query policy is fine.
        opts.max_file_size = 1024;
        assert!(policy_incompatibility(&policy, &opts).is_none());
        opts.ext = vec!["rs".to_string()];
        assert!(policy_incompatibility(&policy, &opts).is_none());
        // Looser query policy is rejected with the flag to rebuild with.
        opts.hidden = true;
        let (detail, flag) = policy_incompatibility(&policy, &opts).unwrap();
        assert!(detail.contains("hidden"));
        assert_eq!(flag, "--hidden");
        opts.hidden = false;
        opts.no_ignore = true;
        assert_eq!(
            policy_incompatibility(&policy, &opts).unwrap().1,
            "--no-ignore"
        );
        opts.no_ignore = false;
        opts.include_sensitive = true;
        assert_eq!(
            policy_incompatibility(&policy, &opts).unwrap().1,
            "--include-sensitive"
        );
        opts.include_sensitive = false;
        opts.follow_links = true;
        assert_eq!(
            policy_incompatibility(&policy, &opts).unwrap().1,
            "--follow"
        );
        opts.follow_links = false;
        opts.max_file_size = 0;
        assert_eq!(
            policy_incompatibility(&policy, &opts).unwrap().1,
            "--max-file-size 0"
        );
        opts.max_file_size = 8 * 1024 * 1024;
        assert!(
            policy_incompatibility(&policy, &opts)
                .unwrap()
                .1
                .contains("--max-file-size")
        );
    }

    #[test]
    fn root_prefixes_basename_then_trailing_components() {
        let make = |path: &str, name: &str| EnrolledRoot {
            id: "0123456789abcdef".to_string(),
            path: path.to_string(),
            name: name.to_string(),
            added_at_unix_ms: 0,
        };
        let roots = [
            make("/x/alpha/app", "app"),
            make("/y/beta/app", "app"),
            make("/x/alpha/other", "other"),
        ];
        let refs: Vec<&EnrolledRoot> = roots.iter().collect();
        let prefixes = compute_root_prefixes(&refs);
        assert_eq!(prefixes, vec!["alpha/app", "beta/app", "other"]);

        let unique = [make("/x/app", "app"), make("/y/lib", "lib")];
        let refs: Vec<&EnrolledRoot> = unique.iter().collect();
        assert_eq!(compute_root_prefixes(&refs), vec!["app", "lib"]);
    }
}
