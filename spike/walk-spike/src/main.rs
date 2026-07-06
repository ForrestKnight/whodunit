//! walk-spike: go/no-go spike for the gix streaming history walk.
//!
//! Walks HEAD's first-parent chain, diffs each non-merge commit against its
//! first parent with rename tracking enabled, counts added/removed lines per
//! file, and reports throughput. `--numstat` emits one record per file change
//! so a script can diff the output against `git log --numstat` as an oracle.
//!
//! Usage: walk-spike <repo-path> [--limit N] [--numstat] [--no-line-counts]

use std::ops::ControlFlow;
use std::time::Instant;

use anyhow::{Context, Result};
use gix::bstr::ByteSlice;
use gix::object::tree::diff::Change;

#[derive(Default)]
struct Totals {
    commits: u64,
    merges_skipped: u64,
    file_changes: u64,
    renames: u64,
    binary_or_uncounted: u64,
    lines_added: u64,
    lines_removed: u64,
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let repo_path = args
        .next()
        .context("usage: walk-spike <repo-path> [--limit N] [--numstat] [--no-line-counts]")?;
    let mut limit: Option<u64> = None;
    let mut emit_numstat = false;
    let mut line_counts = true;
    let mut debug_commit: Option<String> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--limit" => limit = Some(args.next().context("--limit needs a value")?.parse()?),
            "--numstat" => emit_numstat = true,
            "--no-line-counts" => line_counts = false,
            "--debug-commit" => debug_commit = Some(args.next().context("--debug-commit needs a value")?),
            other => anyhow::bail!("unknown arg: {other}"),
        }
    }

    let mut repo = gix::open(&repo_path).with_context(|| format!("failed to open repo at {repo_path}"))?;
    // Object cache is critical: tree diffs revisit the same trees/blobs constantly.
    repo.object_cache_size_if_unset(96 * 1024 * 1024);
    // Diff algorithm stays at gix's default (Histogram). Empirically it
    // matches `git log --numstat` (Myers + git's private speed heuristics)
    // on 99.9% of git.git commits, while imara-diff's Myers diverges on ~3%.

    let head_id = repo.head_id().context("repo has no HEAD commit")?;
    let start = Instant::now();
    let mut totals = Totals::default();

    // One resource cache reused across all blob diffs; cleared (allocation kept)
    // after each change, per gix's own convention in Platform::stats().
    let mut resource_cache = repo.diff_resource_cache_for_tree_diff()?;

    let walk = repo.rev_walk([head_id]).first_parent_only().all()?;
    for info in walk {
        let info = info?;
        if let Some(n) = limit {
            if totals.commits >= n {
                break;
            }
        }
        totals.commits += 1;

        let commit = info.object()?;
        // First-parent walk: merge commits are skipped by default (their diff
        // vs. first parent attributes the whole merged branch to the merger).
        // NOTE: under first_parent_only() the walk's `info.parent_ids` only
        // contains the parent that was followed, so merge detection must read
        // the commit object's real parent list.
        if commit.parent_ids().nth(1).is_some() {
            totals.merges_skipped += 1;
            continue;
        }
        let current_tree = commit.tree()?;
        let parent_tree = match info.parent_ids.first() {
            Some(parent_id) => repo.find_commit(*parent_id)?.tree()?,
            None => repo.empty_tree(),
        };

        if emit_numstat {
            println!("commit {}", info.id);
        }

        let mut platform = parent_tree.changes()?;
        platform.options(|opts| {
            opts.track_path();
            // 50% similarity like git's -M50% default. gix's `limit` counts
            // src*dst pairs directly, while git's renameLimit of 1000 allows
            // 1000^2 pairs — square it to match git's effective behavior.
            opts.track_rewrites(Some(gix::diff::Rewrites {
                limit: 1_000_000,
                ..Default::default()
            }));
        });
        let debug_this = debug_commit.as_deref().is_some_and(|d| info.id.to_string().starts_with(d));
        platform.for_each_to_obtain_tree(&current_tree, |change| {
            if debug_this {
                eprintln!("DEBUG change: {change:?}");
            }
            if !change.entry_mode().is_blob_or_symlink() {
                return Ok::<_, std::convert::Infallible>(ControlFlow::Continue(()));
            }
            totals.file_changes += 1;

            // Rewrites carry their line stats from similarity detection; None
            // means an exact rename (0 added / 0 removed), not "unknown".
            let (counts, rename_source) = match change {
                Change::Rewrite { diff, source_location, copy, .. } => {
                    if copy {
                        // Copy detection is off; be loud if one shows up anyway.
                        eprintln!("unexpected copy change at {}", change.location());
                    }
                    totals.renames += 1;
                    (Some(diff.unwrap_or_default()), Some(source_location))
                }
                _ if line_counts => {
                    let stats = change
                        .diff(&mut resource_cache)
                        .ok()
                        .and_then(|mut p| p.line_counts().ok())
                        .flatten();
                    resource_cache.clear_resource_cache_keep_allocation();
                    (stats, None)
                }
                _ => (None, None),
            };

            match counts {
                Some(c) => {
                    totals.lines_added += u64::from(c.insertions);
                    totals.lines_removed += u64::from(c.removals);
                }
                None if line_counts => totals.binary_or_uncounted += 1,
                None => {}
            }

            if emit_numstat {
                let (a, d) = counts.map_or(("-".to_string(), "-".to_string()), |c| {
                    (c.insertions.to_string(), c.removals.to_string())
                });
                match rename_source {
                    Some(src) => println!(
                        "{a}\t{d}\t{} => {}",
                        src.to_str_lossy(),
                        change.location().to_str_lossy()
                    ),
                    None => println!("{a}\t{d}\t{}", change.location().to_str_lossy()),
                }
            }
            Ok(ControlFlow::Continue(()))
        })?;

        if totals.commits % 10_000 == 0 {
            let secs = start.elapsed().as_secs_f64();
            eprintln!(
                "{} commits in {secs:.1}s ({:.0}/s), {} file changes",
                totals.commits,
                totals.commits as f64 / secs,
                totals.file_changes
            );
        }
    }

    let secs = start.elapsed().as_secs_f64();
    eprintln!("--- walk complete ---");
    eprintln!("repo:                 {repo_path}");
    eprintln!("commits walked:       {}", totals.commits);
    eprintln!("merges skipped:       {}", totals.merges_skipped);
    eprintln!("file changes:         {}", totals.file_changes);
    eprintln!("renames detected:     {}", totals.renames);
    eprintln!("binary/uncounted:     {}", totals.binary_or_uncounted);
    eprintln!("lines +{} -{}", totals.lines_added, totals.lines_removed);
    eprintln!(
        "elapsed:              {secs:.2}s ({:.0} commits/s)",
        totals.commits as f64 / secs
    );
    Ok(())
}
