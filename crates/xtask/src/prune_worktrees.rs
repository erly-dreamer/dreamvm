//! `cargo xtask prune-worktrees`: remove stale agent worktrees.
//!
//! ## Problem
//!
//! Each isolated agent session creates a git worktree under
//! `<main checkout>/.claude/worktrees/agent-*`, and the worktree initializer
//! gives it an on-disk Cargo target at `$HOME/dream-<worktree name>-disk`.
//! Over time these accumulate: 100+ worktrees eat disk, slow
//! `git worktree list`, and confuse anyone trying to understand the live
//! branch graph.
//!
//! ## Strategies
//!
//! ### `merged` (default)
//!
//! A worktree qualifies when
//! `git rev-list --count refs/heads/main..refs/heads/<branch>` is zero: every
//! commit on its branch is reachable from `main`. A failed query keeps
//! the worktree.
//!
//! ### `ttl` (opt-in with `--ttl-days N`)
//!
//! A worktree qualifies when its branch's newest commit (`git log -1
//! --format=%ct`) is at least N days old, merged or not. Its branch is deleted
//! with the worktree, so idle unmerged commits are then reachable only through
//! the object store until Git collects them.
//!
//! ### `both`
//!
//! A worktree qualifies when EITHER strategy selects it.
//!
//! ## Flags
//!
//! - `--dry-run`                   print what would be pruned without acting.
//! - `--ttl-days N`                TTL threshold in days.
//! - `--strategy merged|ttl|both`  select strategy (default: `merged`).
//!
//! ## Safety invariants
//!
//! - Only worktrees directly inside `<main checkout>/.claude/worktrees/` whose
//!   directory name starts with `agent-` are considered; every other
//!   registered worktree is untouched.
//! - The main checkout, a worktree on `main`, and a detached worktree are never
//!   pruned.
//! - The checkout the command runs in (`git rev-parse --show-toplevel`) is
//!   never pruned. If it cannot be determined, nothing is.
//! - A locked worktree, or one with uncommitted changes, untracked or ignored
//!   files, or edits hidden by `--skip-worktree` / `--assume-unchanged` (other
//!   than the initializer's own `.cargo/config.toml`), is kept and the reason
//!   printed. Removal never passes `--force`, so Git
//!   refuses one that became dirty or locked after the check.
//! - A Cargo target is deleted only when the worktree's own
//!   `.cargo/config.toml` sets `[build] target-dir` to exactly
//!   `$HOME/dream-<worktree name>-disk`.
//!
//! ## Output
//!
//! Per-worktree status lines:
//!   `kept   <path>  (2 unmerged commit(s))`
//!   `kept   <path>  (uncommitted changes, untracked files)`
//!   `pruned <path>  (all commits reachable from main; freed ~K MB)`
//!   `skip   <path>  (dry-run; would prune ...)`
//!   `error  <path>  (...)`
//!
//! Final summary: `Pruned N worktrees, freed ~K MB`. Any `error` line makes
//! the command exit non-zero after the remaining worktrees are processed.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const SECS_PER_DAY: u64 = 86_400;

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Entry point for `cargo xtask prune-worktrees`.
pub fn cmd_prune_worktrees(args: &[String]) -> Result<(), String> {
    let opts = parse_args(args)?;
    let cwd = std::env::current_dir().map_err(|e| format!("current directory: {e}"))?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    run(&cwd, home.as_deref(), &opts)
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
    /// Prune a worktree whose branch tip is older than the TTL, merged or not.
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
    /// `Some(reason)` when the worktree is locked; the reason may be empty.
    locked: Option<String>,
}

/// What evaluating one candidate worktree decided, with the reason printed.
enum Verdict {
    Prune(String),
    Keep(String),
}

/// Sweep the worktrees registered in `repo`. `home` locates the Cargo targets
/// the worktree initializer creates; without it no target is deleted.
fn run(repo: &Path, home: Option<&Path>, opts: &PruneOpts) -> Result<(), String> {
    let worktrees = list_worktrees(repo)?;
    // `git worktree list` always lists the main worktree first.
    let main = worktrees
        .first()
        .ok_or("git worktree list returned no worktrees")?;
    let managed_dir = main.path.join(".claude").join("worktrees");
    let current_path = current_worktree_path(repo)?;

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let mut pruned_count = 0usize;
    let mut freed_kb: u64 = 0;
    let mut errors = 0usize;

    for wt in &worktrees {
        let dir_name = wt.path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if wt.path.parent() != Some(managed_dir.as_path()) || !dir_name.starts_with("agent-") {
            continue;
        }
        let Some(branch) = wt.branch.as_deref() else {
            // Detached HEAD: not an agent worktree pattern.
            continue;
        };
        if branch == "main" {
            continue;
        }
        if wt.path == current_path {
            eprintln!("keep   {}  (current worktree)", wt.path.display());
            continue;
        }

        let reason = match evaluate(repo, wt, branch, opts, now_secs) {
            Ok(Verdict::Keep(reason)) => {
                eprintln!("kept   {}  ({reason})", wt.path.display());
                continue;
            }
            Ok(Verdict::Prune(reason)) => reason,
            Err(e) => {
                errors += 1;
                eprintln!("error  {}  ({e}; kept)", wt.path.display());
                continue;
            }
        };

        let cache = home.and_then(|home| owned_cargo_target(&wt.path, dir_name, home));
        let cache_kb = cache.as_deref().map_or(0, du_kb);
        if opts.dry_run {
            eprintln!(
                "skip   {}  (dry-run; would prune branch {branch}: {reason}; cache ~{} MB)",
                wt.path.display(),
                cache_kb / 1024
            );
            pruned_count += 1;
            freed_kb += cache_kb;
            continue;
        }
        match prune_worktree(repo, wt, branch, cache.as_deref(), opts.strategy) {
            Ok(()) => {
                pruned_count += 1;
                freed_kb += cache_kb;
                eprintln!(
                    "pruned {}  ({reason}; freed ~{} MB from cache)",
                    wt.path.display(),
                    cache_kb / 1024
                );
            }
            Err(e) => {
                errors += 1;
                eprintln!("error  {}  ({e})", wt.path.display());
            }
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

    if errors > 0 {
        return Err(format!(
            "{errors} worktree(s) could not be evaluated or pruned; see the `error` lines above"
        ));
    }
    Ok(())
}

/// Decide whether one candidate worktree is pruned.
///
/// Protection comes first: a locked or dirty worktree is kept whatever its
/// age or ancestry, because what it holds is not in any commit.
fn evaluate(
    repo: &Path,
    wt: &WorktreeInfo,
    branch: &str,
    opts: &PruneOpts,
    now_secs: u64,
) -> Result<Verdict, String> {
    if let Some(reason) = &wt.locked {
        return Ok(Verdict::Keep(if reason.is_empty() {
            "locked".to_owned()
        } else {
            format!("locked: {reason}")
        }));
    }
    if let Some(dirt) = uncommitted_state(&wt.path)? {
        return Ok(Verdict::Keep(dirt));
    }

    let ttl_days = opts.ttl_days.unwrap_or(0);
    let merged = || -> Result<Result<String, String>, String> {
        let count = unmerged_commit_count(repo, branch)?;
        Ok(if count == 0 {
            Ok("all commits reachable from main".to_owned())
        } else {
            Err(format!("{count} unmerged commit(s)"))
        })
    };
    let idle = || -> Result<Result<String, String>, String> {
        let age_days = branch_age_secs(repo, branch, now_secs)? / SECS_PER_DAY;
        Ok(if age_days >= ttl_days {
            Ok(format!("idle {age_days} day(s) >= {ttl_days} day(s) TTL"))
        } else {
            Err(format!("idle {age_days} day(s) < {ttl_days} day(s) TTL"))
        })
    };
    let decided = match opts.strategy {
        Strategy::Merged => merged()?,
        Strategy::Ttl => idle()?,
        Strategy::Both => match merged()? {
            Ok(reason) => Ok(reason),
            Err(unmerged) => idle()?.map_err(|young| format!("{unmerged}; {young}")),
        },
    };
    Ok(match decided {
        Ok(reason) => Verdict::Prune(reason),
        Err(reason) => Verdict::Keep(reason),
    })
}

// ---------------------------------------------------------------------------
// Git queries
// ---------------------------------------------------------------------------

/// Run `git -C <dir> <args>` and return its output, or an error naming the
/// command when it cannot be spawned or exits unsuccessfully.
fn git(dir: &Path, args: &[&str]) -> Result<Output, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("git {} failed to spawn: {e}", args.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "git {} exited {}: {}",
            args.join(" "),
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output)
}

/// The comment the worktree initializer writes into the local
/// `.cargo/config.toml` it generates, which is the one hidden edit a managed
/// worktree is expected to carry.
const INITIALIZER_CONFIG_MARKER: &str = "Written by scripts/init-worktree-cargo.sh";

/// `Some(description)` when the worktree holds anything `git worktree remove`
/// would destroy that no commit records, `None` when it holds nothing.
///
/// That is more than `git status` reports by default: ignored files are
/// local content too, and a tracked file marked `--skip-worktree` or
/// `--assume-unchanged` hides its edits from status altogether.
fn uncommitted_state(path: &Path) -> Result<Option<String>, String> {
    let output = git(
        path,
        &[
            "status",
            "--porcelain=v1",
            "--untracked-files=normal",
            "--ignored",
        ],
    )?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut found = Vec::new();
    if stdout
        .lines()
        .any(|line| !line.is_empty() && !line.starts_with("??") && !line.starts_with("!!"))
    {
        found.push("uncommitted changes".to_owned());
    }
    if stdout.lines().any(|line| line.starts_with("??")) {
        found.push("untracked files".to_owned());
    }
    if stdout.lines().any(|line| line.starts_with("!!")) {
        found.push("ignored files".to_owned());
    }
    let hidden = hidden_edits(path)?;
    if !hidden.is_empty() {
        found.push(format!("hidden edits to {}", hidden.join(", ")));
    }
    Ok((!found.is_empty()).then(|| found.join(", ")))
}

/// Tracked files whose index entry hides them from `git status`
/// (skip-worktree or assume-unchanged) and whose content differs from `HEAD`.
/// The initializer's generated `.cargo/config.toml` is exempt.
fn hidden_edits(path: &Path) -> Result<Vec<String>, String> {
    let output = git(path, &["ls-files", "-v", "-z"])?;
    let listing = String::from_utf8_lossy(&output.stdout);
    let mut edited = Vec::new();
    for entry in listing.split('\0') {
        // `S` marks skip-worktree; a lowercase tag marks assume-unchanged.
        let Some((tag, file)) = entry.split_once(' ') else {
            continue;
        };
        if !(tag == "S" || (!tag.is_empty() && tag.chars().all(|c| c.is_ascii_lowercase()))) {
            continue;
        }
        let local = path.join(file);
        if file == ".cargo/config.toml"
            && std::fs::read_to_string(&local)
                .is_ok_and(|text| text.contains(INITIALIZER_CONFIG_MARKER))
        {
            continue;
        }
        let in_head = git(
            path,
            &["rev-parse", "--verify", "--quiet", &format!("HEAD:{file}")],
        );
        let on_disk = git(path, &["hash-object", "--", file]);
        let same =
            matches!((&in_head, &on_disk), (Ok(head), Ok(disk)) if head.stdout == disk.stdout);
        if !same {
            edited.push(file.to_owned());
        }
    }
    Ok(edited)
}

/// Commits reachable from `branch` but not from `main`.
fn unmerged_commit_count(repo: &Path, branch: &str) -> Result<u64, String> {
    // Fully qualified, so a tag or other ref of the same name cannot stand in
    // for either branch.
    let range = format!("refs/heads/main..refs/heads/{branch}");
    let output = git(repo, &["rev-list", "--count", &range, "--"])?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .trim()
        .parse()
        .map_err(|_| format!("git rev-list {range} printed {:?}", stdout.trim()))
}

/// Seconds since the committer time of `branch`'s newest commit.
fn branch_age_secs(repo: &Path, branch: &str, now_secs: u64) -> Result<u64, String> {
    let output = git(
        repo,
        &[
            "log",
            "-1",
            "--format=%ct",
            &format!("refs/heads/{branch}"),
            "--",
        ],
    )?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let commit_ts: u64 = stdout
        .trim()
        .parse()
        .map_err(|_| format!("git log -1 {branch} printed {:?}", stdout.trim()))?;
    Ok(now_secs.saturating_sub(commit_ts))
}

// ---------------------------------------------------------------------------
// Pruning actions
// ---------------------------------------------------------------------------

/// Remove a worktree, then its branch and its owned Cargo target.
///
/// `git worktree remove` runs without `--force`, so Git itself refuses a
/// worktree that is locked or has uncommitted or untracked content. Any
/// failure stops here: the branch and target are left for the developer.
fn prune_worktree(
    repo: &Path,
    wt: &WorktreeInfo,
    branch: &str,
    cache: Option<&Path>,
    strategy: Strategy,
) -> Result<(), String> {
    let path_str = wt.path.to_str().ok_or("worktree path is not valid UTF-8")?;
    git(repo, &["worktree", "remove", path_str]).map_err(|e| {
        format!(
            "{e}; nothing else was removed (if the directory is already gone, \
             `git worktree prune` retires its registration)"
        )
    })?;
    let branch_flag = match strategy {
        Strategy::Merged => "-d",
        Strategy::Ttl | Strategy::Both => "-D",
    };
    git(repo, &["branch", branch_flag, branch])
        .map_err(|e| format!("worktree removed, but deleting branch {branch} failed: {e}"))?;
    if let Some(cache) = cache {
        std::fs::remove_dir_all(cache).map_err(|e| {
            format!(
                "worktree and branch removed, but deleting {}: {e}",
                cache.display()
            )
        })?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse `git worktree list --porcelain` for `repo`.
fn list_worktrees(repo: &Path) -> Result<Vec<WorktreeInfo>, String> {
    let output = git(repo, &["worktree", "list", "--porcelain"])?;
    Ok(parse_worktree_porcelain(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// Parse the porcelain output of `git worktree list --porcelain`.
///
/// Each stanza looks like:
/// ```text
/// worktree /abs/path
/// HEAD <sha>
/// branch refs/heads/<name>
/// [locked [reason]]
/// [prunable gitdir file points to non-existent location]
///
/// ```
/// (blank line terminates each stanza)
pub(crate) fn parse_worktree_porcelain(text: &str) -> Vec<WorktreeInfo> {
    let mut result = Vec::new();
    let mut current: Option<WorktreeInfo> = None;

    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("worktree ") {
            result.extend(current.take());
            current = Some(WorktreeInfo {
                path: PathBuf::from(rest),
                branch: None,
                locked: None,
            });
        } else if line.is_empty() {
            result.extend(current.take());
        } else if let Some(wt) = current.as_mut() {
            if let Some(rest) = line.strip_prefix("branch ") {
                wt.branch = Some(rest.strip_prefix("refs/heads/").unwrap_or(rest).to_owned());
            } else if line == "locked" {
                wt.locked = Some(String::new());
            } else if let Some(reason) = line.strip_prefix("locked ") {
                wt.locked = Some(reason.to_owned());
            }
            // HEAD, detached, and prunable lines are not needed for policy.
        }
    }
    result.extend(current);
    result
}

/// The worktree's Cargo target, when this command may delete it.
///
/// The worktree initializer names the target `$HOME/dream-<worktree name>-disk`
/// and records it in the worktree's local `.cargo/config.toml`. Both must
/// agree: a configured target elsewhere belongs to someone else, and a
/// directory of the conventional name that the worktree does not configure is
/// not provably its own.
fn owned_cargo_target(worktree: &Path, dir_name: &str, home: &Path) -> Option<PathBuf> {
    let expected = home.join(format!("dream-{dir_name}-disk"));
    let config = std::fs::read_to_string(worktree.join(".cargo").join("config.toml")).ok()?;
    let configured = configured_target_dir(&config)?;
    (Path::new(&configured) == expected && expected.is_dir()).then_some(expected)
}

/// The `[build] target-dir` a Cargo config sets, the key the worktree
/// initializer writes. A `target-dir` key in any other table is not Cargo's
/// build target and is ignored.
fn configured_target_dir(config: &str) -> Option<String> {
    let config: toml::Table = config.parse().ok()?;
    config
        .get("build")?
        .get("target-dir")?
        .as_str()
        .map(str::to_owned)
}

/// Estimate disk usage of `path` in kilobytes using `du -sk`.
///
/// Returns 0 on error, a safe undercount that never over-reports freed space.
fn du_kb(path: &Path) -> u64 {
    let output = Command::new("du").arg("-sk").arg(path).output();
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

/// The top level of the checkout the command runs in, as Git reports it.
///
/// Resolved at run time through the same Git that lists the worktrees, so the
/// comparison is between two paths from one authority. A failure stops the
/// sweep: without it the command could not protect its own checkout.
fn current_worktree_path(repo: &Path) -> Result<PathBuf, String> {
    let refuse = |e: String| format!("cannot identify the current checkout, pruning nothing: {e}");
    let output = git(repo, &["rev-parse", "--show-toplevel"]).map_err(refuse)?;
    // Only Git's line ending is removed: a path may itself end in spaces.
    let stdout = String::from_utf8(output.stdout)
        .map_err(|_| refuse("the path is not valid UTF-8".to_owned()))?;
    Ok(PathBuf::from(stdout.strip_suffix('\n').unwrap_or(&stdout)))
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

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
locked agent session still running

";
        let wts = parse_worktree_porcelain(text);
        assert_eq!(wts.len(), 3);

        assert_eq!(wts[0].path, PathBuf::from("/home/dev/projects/dreamvm"));
        assert_eq!(wts[0].branch.as_deref(), Some("main"));
        assert_eq!(wts[0].locked, None);

        assert_eq!(
            wts[1].path,
            PathBuf::from("/home/dev/projects/dreamvm/.claude/worktrees/agent-aabbccdd11223344")
        );
        assert_eq!(
            wts[1].branch.as_deref(),
            Some("worktree-agent-aabbccdd11223344")
        );
        assert_eq!(wts[1].locked.as_deref(), Some(""));

        assert_eq!(
            wts[2].branch.as_deref(),
            Some("worktree-agent-deadbeef00000000")
        );
        assert_eq!(
            wts[2].locked.as_deref(),
            Some("agent session still running")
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
        let wts = parse_worktree_porcelain(text);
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
        let wts = parse_worktree_porcelain(text);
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
    // configured_target_dir
    // -----------------------------------------------------------------------

    #[test]
    fn configured_target_dir_reads_the_build_target() {
        let config =
            "[alias]\nxtask = \"run\"\n\n[build]\ntarget-dir = \"/d/dream-agent-x-disk\"\n";
        assert_eq!(
            configured_target_dir(config).as_deref(),
            Some("/d/dream-agent-x-disk")
        );
        assert_eq!(configured_target_dir("[alias]\nxtask = \"run\"\n"), None);
        assert_eq!(
            configured_target_dir("[env]\ntarget-dir = \"/d/dream-agent-x-disk\"\n"),
            None,
            "only the [build] table names Cargo's target"
        );
    }

    // -----------------------------------------------------------------------
    // run, against a scratch repository
    // -----------------------------------------------------------------------

    fn git_setup(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=prune-test",
                "-c",
                "user.email=prune-test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("spawn git");
        assert!(status.success(), "git {args:?} failed");
    }

    /// A scratch repository on `main` with one managed agent worktree per
    /// name, each on its own branch at `main`'s tip. Like the real checkout,
    /// it tracks an alias-only `.cargo/config.toml`, plus a `.gitignore` for
    /// `*.log` and one ordinary tracked file.
    fn scratch_repo(agents: &[&str]) -> tempfile::TempDir {
        let root = tempfile::tempdir().expect("temp dir");
        let repo = root.path();
        git_setup(repo, &["init", "-q", "-b", "main"]);
        std::fs::create_dir(repo.join(".cargo")).expect("mkdir");
        std::fs::write(repo.join(".cargo/config.toml"), "[alias]\n").expect("write");
        std::fs::write(repo.join(".gitignore"), "*.log\n").expect("write");
        std::fs::write(repo.join("tracked.txt"), "committed\n").expect("write");
        git_setup(
            repo,
            &["add", ".cargo/config.toml", ".gitignore", "tracked.txt"],
        );
        git_setup(repo, &["commit", "-q", "-m", "root"]);
        for agent in agents {
            let path = repo.join(".claude/worktrees").join(agent);
            let path = path.to_str().expect("utf-8 path");
            let branch = format!("worktree-{agent}");
            git_setup(repo, &["worktree", "add", "-q", "-b", &branch, path]);
        }
        root
    }

    /// A merged worktree is removed, while merged worktrees holding
    /// uncommitted work, untracked files, or a lock are kept intact. Their
    /// commits are all reachable from main, so only the cleanliness and lock
    /// checks keep that work from being discarded.
    #[test]
    fn merged_cleanup_keeps_dirty_untracked_and_locked_worktrees() {
        let root = scratch_repo(&[
            "agent-clean",
            "agent-untracked",
            "agent-modified",
            "agent-locked",
        ]);
        let repo = root.path();
        let managed = repo.join(".claude/worktrees");
        std::fs::write(managed.join("agent-untracked/notes.txt"), "unsaved").expect("write");
        std::fs::write(managed.join("agent-modified/staged.txt"), "staged").expect("write");
        git_setup(&managed.join("agent-modified"), &["add", "staged.txt"]);
        let locked = managed.join("agent-locked");
        git_setup(
            repo,
            &["worktree", "lock", locked.to_str().expect("utf-8 path")],
        );

        let opts = parse_args(&[]).expect("defaults");
        run(repo, None, &opts).expect("a sweep that keeps protected worktrees succeeds");

        assert!(
            !managed.join("agent-clean").exists(),
            "clean worktree pruned"
        );
        assert!(
            managed.join("agent-untracked/notes.txt").exists(),
            "an untracked file must survive"
        );
        assert!(
            managed.join("agent-modified/staged.txt").exists(),
            "a staged change must survive"
        );
        assert!(locked.exists(), "a locked worktree must survive");
        let listed = list_worktrees(repo).expect("list");
        assert_eq!(listed.len(), 4, "main plus three kept worktrees");
        assert!(
            listed.iter().any(|wt| wt.locked.is_some()),
            "the lock must be preserved"
        );
    }

    /// A worktree with a commit missing from main is kept, even when a tag of
    /// the branch's name points at main, and a worktree outside the managed
    /// directory is never considered even when merged.
    #[test]
    fn merged_cleanup_keeps_unmerged_and_unmanaged_worktrees() {
        let root = scratch_repo(&["agent-ahead"]);
        let repo = root.path();
        let ahead = repo.join(".claude/worktrees/agent-ahead");
        git_setup(&ahead, &["commit", "-q", "--allow-empty", "-m", "work"]);
        git_setup(repo, &["tag", "worktree-agent-ahead", "main"]);
        let outside = repo.join("elsewhere/agent-outside");
        git_setup(
            repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "worktree-agent-outside",
                outside.to_str().expect("utf-8 path"),
            ],
        );

        let opts = parse_args(&[]).expect("defaults");
        run(repo, None, &opts).expect("sweep");

        assert!(ahead.exists(), "an unmerged worktree must survive");
        assert!(outside.exists(), "an unmanaged worktree must survive");
    }

    /// Pruning deletes the Cargo target a worktree configures under
    /// `[build] target-dir` at the initializer's path, and leaves a directory
    /// of that name alone when the worktree's config only mentions it under
    /// another table.
    #[test]
    fn merged_cleanup_deletes_only_the_configured_build_target() {
        let root = scratch_repo(&["agent-built", "agent-envkey"]);
        let repo = root.path();
        let home = tempfile::tempdir().expect("temp home");
        let managed = repo.join(".claude/worktrees");
        for (agent, table) in [("agent-built", "build"), ("agent-envkey", "env")] {
            let target = home.path().join(format!("dream-{agent}-disk"));
            std::fs::create_dir(&target).expect("mkdir target");
            std::fs::write(target.join("artifact"), "built").expect("write");
            let worktree = managed.join(agent);
            std::fs::write(
                worktree.join(".cargo/config.toml"),
                format!(
                    "[alias]\n\n[{table}]\n# {INITIALIZER_CONFIG_MARKER}\n\
                     target-dir = \"{}\"\n",
                    target.display()
                ),
            )
            .expect("write config");
            git_setup(
                &worktree,
                &["update-index", "--skip-worktree", ".cargo/config.toml"],
            );
        }

        let opts = parse_args(&[]).expect("defaults");
        run(repo, Some(home.path()), &opts).expect("sweep");

        assert!(!managed.join("agent-built").exists(), "worktree pruned");
        assert!(!managed.join("agent-envkey").exists(), "worktree pruned");
        assert!(
            !home.path().join("dream-agent-built-disk").exists(),
            "the configured build target is reclaimed"
        );
        assert!(
            home.path()
                .join("dream-agent-envkey-disk/artifact")
                .exists(),
            "a target-dir outside [build] does not grant ownership"
        );
    }

    /// Ignored files and edits hidden by `--skip-worktree` are local work
    /// that `git status` does not report by default, and that a plain
    /// `git worktree remove` would still delete. Both keep the worktree.
    #[test]
    fn merged_cleanup_keeps_ignored_files_and_hidden_edits() {
        let root = scratch_repo(&["agent-ignored", "agent-hidden"]);
        let repo = root.path();
        let managed = repo.join(".claude/worktrees");
        std::fs::write(managed.join("agent-ignored/session.log"), "notes").expect("write");
        let hidden = managed.join("agent-hidden");
        std::fs::write(hidden.join("tracked.txt"), "edited\n").expect("write");
        git_setup(&hidden, &["update-index", "--skip-worktree", "tracked.txt"]);

        let opts = parse_args(&[]).expect("defaults");
        run(repo, None, &opts).expect("sweep");

        assert!(
            managed.join("agent-ignored/session.log").exists(),
            "an ignored file must survive"
        );
        assert_eq!(
            std::fs::read_to_string(hidden.join("tracked.txt")).expect("read"),
            "edited\n",
            "a skip-worktree edit must survive"
        );
    }
}
