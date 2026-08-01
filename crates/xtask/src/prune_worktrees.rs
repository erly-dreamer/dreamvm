//! `cargo xtask prune-worktrees` -- remove stale agent worktrees.
//!
//! ## Problem
//!
//! Each agent session creates a git worktree under `.claude/worktrees/agent-*`
//! and a Cargo build cache under `/tmp/dream-wt-agent-*`.  Over time these
//! accumulate -- 100+ worktrees eat disk, slow `git worktree list`, and
//! confuse anyone trying to understand the live branch graph.
//!
//! ## Strategies
//!
//! ### `merged` (default)
//!
//! For each worktree branch `worktree-agent-<id>`, count commits reachable from
//! the branch tip that are NOT reachable from `main` using
//! `git rev-list main..worktree-agent-<id>`.  If the count is zero every commit
//! was cherry-picked into main and the worktree is safe to delete.
//!
//! False-negative-safe: a worktree with any unaccounted-for commit is kept.
//!
//! ### `ttl` (opt-in with `--ttl-days N`)
//!
//! Prune worktrees whose branch has no commit younger than N days (using
//! `git log -1 --format=%ct` on the branch; falls back to the worktree
//! directory mtime).
//!
//! ### `both`
//!
//! Apply both strategies; prune if EITHER condition is satisfied.
//!
//! ## Flags
//!
//! - `--dry-run`              print what would be pruned without acting.
//! - `--ttl-days N`           enable TTL strategy with N-day threshold.
//! - `--strategy merged|ttl|both`  select strategy (default: `merged`).
//! - `--keep-current`         accepted no-op: the current worktree is ALWAYS
//!   skipped (see safety invariants). The flag is retained so existing recipes
//!   keep working.
//!
//! ## Safety invariants
//!
//! - The main checkout (`HEAD` or a worktree whose branch is `main`) is never
//!   pruned.
//! - The currently active worktree (the `$CARGO_MANIFEST_DIR`-derived path) is
//!   ALWAYS skipped, regardless of any flag. The command must never delete the
//!   checkout it is executing from.
//! - Only worktrees whose directory name matches `agent-*` are considered; user-
//!   created worktrees with custom names are untouched.
//!
//! ## Output
//!
//! Per-worktree status lines:
//!   `kept   <path>  (2 unmerged commits)`
//!   `pruned <path>  (all cherry-picked)`
//!   `skip   <path>  (dry-run)`
//!
//! Final summary: `Pruned N worktrees, freed ~K MB`

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Entry point for `cargo xtask prune-worktrees`.
pub fn cmd_prune_worktrees(args: &[String]) -> Result<(), String> {
    let opts = parse_args(args)?;
    run(&opts)
}

// ---------------------------------------------------------------------------
// CLI options
// ---------------------------------------------------------------------------

/// Which worktrees a prune run considers stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// Prune a worktree whose branch has no commits missing from `main`. The
    /// default: nothing unmerged is ever removed.
    Merged,
    /// Prune a worktree whose branch tip (or, failing that, whose directory
    /// mtime) is older than `ttl_days`, merged or not.
    Ttl,
    /// Prune a worktree that either strategy selects.
    Both,
}

/// Parsed `cargo xtask prune-worktrees` arguments.
#[derive(Debug)]
pub struct PruneOpts {
    /// Report what would be pruned without removing anything.
    pub dry_run: bool,
    /// How a worktree qualifies as stale.
    pub strategy: Strategy,
    /// Idle-days threshold for [`Strategy::Ttl`] and [`Strategy::Both`].
    pub ttl_days: Option<u64>,
}

fn parse_args(args: &[String]) -> Result<PruneOpts, String> {
    let mut dry_run = false;
    let mut strategy = Strategy::Merged;
    let mut ttl_days: Option<u64> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dry-run" => {
                dry_run = true;
            }
            // Accepted no-op: the current worktree is ALWAYS skipped (see
            // `is_current_worktree` / `run`). The flag is still recognised so
            // existing `just prune-worktrees` recipes keep working unchanged.
            "--keep-current" => {}
            "--strategy" => {
                i += 1;
                let val = args.get(i).ok_or("--strategy requires a value")?;
                strategy = match val.as_str() {
                    "merged" => Strategy::Merged,
                    "ttl" => Strategy::Ttl,
                    "both" => Strategy::Both,
                    other => {
                        return Err(format!(
                            "unknown strategy `{other}`; valid values: merged, ttl, both"
                        ));
                    }
                };
            }
            "--ttl-days" => {
                i += 1;
                let val = args.get(i).ok_or("--ttl-days requires a value")?;
                let days: u64 = val
                    .parse()
                    .map_err(|_| format!("--ttl-days: `{val}` is not a positive integer"))?;
                ttl_days = Some(days);
            }
            other => {
                return Err(format!(
                    "unknown flag `{other}`; see `cargo xtask prune-worktrees --help`"
                ));
            }
        }
        i += 1;
    }

    // Validate: `ttl` strategy requires --ttl-days.
    if (strategy == Strategy::Ttl || strategy == Strategy::Both) && ttl_days.is_none() {
        return Err(
            "--strategy ttl|both requires --ttl-days N (the TTL threshold in days)".to_string(),
        );
    }

    Ok(PruneOpts {
        dry_run,
        strategy,
        ttl_days,
    })
}

// ---------------------------------------------------------------------------
// Core logic
// ---------------------------------------------------------------------------

/// A single worktree record parsed from `git worktree list --porcelain`.
#[derive(Debug)]
pub(crate) struct WorktreeInfo {
    path: PathBuf,
    branch: Option<String>, // None for detached HEAD
}

fn run(opts: &PruneOpts) -> Result<(), String> {
    let worktrees = list_agent_worktrees()?;

    // Determine which path to protect (the caller's own worktree).
    let current_path = current_worktree_path();

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let mut pruned_count = 0usize;
    let mut freed_kb: u64 = 0;

    for wt in &worktrees {
        let dir_name = wt.path.file_name().and_then(|n| n.to_str()).unwrap_or("");

        // Only touch agent-* worktrees.
        if !dir_name.starts_with("agent-") {
            continue;
        }

        // Never prune main checkout (branch == "main" or path == repo root).
        if let Some(ref br) = wt.branch {
            if br == "main" {
                continue;
            }
        } else {
            // Detached HEAD -- skip (not an agent worktree pattern).
            continue;
        }

        // Protect the caller's own worktree. This guard is UNCONDITIONAL:
        // deleting the worktree the command is running from would yank the
        // ground out from under the running process (and its build cache),
        // which the safety-invariants docs promise never happens. `--keep-current`
        // is therefore redundant for self-protection; it is retained only as an
        // accepted no-op flag so existing `just` recipes and muscle memory keep
        // working.
        if is_current_worktree(&wt.path, current_path.as_deref()) {
            eprintln!("keep   {}  (current worktree)", wt.path.display());
            continue;
        }

        let branch = wt.branch.as_deref().unwrap_or("");
        let unmerged_count = match opts.strategy {
            Strategy::Merged => Some(unmerged_commit_count(branch)?),
            Strategy::Ttl | Strategy::Both => None,
        };

        // Evaluate against the chosen strategy.
        let should_prune = match opts.strategy {
            Strategy::Merged => unmerged_count == Some(0),
            Strategy::Ttl => {
                is_older_than_ttl(branch, &wt.path, now_secs, opts.ttl_days.unwrap_or(0))?
            }
            Strategy::Both => {
                is_fully_merged(branch, &wt.path)?
                    || is_older_than_ttl(branch, &wt.path, now_secs, opts.ttl_days.unwrap_or(0))?
            }
        };

        if should_prune {
            // Estimate size from /tmp build cache before removing anything.
            let tmp_cache = tmp_cache_path(dir_name);
            let cache_kb = if tmp_cache.exists() {
                du_kb(&tmp_cache)
            } else {
                0
            };

            if opts.dry_run {
                let branch = wt.branch.as_deref().unwrap_or("?");
                eprintln!(
                    "skip   {}  (dry-run; would prune branch {}; cache ~{} MB)",
                    wt.path.display(),
                    branch,
                    cache_kb / 1024
                );
                pruned_count += 1;
                freed_kb += cache_kb;
            } else {
                match prune_worktree(wt, &tmp_cache) {
                    Ok(()) => {
                        pruned_count += 1;
                        freed_kb += cache_kb;
                        eprintln!(
                            "pruned {}  (all cherry-picked; freed ~{} MB from cache)",
                            wt.path.display(),
                            cache_kb / 1024
                        );
                    }
                    Err(e) => {
                        eprintln!("error  {}  ({})", wt.path.display(), e);
                    }
                }
            }
        } else {
            // Report why we kept it.
            let reason = kept_reason(opts, &wt.path, unmerged_count)?;
            eprintln!("kept   {}  ({})", wt.path.display(), reason);
        }
    }

    if opts.dry_run {
        eprintln!(
            "\nDry run: {} worktrees would be pruned, ~{} MB freed",
            pruned_count,
            freed_kb / 1024
        );
    } else {
        eprintln!(
            "\nPruned {} worktrees, freed ~{} MB",
            pruned_count,
            freed_kb / 1024
        );
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Strategy implementations
// ---------------------------------------------------------------------------

/// Return true if the worktree branch has zero commits not reachable from main.
///
/// Uses `git rev-list main..<branch>` -- efficient: exits after the first
/// unique commit is found (the output length check is fast).
///
/// "main" is the baseline.  If the branch ref does not exist (e.g. already
/// deleted), treats it as fully merged (safe to clean up the worktree dir).
pub fn is_fully_merged(branch: &str, _worktree_path: &Path) -> Result<bool, String> {
    unmerged_commit_count(branch).map(|count| count == 0)
}

fn unmerged_commit_count(branch: &str) -> Result<u64, String> {
    if branch.is_empty() {
        return Ok(1);
    }

    let output = Command::new("git")
        .args(["rev-list", "--count", &format!("main..{branch}")])
        .output()
        .map_err(|e| format!("git rev-list failed: {e}"))?;

    if !output.status.success() {
        // Branch may not exist -- treat as merged (the worktree dir is orphaned).
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("unknown revision") || stderr.contains("not a valid") {
            return Ok(0);
        }
        return Err(format!(
            "git rev-list main..{branch} failed: {}",
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.trim().parse().unwrap_or(1))
}

/// Return true if the branch's most recent commit is older than `ttl_days`.
///
/// Uses `git log -1 --format=%ct <branch>` to get the committer timestamp.
/// Falls back to the worktree directory mtime if the git command fails.
pub fn is_older_than_ttl(
    branch: &str,
    worktree_path: &Path,
    now_secs: u64,
    ttl_days: u64,
) -> Result<bool, String> {
    let threshold_secs = ttl_days * 86_400;

    // Try git log first.
    let output = Command::new("git")
        .args(["log", "-1", "--format=%ct", branch])
        .output()
        .map_err(|e| format!("git log failed: {e}"))?;

    let commit_ts: Option<u64> = if output.status.success() {
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    } else {
        None
    };

    let ts = if let Some(t) = commit_ts {
        t
    } else {
        // Fall back to directory mtime.
        worktree_path
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(now_secs) // if unknown, assume fresh (safe)
    };

    let age_secs = now_secs.saturating_sub(ts);
    Ok(age_secs >= threshold_secs)
}

// ---------------------------------------------------------------------------
// Pruning actions
// ---------------------------------------------------------------------------

/// Remove a worktree: unlock, remove, delete branch, clear /tmp cache.
fn prune_worktree(wt: &WorktreeInfo, tmp_cache: &Path) -> Result<(), String> {
    let path_str = wt.path.to_str().ok_or("worktree path is not valid UTF-8")?;

    // `git worktree unlock` -- ignore errors (not all worktrees are locked).
    let _ = Command::new("git")
        .args(["worktree", "unlock", path_str])
        .status();

    // `git worktree remove --force` -- this deletes the directory.
    let remove_status = Command::new("git")
        .args(["worktree", "remove", "--force", path_str])
        .status()
        .map_err(|e| format!("git worktree remove failed to spawn: {e}"))?;

    if !remove_status.success() {
        // If the directory is already gone, git remove still removes the admin
        // entry.  Only fail hard on a real error.
        let path_exists = wt.path.exists();
        if path_exists {
            return Err(format!(
                "git worktree remove --force exited {}",
                remove_status.code().unwrap_or(-1)
            ));
        }
    }

    // Delete the branch.
    if let Some(ref branch) = wt.branch {
        let branch_status = Command::new("git")
            .args(["branch", "-D", branch])
            .status()
            .map_err(|e| format!("git branch -D failed to spawn: {e}"))?;
        if !branch_status.success() {
            // Non-fatal: the branch might already be gone.
            eprintln!(
                "  warn: git branch -D {branch} exited {}",
                branch_status.code().unwrap_or(-1)
            );
        }
    }

    // Remove the /tmp build cache.
    if tmp_cache.exists() {
        std::fs::remove_dir_all(tmp_cache)
            .map_err(|e| format!("rm -rf {}: {e}", tmp_cache.display()))?;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse `git worktree list --porcelain` and return all entries.
fn list_agent_worktrees() -> Result<Vec<WorktreeInfo>, String> {
    let output = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .output()
        .map_err(|e| format!("git worktree list failed: {e}"))?;

    if !output.status.success() {
        return Err(format!(
            "git worktree list exited {}",
            output.status.code().unwrap_or(-1)
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_worktree_porcelain(&stdout)
}

/// Parse the porcelain output of `git worktree list --porcelain`.
///
/// Each stanza looks like:
/// ```
/// worktree /abs/path
/// HEAD <sha>
/// branch refs/heads/<name>
/// [locked [reason]]
/// [prunable gitdir file points to non-existent location]
///
/// ```
/// (blank line terminates each stanza)
pub(crate) fn parse_worktree_porcelain(text: &str) -> Result<Vec<WorktreeInfo>, String> {
    let mut result = Vec::new();
    let mut path: Option<PathBuf> = None;
    let mut branch: Option<String> = None;

    for line in text.lines() {
        if line.is_empty() {
            // End of stanza -- commit what we have.
            if let Some(p) = path.take() {
                result.push(WorktreeInfo {
                    path: p,
                    branch: branch.take(),
                });
            }
            branch = None;
            continue;
        }

        if let Some(rest) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(rest));
        } else if let Some(rest) = line.strip_prefix("branch ") {
            // `refs/heads/<name>` or `refs/heads/main`.
            let name = rest.strip_prefix("refs/heads/").unwrap_or(rest).to_string();
            branch = Some(name);
        }
        // HEAD, locked, prunable lines are ignored -- not needed for policy.
    }
    // Handle final stanza if not terminated by a blank line.
    if let Some(p) = path {
        result.push(WorktreeInfo { path: p, branch });
    }

    Ok(result)
}

/// Return the path to the /tmp Cargo build cache for a worktree dirname.
///
/// Convention: `/tmp/dream-wt-<dirname>` where `dirname` is the worktree
/// directory name (e.g. `agent-aa78492ef03408bd7`).
fn tmp_cache_path(dir_name: &str) -> PathBuf {
    PathBuf::from(format!("/tmp/dream-wt-{dir_name}"))
}

/// Estimate disk usage of `path` in kilobytes using `du -sk`.
///
/// Returns 0 on error (safe undercount -- we never over-report freed space).
fn du_kb(path: &Path) -> u64 {
    let output = Command::new("du")
        .args(["-sk", path.to_str().unwrap_or(".")])
        .output();
    match output {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            stdout
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0)
        }
        _ => 0,
    }
}

/// Return true if `candidate` is the worktree the command is running from.
///
/// `current` is the caller's own worktree path (typically from
/// `current_worktree_path`); `None` means it could not be determined, in which
/// case nothing is treated as the current worktree. This is the unconditional
/// self-protection predicate -- it does not consult `--keep-current`.
fn is_current_worktree(candidate: &Path, current: Option<&Path>) -> bool {
    matches!(current, Some(cur) if candidate == cur)
}

/// Infer the current worktree path from the `CARGO_MANIFEST_DIR` env var set
/// at compile time.  At runtime the worktree is the grandparent of the crate
/// manifest (`.../worktrees/agent-X/crates/xtask/`).
fn current_worktree_path() -> Option<PathBuf> {
    // CARGO_MANIFEST_DIR is set to the xtask crate directory at compile time.
    // Walk up two levels to reach the worktree root.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.ancestors().nth(2).map(|p| p.to_path_buf())
}

/// Build a human-readable reason string for a worktree that was kept.
fn kept_reason(
    opts: &PruneOpts,
    path: &Path,
    unmerged_count: Option<u64>,
) -> Result<String, String> {
    match opts.strategy {
        Strategy::Merged => {
            let count = unmerged_count
                .ok_or("merged strategy kept reason requires the cached commit count")?;
            Ok(format!("{count} unmerged commit(s)"))
        }
        Strategy::Ttl => {
            let mtime = path
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let age_days = now.saturating_sub(mtime) / 86_400;
            Ok(format!(
                "age {} day(s) < {} day(s) TTL",
                age_days,
                opts.ttl_days.unwrap_or(0)
            ))
        }
        Strategy::Both => Ok("neither fully merged nor past TTL".to_string()),
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    // -----------------------------------------------------------------------
    // parse_worktree_porcelain
    // -----------------------------------------------------------------------

    /// Typical three-stanza output (main + two agent worktrees, one locked).
    #[test]
    fn parse_porcelain_three_stanzas() {
        let text = "\
worktree /home/dev/projects/dreamvm
HEAD 9b8c5ed3
branch refs/heads/main

worktree /home/dev/projects/dreamvm/.claude/worktrees/agent-aabbccdd11223344
HEAD 7d80cd11
branch refs/heads/worktree-agent-aabbccdd11223344
locked

worktree /home/dev/projects/dreamvm/.claude/worktrees/agent-deadbeef00000000
HEAD deadbeef
branch refs/heads/worktree-agent-deadbeef00000000

";
        let wts = parse_worktree_porcelain(text).expect("parse ok");
        assert_eq!(wts.len(), 3);

        assert_eq!(wts[0].path, PathBuf::from("/home/dev/projects/dreamvm"));
        assert_eq!(wts[0].branch.as_deref(), Some("main"));

        assert_eq!(
            wts[1].path,
            PathBuf::from("/home/dev/projects/dreamvm/.claude/worktrees/agent-aabbccdd11223344")
        );
        assert_eq!(
            wts[1].branch.as_deref(),
            Some("worktree-agent-aabbccdd11223344")
        );

        assert_eq!(
            wts[2].branch.as_deref(),
            Some("worktree-agent-deadbeef00000000")
        );
    }

    /// Detached HEAD is represented as None branch.
    #[test]
    fn parse_porcelain_detached_head() {
        let text = "\
worktree /tmp/test
HEAD cafebabe
detached

";
        let wts = parse_worktree_porcelain(text).expect("parse ok");
        assert_eq!(wts.len(), 1);
        assert!(
            wts[0].branch.is_none(),
            "detached HEAD should produce None branch"
        );
    }

    /// A single stanza not terminated by a trailing blank line is still parsed.
    #[test]
    fn parse_porcelain_no_trailing_newline() {
        let text = "worktree /tmp/x\nHEAD aabbccdd\nbranch refs/heads/feature\n";
        let wts = parse_worktree_porcelain(text).expect("parse ok");
        assert_eq!(wts.len(), 1);
        assert_eq!(wts[0].branch.as_deref(), Some("feature"));
    }

    // -----------------------------------------------------------------------
    // parse_args
    // -----------------------------------------------------------------------

    /// Default options: merged strategy, no dry-run, no TTL.
    #[test]
    fn parse_args_defaults() {
        let opts = parse_args(&[]).expect("empty args ok");
        assert!(!opts.dry_run);
        assert_eq!(opts.strategy, Strategy::Merged);
        assert!(opts.ttl_days.is_none());
    }

    /// `--keep-current` is accepted as a recognised no-op flag (it does not
    /// error), and can be combined with `--dry-run`. The current-worktree skip
    /// is now unconditional, so the flag has no struct field to assert -- only
    /// that parsing succeeds.
    #[test]
    fn parse_args_dry_run_and_keep_current() {
        let args: Vec<String> = ["--dry-run", "--keep-current"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let opts = parse_args(&args).expect("--keep-current must remain accepted");
        assert!(opts.dry_run);
    }

    #[test]
    fn parse_args_ttl_strategy() {
        let args: Vec<String> = ["--strategy", "ttl", "--ttl-days", "30"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let opts = parse_args(&args).expect("parse ok");
        assert_eq!(opts.strategy, Strategy::Ttl);
        assert_eq!(opts.ttl_days, Some(30));
    }

    #[test]
    fn parse_args_ttl_without_days_is_error() {
        let args: Vec<String> = ["--strategy", "ttl"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let result = parse_args(&args);
        assert!(
            result.is_err(),
            "ttl strategy without --ttl-days should fail"
        );
    }

    #[test]
    fn parse_args_unknown_flag_is_error() {
        let args: Vec<String> = ["--frobulate"].iter().map(|s| s.to_string()).collect();
        let result = parse_args(&args);
        assert!(result.is_err());
    }

    // -----------------------------------------------------------------------
    // is_older_than_ttl (logic only -- no git subprocess)
    // -----------------------------------------------------------------------

    /// When the worktree directory mtime is fresh, TTL prune should not trigger.
    ///
    /// We can't easily test the git-log path without a real repo, but we can
    /// test the fallback: if the git log call fails the function falls back to
    /// the directory mtime.  Since we can not set directory mtimes portably in
    /// a unit test, we test the pure arithmetic instead.
    #[test]
    fn ttl_threshold_arithmetic() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        // An age of 0 is less than any TTL.
        let age_secs: u64 = 0;
        let ttl_secs: u64 = 7 * 86_400; // 7 days
        assert!(age_secs < ttl_secs, "fresh worktree should not exceed TTL");

        // An age of 31 days exceeds a 30-day TTL.
        let old_ts = now.saturating_sub(31 * 86_400);
        let age_secs = now.saturating_sub(old_ts);
        let ttl_secs: u64 = 30 * 86_400;
        assert!(
            age_secs >= ttl_secs,
            "31-day old worktree should exceed 30d TTL"
        );
    }

    // -----------------------------------------------------------------------
    // is_current_worktree -- unconditional self-protection
    // -----------------------------------------------------------------------

    /// The worktree the command runs from is protected even when
    /// `--keep-current` is NOT passed. This is the regression guard for the
    /// safety bug where `prune-worktrees` (without the flag) could delete its
    /// own checkout.
    #[test]
    fn current_worktree_is_protected_without_keep_current_flag() {
        // Default args do NOT pass --keep-current; protection must still apply.
        parse_args(&[]).expect("empty args ok");

        let here = PathBuf::from("/home/dev/projects/dreamvm/.claude/worktrees/agent-self");
        let other = PathBuf::from("/home/dev/projects/dreamvm/.claude/worktrees/agent-other");

        // The current worktree is skipped regardless of the (unset) flag.
        assert!(
            is_current_worktree(&here, Some(&here)),
            "the running worktree must be recognised as current"
        );
        // A different worktree is not protected by this predicate.
        assert!(
            !is_current_worktree(&other, Some(&here)),
            "a sibling worktree is not the current one"
        );
    }

    /// When the current worktree path cannot be determined, the predicate
    /// protects nothing (no false-positive skips).
    #[test]
    fn unknown_current_worktree_protects_nothing() {
        let some = PathBuf::from("/home/dev/projects/dreamvm/.claude/worktrees/agent-x");
        assert!(!is_current_worktree(&some, None));
    }

    // -----------------------------------------------------------------------
    // tmp_cache_path
    // -----------------------------------------------------------------------

    #[test]
    fn tmp_cache_path_convention() {
        let p = tmp_cache_path("agent-aabbccdd11223344");
        assert_eq!(p, PathBuf::from("/tmp/dream-wt-agent-aabbccdd11223344"));
    }

    // -----------------------------------------------------------------------
    // is_fully_merged -- live integration test (skipped in unit context)
    // -----------------------------------------------------------------------

    /// Smoke-test against the live repo: the main branch itself has zero
    /// commits not reachable from main (trivially true).
    ///
    /// This test spawns `git rev-list` so it only runs when a git repo is
    /// available at the working directory.  In isolated unit-test environments
    /// without git, it will return an error and we skip gracefully.
    #[test]
    fn is_fully_merged_main_is_trivially_merged() {
        // Use "main" as both sides -- should produce count = 0.
        match is_fully_merged("main", Path::new(".")) {
            Ok(merged) => {
                assert!(merged, "main..main should have 0 unique commits");
            }
            Err(e) => {
                // No git available in this environment -- acceptable.
                eprintln!("skipping live git test: {e}");
            }
        }
    }

    #[test]
    fn merged_kept_reason_uses_cached_unmerged_count() {
        let opts = PruneOpts {
            dry_run: true,
            strategy: Strategy::Merged,
            ttl_days: None,
        };

        assert_eq!(
            kept_reason(&opts, Path::new("."), Some(7)).expect("cached count is present"),
            "7 unmerged commit(s)"
        );
    }
}
