//! `dreamvm debug bisect`: automated git revision binary search against a fixed `.sim.cbor`
//! deterministic simulation scenario and seed using an isolated temporary git worktree.
//!
//! Because scheduling decisions, network delays, and RNG draws are locked to `master_seed`,
//! `dreamvm debug bisect` classifies each candidate commit deterministically from the probe's exit
//! status (`0` = good, `125` = skip on build/compile errors, `126` = scenario input surface
//! diverged, other non-zero = bad). Output text never changes a verdict. The range must be linear.
//!
//! With the built-in probe, only the worktree varies across the search: each
//! candidate's sources are compiled by the running executable's own `erlc` and
//! replayed on the running executable's `SimReplayEngine`, so the compiler and
//! the replay engine stay fixed while the checked-out source and bytecode
//! change per revision. A `--command` probe runs instead of the built-in
//! compilation and replay, and its shell command alone decides each verdict.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use clap::Args;
use dreamvm_core_exec::sim_replay::{ReplayScenarioConfig, SimReplayEngine};
use dreamvm_host_runtime::logging::sim_reproducer::{
    SimCounterexampleArtifact, read_sim_reproducer,
};
use serde_json::{Value, json};

use crate::test_sim_cmd::collect_beam_blobs;

/// Arguments for `debug bisect`.
#[derive(Args, Debug)]
pub(crate) struct BisectArgs {
    /// Path to the `.sim.cbor` deterministic counterexample scenario.
    #[arg(long, value_name = "SCENARIO")]
    pub scenario: PathBuf,
    /// Known-good git commit or ref where the invariant passes.
    #[arg(long, value_name = "REV")]
    pub good: String,
    /// Known-bad git commit or ref where the scenario fails.
    #[arg(long, value_name = "REV")]
    pub bad: String,
    /// Target git repository directory (defaults to current directory).
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,
    /// Optional shell probe command executed in the isolated worktree. Its exit status is the
    /// verdict (`0`=good, `125`=skip, `126`=surface diverged, other non-zero=bad). Receives `DREAMVM_BISECT_SCENARIO`,
    /// `DREAMVM_BISECT_COMMIT`, `DREAMVM_BISECT_SEED`, and `DREAMVM_BISECT_WORKTREE`.
    #[arg(long, value_name = "CMD")]
    pub command: Option<String>,
    /// Optional `.beam` file or directory paths (relative to the worktree if relative) for built-in replay.
    #[arg(long = "pa", value_name = "PATH")]
    pub pa: Vec<PathBuf>,
    /// Emit structured JSON output on stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProbeVerdict {
    Good,
    Bad(String),
    Skip(String),
    SurfaceDiverged(String),
}

/// A detached git worktree in a temporary directory. The directory is owned by `_dir` from
/// before `git worktree add` runs, so every exit path removes it.
struct TempGitWorktree {
    repo_root: PathBuf,
    worktree_dir: PathBuf,
    _dir: tempfile::TempDir,
}

impl TempGitWorktree {
    fn create(repo_root: &Path, initial_commit: &str) -> Result<Self, String> {
        let dir = tempfile::Builder::new()
            .prefix("dreamvm-bisect-wt-")
            .tempdir()
            .map_err(|e| format!("failed creating temp dir: {e}"))?;
        // `git worktree add` accepts an existing empty directory. The guard exists before the
        // command runs, so a failure after git registered the worktree (for example a failing
        // `post-checkout` hook) still unregisters it when the guard drops.
        let wt = Self {
            repo_root: repo_root.to_path_buf(),
            worktree_dir: dir.path().to_path_buf(),
            _dir: dir,
        };
        let out = Command::new("git")
            .current_dir(repo_root)
            .args(["worktree", "add", "--detach"])
            .arg(&wt.worktree_dir)
            .arg(initial_commit)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("failed spawning git worktree add (is git installed?): {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git worktree add failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(wt)
    }

    fn checkout(&self, commit: &str) -> Result<(), String> {
        let out = Command::new("git")
            .current_dir(&self.worktree_dir)
            .args(["checkout", "--force", "--detach", commit])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("git checkout failed: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git checkout {commit} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        // Remove untracked and ignored files, including nested repositories (the second `-f`), so
        // no output of an earlier revision survives. This runs only inside the temporary
        // worktree, never in the user's checkout.
        let out = Command::new("git")
            .current_dir(&self.worktree_dir)
            .args(["clean", "-ffdx"])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("git clean failed to start: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git clean after checkout of {commit} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(())
    }
}

impl Drop for TempGitWorktree {
    fn drop(&mut self) {
        let _ = Command::new("git")
            .current_dir(&self.repo_root)
            .args(["worktree", "remove", "--force"])
            .arg(&self.worktree_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn git_rev_parse(repo: &Path, rev: &str) -> Result<String, String> {
    let out = Command::new("git")
        .current_dir(repo)
        .args(["rev-parse", "--verify", &format!("{rev}^{{commit}}")])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed running git rev-parse: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "unknown git revision {rev:?}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn git_commit_line(repo: &Path, good_sha: &str, bad_sha: &str) -> Result<Vec<String>, String> {
    let range = format!("{good_sha}..{bad_sha}");
    let out = Command::new("git")
        .current_dir(repo)
        .args([
            "rev-list",
            "--reverse",
            "--topo-order",
            "--ancestry-path",
            &range,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed running git rev-list: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git rev-list {range} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let merges = Command::new("git")
        .current_dir(repo)
        .args(["rev-list", "--min-parents=2", "--ancestry-path", &range])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed running git rev-list: {e}"))?;
    if let Some(merge) = String::from_utf8_lossy(&merges.stdout).lines().next() {
        return Err(format!(
            "{range} contains the merge commit {merge}; bisect needs a linear history. \
             Choose --good and --bad on a single branch without merges between them"
        ));
    }
    let mut commits = vec![good_sha.to_owned()];
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            commits.push(trimmed.to_owned());
        }
    }
    if commits.len() < 2 {
        return Err(format!(
            "no commits in ancestry range {good_sha}..{bad_sha} (ensure --good is an ancestor of --bad)"
        ));
    }
    Ok(commits)
}

fn git_subject(repo: &Path, sha: &str) -> String {
    Command::new("git")
        .current_dir(repo)
        .args(["log", "-1", "--format=%s", sha])
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

fn run_probe_at_commit(
    wt: &TempGitWorktree,
    commit: &str,
    scenario_abs: &Path,
    art: &SimCounterexampleArtifact,
    cmd_opt: Option<&str>,
    pa_paths: &[PathBuf],
) -> ProbeVerdict {
    if let Err(e) = wt.checkout(commit) {
        return ProbeVerdict::Skip(e);
    }

    if let Some(shell_cmd) = cmd_opt {
        let out = match Command::new("sh")
            .arg("-c")
            .arg(shell_cmd)
            .current_dir(&wt.worktree_dir)
            .env("DREAMVM_BISECT_SCENARIO", scenario_abs)
            .env("DREAMVM_BISECT_COMMIT", commit)
            .env("DREAMVM_BISECT_SEED", format!("0x{:016x}", art.master_seed))
            .env("DREAMVM_BISECT_WORKTREE", &wt.worktree_dir)
            .stdin(Stdio::null())
            .output()
        {
            Ok(o) => o,
            Err(e) => return ProbeVerdict::Skip(format!("probe spawn error: {e}")),
        };
        let combined = {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            format!("{}\n{}", stdout.trim(), stderr.trim())
                .trim()
                .to_owned()
        };
        let Some(code) = out.status.code() else {
            return ProbeVerdict::Skip(format!(
                "probe was terminated by a signal ({}); fix or rerun it",
                out.status
            ));
        };
        return match code {
            0 => ProbeVerdict::Good,
            125 => ProbeVerdict::Skip(combined),
            126 => ProbeVerdict::SurfaceDiverged(combined),
            _ => ProbeVerdict::Bad(combined.lines().find(|l| !l.trim().is_empty()).map_or_else(
                || format!("probe exited with status {code}"),
                |l| l.trim().to_owned(),
            )),
        };
    }

    // Built-in `.beam` / `.erl` worktree probe:
    let mut resolved_pa: Vec<PathBuf> = pa_paths
        .iter()
        .map(|p| {
            if p.is_absolute() {
                p.clone()
            } else {
                wt.worktree_dir.join(p)
            }
        })
        .collect();
    if resolved_pa.is_empty() {
        resolved_pa.push(wt.worktree_dir.clone());
    }

    // Compile any `.erl` files in `resolved_pa` recursively via DREAM's built-in
    // `erlc` entrypoint, passing any `<dir>/include` directories with `-I`.
    let mut temp_ebin: Option<tempfile::TempDir> = None;
    let mut erl_files = Vec::new();
    let mut include_dirs = Vec::new();
    let wt_include = wt.worktree_dir.join("include");
    if wt_include.is_dir() {
        include_dirs.push(wt_include);
    }
    for p in &resolved_pa {
        if p.is_dir() {
            collect_erl_files_recursive(p, &mut erl_files, &mut include_dirs);
        } else if p.extension().and_then(|s| s.to_str()) == Some("erl") && p.is_file() {
            erl_files.push(p.clone());
            if let Some(parent) = p.parent() {
                let inc = parent.join("include");
                if inc.is_dir() && !include_dirs.contains(&inc) {
                    include_dirs.push(inc);
                }
            }
        }
    }
    // Explicit `.erl` sources are compiled below; only their output is replay input, so the
    // source paths themselves must not reach the BEAM loader.
    resolved_pa.retain(|p| p.is_dir() || p.extension().and_then(|s| s.to_str()) != Some("erl"));
    erl_files.sort();
    erl_files.dedup();
    include_dirs.sort();
    include_dirs.dedup();
    if !erl_files.is_empty() {
        let Ok(tdir) = tempfile::tempdir() else {
            return ProbeVerdict::Skip("tempdir failed".to_owned());
        };
        let Ok(self_exe) = std::env::current_exe() else {
            return ProbeVerdict::Skip("current_exe unavailable".to_owned());
        };
        let mut cmd = Command::new(self_exe);
        cmd.arg("erlc").arg("-o").arg(tdir.path());
        for inc in &include_dirs {
            cmd.arg("-I").arg(inc);
        }
        for ef in &erl_files {
            cmd.arg(ef);
        }
        match cmd.stdin(Stdio::null()).output() {
            Ok(o) if o.status.success() => {
                resolved_pa.push(tdir.path().to_path_buf());
                temp_ebin = Some(tdir);
            }
            Ok(o) => {
                return ProbeVerdict::Skip(format!(
                    "erlc compile error: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                ));
            }
            Err(e) => {
                return ProbeVerdict::Skip(format!("erlc unavailable: {e}"));
            }
        }
    }

    // Input that does not exist at this commit is a changed input surface, not
    // a probe failure; unreadable input that does exist is still a skip.
    resolved_pa.retain(|p| p.exists());
    let user_blobs = match collect_beam_blobs(&resolved_pa) {
        Ok(b) => b,
        Err(e) => return ProbeVerdict::Skip(e),
    };
    drop(temp_ebin);
    if user_blobs.is_empty() {
        return ProbeVerdict::SurfaceDiverged("no .beam modules found at commit".to_owned());
    }
    // Preload `dreamvm_sim` before scenario modules so scenarios calling
    // `dreamvm_sim:*` work inside built-in bisect probes just as in `test --sim`.
    let mut blobs = Vec::with_capacity(user_blobs.len() + 1);
    blobs.push(dreamvm_host_runtime::DREAMVM_SIM_MODULE_BEAM.to_vec());
    blobs.extend(user_blobs);

    let cfg = ReplayScenarioConfig::new(art.clone(), blobs);
    let mut engine = match SimReplayEngine::new(cfg) {
        Ok(eng) => eng,
        Err(e) => return ProbeVerdict::Skip(e),
    };
    if let Some((mod_s, fun_s)) = art.scenario.split_once(':') {
        let ma = engine.cluster.nodes[0].atoms.intern(mod_s);
        let fa = engine.cluster.nodes[0].atoms.intern(fun_s);
        if engine.cluster.nodes[0]
            .code_server
            .resolve_export(ma, fa, 0)
            .is_none()
        {
            return ProbeVerdict::SurfaceDiverged(format!(
                "entrypoint {mod_s}:{fun_s}/0 missing or changed arity"
            ));
        }
    }
    let budget = art.max_turns.max(1);
    let _ = engine.step_forward(budget);
    replay_verdict(&engine, budget)
}

/// Classifies a finished built-in replay. A failure is `Bad`. `Good` needs an affirmative
/// result: the scenario's root process ran to completion without one. A replay that
/// ended with the root still running proved nothing either way, so it is a `Skip` that says so.
fn replay_verdict(engine: &SimReplayEngine, budget: usize) -> ProbeVerdict {
    if let Some(reason) = engine.evaluate_failure_reason() {
        return ProbeVerdict::Bad(reason);
    }
    // The scenario's entry process is the only process the replay spawns from the host on
    // node 0, so its exit record is the only completed record there.
    let (_, completed) = engine.cluster.nodes[0].result_watch_and_completed_counts();
    if completed == 0 {
        return ProbeVerdict::Skip(format!(
            "the scenario entry did not complete within {budget} replay turns (stopped at turn \
             {}), so the revision is neither good nor bad",
            engine.cursor_turn()
        ));
    }
    ProbeVerdict::Good
}

fn collect_erl_files_recursive(
    root: &Path,
    erl_files: &mut Vec<PathBuf>,
    include_dirs: &mut Vec<PathBuf>,
) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let inc = dir.join("include");
        if inc.is_dir() && !include_dirs.contains(&inc) {
            include_dirs.push(inc);
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                let name = entry.file_name();
                if matches!(
                    name.to_string_lossy().as_ref(),
                    ".git" | ".dreamvm" | "target" | "_build" | "deps" | "node_modules"
                ) {
                    continue;
                }
                stack.push(path);
            } else if ft.is_file() && path.extension().and_then(|s| s.to_str()) == Some("erl") {
                erl_files.push(path);
            }
        }
    }
}

/// Dispatches `dreamvm debug bisect`.
pub(crate) fn dispatch(args: BisectArgs) -> ExitCode {
    let scenario_abs = match std::fs::canonicalize(&args.scenario) {
        Ok(p) => p,
        Err(e) => {
            eprintln!(
                "dreamvm debug bisect: failed resolving {}: {e}",
                args.scenario.display()
            );
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        }
    };
    let raw = match std::fs::read(&scenario_abs) {
        Ok(b) => b,
        Err(e) => {
            eprintln!(
                "dreamvm debug bisect: failed reading {}: {e}",
                scenario_abs.display()
            );
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        }
    };
    let art = match read_sim_reproducer(raw.as_slice()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!(
                "dreamvm debug bisect: invalid scenario {}: {e}",
                scenario_abs.display()
            );
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        }
    };

    let repo_dir = match args.repo {
        Some(ref r) => r.clone(),
        None => match std::env::current_dir() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("dreamvm debug bisect: current_dir error: {e}");
                return ExitCode::FAILURE;
            }
        },
    };
    let good_sha = match git_rev_parse(&repo_dir, &args.good) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("dreamvm debug bisect: {e}");
            return ExitCode::from(crate::EXIT_USAGE);
        }
    };
    let bad_sha = match git_rev_parse(&repo_dir, &args.bad) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("dreamvm debug bisect: {e}");
            return ExitCode::from(crate::EXIT_USAGE);
        }
    };
    let commits = match git_commit_line(&repo_dir, &good_sha, &bad_sha) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("dreamvm debug bisect: {e}");
            return ExitCode::from(crate::EXIT_USAGE);
        }
    };

    let wt = match TempGitWorktree::create(&repo_dir, &bad_sha) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("dreamvm debug bisect: {e}");
            return ExitCode::FAILURE;
        }
    };

    let mut tested: BTreeMap<usize, ProbeVerdict> = BTreeMap::new();
    let mut lo = 0usize; // invariant: `lo` is known Good
    let mut hi = commits.len() - 1; // invariant: `hi` is known Bad
    let mut steps_log: Vec<serde_json::Value> = Vec::new();

    // Verify endpoints (`good` and `bad`) first so we fail fast on inverted ranges or surface drift:
    for &endpoint_idx in &[hi, lo] {
        let sha = &commits[endpoint_idx];
        let v = run_probe_at_commit(
            &wt,
            sha,
            &scenario_abs,
            &art,
            args.command.as_deref(),
            &args.pa,
        );
        steps_log.push(json!({
            "commit": sha,
            "verdict": match &v {
                ProbeVerdict::Good => "good",
                ProbeVerdict::Bad(_) => "bad",
                ProbeVerdict::Skip(_) => "skip",
                ProbeVerdict::SurfaceDiverged(_) => "surface_diverged",
            }
        }));
        if let ProbeVerdict::SurfaceDiverged(detail) = v {
            let msg = format!("scenario input surface diverged at {sha}");
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "status": "surface_diverged",
                        "diverged_commit": sha,
                        "message": msg,
                        "detail": detail,
                        "tested_steps": steps_log,
                    }))
                    .unwrap_or_default()
                );
            } else {
                eprintln!("dreamvm debug bisect: {msg} ({detail})");
            }
            return ExitCode::from(2);
        }
        tested.insert(endpoint_idx, v);
    }

    match tested.get(&hi) {
        Some(ProbeVerdict::Bad(_)) => {}
        Some(ProbeVerdict::Skip(why)) => {
            eprintln!(
                "dreamvm debug bisect: --bad commit {bad_sha} could not be tested ({why}); \
                 choose a --bad commit that builds"
            );
            return ExitCode::FAILURE;
        }
        _ => {
            eprintln!(
                "dreamvm debug bisect: --bad commit {bad_sha} did not reproduce scenario failure"
            );
            return ExitCode::FAILURE;
        }
    }
    match tested.get(&lo) {
        Some(ProbeVerdict::Good) => {}
        Some(ProbeVerdict::Skip(why)) => {
            eprintln!(
                "dreamvm debug bisect: --good commit {good_sha} could not be tested ({why}); \
                 choose a --good commit that builds and passes"
            );
            return ExitCode::FAILURE;
        }
        _ => {
            eprintln!(
                "dreamvm debug bisect: --good commit {good_sha} already reproduces scenario failure"
            );
            return ExitCode::FAILURE;
        }
    }

    let mut skipped_commits: Vec<String> = Vec::new();

    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        // Pick `mid` if untested; otherwise pick nearest untested index in `(lo, hi)` to `mid`:
        let probe_idx = if !tested.contains_key(&mid) {
            Some(mid)
        } else {
            ((lo + 1)..hi)
                .filter(|i| !tested.contains_key(i))
                .min_by_key(|&i| i.abs_diff(mid))
        };
        let Some(idx) = probe_idx else {
            // Every commit strictly between `lo` and `hi` was skipped (`125`)!
            break;
        };

        let sha = &commits[idx];
        let verdict = run_probe_at_commit(
            &wt,
            sha,
            &scenario_abs,
            &art,
            args.command.as_deref(),
            &args.pa,
        );
        steps_log.push(json!({
            "commit": sha,
            "verdict": match &verdict {
                ProbeVerdict::Good => "good",
                ProbeVerdict::Bad(_) => "bad",
                ProbeVerdict::Skip(_) => "skip",
                ProbeVerdict::SurfaceDiverged(_) => "surface_diverged",
            }
        }));
        match &verdict {
            ProbeVerdict::Good => {
                lo = idx;
            }
            ProbeVerdict::Bad(_) => {
                hi = idx;
            }
            ProbeVerdict::Skip(_) => {
                skipped_commits.push(sha.clone());
            }
            ProbeVerdict::SurfaceDiverged(detail) => {
                let msg = format!("scenario input surface diverged at {sha}");
                if args.json {
                    println!(
                        "{}",
                        serde_json::to_string(&json!({
                            "status": "surface_diverged",
                            "diverged_commit": sha,
                            "message": msg,
                            "detail": detail,
                            "tested_steps": steps_log,
                        }))
                        .unwrap_or_default()
                    );
                } else {
                    eprintln!("dreamvm debug bisect: {msg} ({detail})");
                }
                return ExitCode::from(2);
            }
        }
        tested.insert(idx, verdict);
    }

    let culprit_sha = &commits[hi];
    let subject = git_subject(&repo_dir, culprit_sha);
    let reason = match tested.get(&hi) {
        Some(ProbeVerdict::Bad(r)) => r.clone(),
        _ => String::new(),
    };
    let ambiguous_skips: Vec<&str> = ((lo + 1)..hi).map(|i| commits[i].as_str()).collect();

    if args.json {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "status": if ambiguous_skips.is_empty() { "found" } else { "found_with_skips" },
                // With skipped commits the first bad commit is unknown: only the first one
                // that could be tested is reported.
                "first_bad_commit": if ambiguous_skips.is_empty() { json!(culprit_sha) } else { Value::Null },
                "first_testable_bad_commit": culprit_sha,
                "subject": subject,
                "failure_reason": reason,
                "master_seed": format!("0x{:016x}", art.master_seed),
                "skipped_commits": skipped_commits,
                "ambiguous_skipped_range": ambiguous_skips,
                "tested_steps": steps_log,
            }))
            .unwrap_or_default()
        );
    } else if ambiguous_skips.is_empty() {
        println!("{culprit_sha} is the first bad commit ({subject}): {reason}");
    } else {
        println!(
            "{culprit_sha} is the first testable bad commit ({subject}); skipped untestable commits in range: {}",
            ambiguous_skips.join(", ")
        );
    }
    ExitCode::SUCCESS
}
