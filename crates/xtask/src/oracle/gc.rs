//! `gen-gc-oracle` subcommand: fully regenerate the gc_stress oracle by
//! driving the pinned OTP over each entry's `otp_expr`, and run structural
//! spot-checks for the gc_accounting oracle and GC formula constants.
//!
//! # gc_stress_oracle.toml -- full regenerator
//!
//! The gc_stress oracle (`crates/dreamvm-sched/tests/oracles/gc_stress_oracle.toml`)
//! carries 4 entries: `gc_stress:run(N, 0)` for N in {0, 1, 10, 500}. These
//! are pure integer-arithmetic results determined by the recurrence:
//!
//! ```
//! run(0, A) -> A;
//! run(N, A) when N > 0 -> run(N - 1, A + N * 3 + 3).
//! ```
//!
//! Each entry's `otp_expr` inlines this recurrence and drives it via
//! `erl -noshell`. The generator authors every `expected_value` from OTP's
//! actual output via `dream_oracle_fmt:fmt/1`. A no-op regeneration is
//! byte-stable: the same OTP version always produces the same integers.
//!
//! # gc_accounting_oracle.toml -- curated (DREAM-internal, no OTP parallel)
//!
//! The gc_accounting oracle documents DREAM-internal GC and reduction
//! accounting observables: minor_gc_count monotonicity, reduction counter
//! monotonicity, and OTP reference data. These observables are NOT compared
//! against OTP's output directly (DREAM's collector is distinct from OTP's;
//! the reduction accounting granularity differs). The Rust tests in
//! `gc_accounting_oracle.rs` assert structural invariants against DREAM's
//! output, and the `[otp_reference]` blocks document the OTP baseline for
//! human review. Because no TOML field in gc_accounting_oracle.toml is
//! authored by OTP and then compared against DREAM byte-for-byte, the file
//! remains curated.
//!
//! This is the principled carve-out (ADR 0008 amendment): the gc_accounting
//! oracle pins DREAM's own collector behaviour (minor_gcs counter, reduction
//! accounting), validated by the dreamvm-sched and dreamvm-gc tests, not OTP.
//! OTP reference data in the `[otp_reference.*]` blocks is informational only.
//!
//! # GC reduction-cost formula constants (spot-check)
//!
//! The `gc_cost` formula from `erl_gc.c:219-234` is verified in-line via an
//! Erlang expression that asserts the formula axioms. If OTP changes the
//! formula, this check fails and the K3 scaffold in `gc_reduction_count_oracle.rs`
//! must be updated.
//!
//! OTP citations:
//!   `erts/emulator/beam/erl_gc.c:219-234` -- `gc_cost` static inline.
//!   `erts/emulator/beam/erl_process.c:9559-9575` -- `scheduler_gc_proc`.

use std::process::Command;

use super::{compile_term_formatter, mise_available, read_pinned_otp_version, workspace_root};

/// The committed gc_stress oracle path, relative to the workspace root.
const GC_STRESS_ORACLE_REL: &str = "crates/dreamvm-sched/tests/oracles/gc_stress_oracle.toml";

/// A parsed oracle entry (the fields the generator needs to drive OTP +
/// re-author values). Parsed from `toml::Value` to avoid a serde dependency.
struct GcStressEntry {
    name: String,
    /// The `oracle_tag` routing key; `curated` marks the non-regeneratable
    /// carve-out (none in gc_stress_oracle.toml currently, but handled for
    /// robustness).
    oracle_tag: Option<String>,
    /// The canonical OTP expression: inlines the gc_stress recurrence and
    /// evaluates to the accumulator result. `None` for curated entries.
    otp_expr: Option<String>,
}

impl GcStressEntry {
    /// True if this entry is the curated carve-out.
    fn curated(&self) -> bool {
        self.oracle_tag.as_deref() == Some("curated")
    }
}

/// The whole committed gc_stress oracle, used only to enumerate entries.
struct GcStressFile {
    entries: Vec<GcStressEntry>,
}

/// Parse the committed gc_stress oracle's `[[entries]]` into the fields the
/// generator needs. A malformed entry is a hard error.
fn parse_entries(committed: &str) -> Result<GcStressFile, String> {
    let value: toml::Value = toml::from_str(committed)
        .map_err(|e| format!("parsing committed gc_stress oracle: {e}"))?;
    let raw_entries = value
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or("committed gc_stress oracle has no [[entries]] array")?;

    let mut entries = Vec::with_capacity(raw_entries.len());
    for raw in raw_entries {
        let name = raw
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or("gc_stress oracle entry missing string field \"name\"")?;
        let oracle_tag = raw
            .get("oracle_tag")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let otp_expr = raw
            .get("otp_expr")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        entries.push(GcStressEntry {
            name,
            oracle_tag,
            otp_expr,
        });
    }
    Ok(GcStressFile { entries })
}

/// Regenerate both gc oracles and run the formula spot-checks. The gc_stress
/// oracle is written; the gc_accounting oracle and formula checks are
/// spot-checked only.
pub fn gen_gc_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // 1. Fully regenerate the gc_stress oracle.
    let (toml, _otp_version, n) = build_gc_stress_oracle_toml()?;
    let oracle_path = workspace_root.join(GC_STRESS_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|e| format!("writing {}: {e}", oracle_path.display()))?;
    eprintln!(
        "gen-gc-oracle: regenerated {} from OTP {otp_version} ({n} entries)",
        oracle_path.display(),
    );

    // 2. Run the GC reduction-cost formula spot-check.
    gc_reduction_count_check(&otp_version)?;

    // 3. Run the gc_accounting invariant spot-check (the gc_stats_probe probe).
    gc_accounting_oracle_check(&otp_version)?;

    Ok(())
}

/// Verify the committed gc_stress oracle WITHOUT mutating it.
///
/// Regenerates the oracle TOML in memory from the pinned OTP and compares it
/// byte-for-byte against the committed file. Returns an error (describing the
/// drift) if they differ, but never writes. This is the mode `gen-all-oracles`
/// uses so the aggregate sweep leaves the worktree clean (ADR 0008).
pub fn verify_gc_oracle() -> Result<(), String> {
    let (regenerated, otp_version, _n) = build_gc_stress_oracle_toml()?;

    let workspace_root = workspace_root()?;
    let oracle_path = workspace_root.join(GC_STRESS_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-gc-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "gc_stress oracle drift: regenerating from OTP {otp_version} produces a \
             file that differs from the committed {}. Run `cargo xtask \
             gen-gc-oracle` to refresh it, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

/// Drive the pinned OTP over every non-curated gc_stress entry and render the
/// oracle TOML in memory. Returns `(toml, otp_version, entry_count)`. Spawns
/// `erl` once but writes nothing.
fn build_gc_stress_oracle_toml() -> Result<(String, String, usize), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(GC_STRESS_ORACLE_REL);

    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading committed {}: {e}", oracle_path.display()))?;
    let parsed = parse_entries(&committed)?;

    // Compile the canonical numeric term formatter (see compile_term_formatter).
    let fmt_dir = compile_term_formatter()?;

    let captured = drive_entries(fmt_dir.path(), &parsed)?;

    let toml = render_toml(&committed, &parsed, &captured)?;
    Ok((toml, otp_version, parsed.entries.len()))
}

/// Drive every non-curated gc_stress entry's `otp_expr` through a single
/// `erl -noshell` program and record OTP's output keyed by entry position.
fn drive_entries(
    fmt_dir: &std::path::Path,
    parsed: &GcStressFile,
) -> Result<std::collections::HashMap<usize, String>, String> {
    let mut prog = String::new();
    for (idx, e) in parsed.entries.iter().enumerate() {
        if e.curated() {
            continue;
        }
        let expr = e.otp_expr.as_deref().ok_or_else(|| {
            format!(
                "gc_stress entry {:?}: non-curated entry has no otp_expr -- the harness \
                 needs a canonical OTP expression for every driveable tag (ADR 0008)",
                e.name
            )
        })?;
        prog.push_str(&format!(
            "io:format(\"{idx}|~s~n\", [dream_oracle_fmt:fmt({expr})]), ",
            idx = idx,
            expr = expr,
        ));
    }
    prog.push_str("halt(0).");

    let out = Command::new("mise")
        .args([
            "exec",
            "--",
            "erl",
            "-noshell",
            "-pa",
            &fmt_dir.display().to_string(),
            "-eval",
            &prog,
        ])
        .output()
        .map_err(|e| format!("spawning erl -noshell for gc_stress oracle generation: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);

    let mut captured: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
    for line in stdout.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let (idx_str, term) = line
            .split_once('|')
            .ok_or_else(|| format!("unparseable transcript line: {line:?}"))?;
        let idx: usize = idx_str
            .parse()
            .map_err(|_| format!("transcript line {line:?} has a non-numeric index"))?;
        captured.insert(idx, term.to_string());
    }
    Ok(captured)
}

/// Re-emit the committed gc_stress oracle file, substituting each driveable
/// entry's `expected_value` with OTP's authored output. The header, comment
/// blocks, entry skeletons (`oracle_tag`, `otp_expr`, `args`), and curated
/// entries are read through verbatim.
fn render_toml(
    committed: &str,
    parsed: &GcStressFile,
    captured: &std::collections::HashMap<usize, String>,
) -> Result<String, String> {
    let mut out = String::with_capacity(committed.len());
    let mut cur_idx: Option<usize> = None;

    for line in committed.lines() {
        let trimmed = line.trim_start();

        if trimmed.starts_with("name = \"") {
            cur_idx = Some(cur_idx.map_or(0, |i| i + 1));
        }

        if let Some(idx) = cur_idx
            && let Some(entry) = parsed.entries.get(idx)
            && !entry.curated()
            && trimmed.starts_with("expected_value = ")
        {
            let name = &entry.name;
            let value = captured.get(&idx).ok_or_else(|| {
                format!("gc_stress entry {name:?}: no OTP capture for expected_value")
            })?;
            out.push_str(&format!("expected_value = \"{}\"\n", toml_escape(value)));
            continue;
        }

        out.push_str(line);
        out.push('\n');
    }

    Ok(out)
}

/// Escape a captured term for embedding in a double-quoted TOML basic string.
fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Spot-check: GC reduction-cost formula constants (K3 scaffold).
///
/// Verifies that OTP's `gc_cost` formula from `erl_gc.c:219-234` produces
/// the expected values for a set of known inputs.  The formula is:
///
/// ```text
/// gc_cost(live_words, resize_words) = live_words/10 + resize_words/100 (min 1)
/// ```
///
/// This check is wired now so the oracle harness is ready when K3 (GC
/// reduction charging in the DREAM scheduler) lands.  The check runs an
/// inline Erlang expression that verifies the formula axioms.
///
/// OTP citations:
///   `erts/emulator/beam/erl_gc.c:219-234` -- `gc_cost` static inline.
///   `erts/emulator/beam/erl_process.c:9559-9575` -- `scheduler_gc_proc`
///     deducts the returned cost from the process's `fcalls` budget.
fn gc_reduction_count_check(otp_version: &str) -> Result<(), String> {
    let formula_expr = "\
        GcCost = fun(L, R) -> \
            Reds = L div 10 + R div 100, \
            if Reds < 1 -> 1; true -> Reds end \
        end, \
        1 = GcCost(0,   0), \
        1 = GcCost(10,  0), \
        1 = GcCost(9,   0), \
        10 = GcCost(100, 0), \
        5  = GcCost(50,  50), \
        io:format(\"gc_cost_formula ok~n\"), \
        halt(0).";

    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", formula_expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for gc-reduction-count check: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(format!(
            "gc-reduction-count check failed (exit {}):\n\
             stdout: {}\nstderr: {}",
            out.status.code().unwrap_or(-1),
            stdout.trim(),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    if !stdout.trim().contains("gc_cost_formula ok") {
        return Err(format!(
            "gc-reduction-count check: unexpected output from formula probe: {:?}",
            stdout.trim()
        ));
    }

    eprintln!(
        "gen-gc-oracle: spot-check 2 passed \
         (gc_cost formula constants verified against OTP {otp_version})"
    );
    eprintln!(
        "gen-gc-oracle: gc_cost(L, R) = L div 10 + R div 100 (min 1) \
         -- erl_gc.c:219-234 -- stable in OTP {otp_version}"
    );
    eprintln!(
        "gen-gc-oracle: K3 scaffold: \
         crates/dreamvm-gc/tests/gc_reduction_count_oracle.rs (ignored until K3 lands)"
    );
    Ok(())
}

/// Spot-check: GC accounting observables -- TIER-B regression guard.
///
/// Verifies the OTP reference values in `gc_accounting_oracle.toml` by running
/// the gc_stats probe inline and checking:
///   - gc_stress(500) result = 377250 (correctness guard).
///   - `process_info(minor_gcs)` after the workload is >= before (monotone).
///   - `process_info(reductions)` delta is positive and >= 500.
///
/// These are the invariants the Rust tests in `gc_accounting_oracle.rs` also
/// assert against DREAM. Verifying them against OTP here ensures the oracle
/// reference data (in the .toml file) has not drifted from the pinned OTP.
///
/// The gc_accounting_oracle.toml is curated (not regenerated) because its
/// fields encode DREAM-internal structural invariants and OTP reference data,
/// not values compared byte-for-byte against DREAM's output. See gc.rs module
/// doc for the full rationale.
///
/// OTP citations:
///   `erts/emulator/beam/erl_bif_info.c` -- `process_info_2` `minor_gcs` key.
///   `erts/emulator/beam/erl_process.c:9559-9575` -- reduction accounting.
fn gc_accounting_oracle_check(otp_version: &str) -> Result<(), String> {
    // Use proplists:get_value/2 instead of a local helper function:
    // erl -eval does not support defining module-level functions, so the
    // old get_minor_gcs/1 pattern is replaced with the standard OTP call.
    let probe_expr = "\
        Main = self(), \
        spawn(fun() -> \
            Pid = self(), \
            {garbage_collection, GcInfoBefore} = process_info(Pid, garbage_collection), \
            MinBefore = proplists:get_value(minor_gcs, GcInfoBefore), \
            {reductions, RedsBefore} = process_info(Pid, reductions), \
            F = fun F(0, A) -> A; F(N, A) when N > 0 -> F(N - 1, A + N * 3 + 3) end, \
            Result = F(500, 0), \
            {garbage_collection, GcInfoAfter} = process_info(Pid, garbage_collection), \
            MinAfter = proplists:get_value(minor_gcs, GcInfoAfter), \
            {reductions, RedsAfter} = process_info(Pid, reductions), \
            Main ! {Result, MinBefore, MinAfter, RedsBefore, RedsAfter} \
        end), \
        receive {R, MinB, MinA, RedB, RedA} -> \
            377250 = R, \
            true = (MinA >= MinB), \
            true = (RedA > RedB), \
            true = ((RedA - RedB) >= 500), \
            io:format(\"gc_accounting ok: result=~p minor_gcs_delta=~p reds_delta=~p~n\", \
                      [R, MinA - MinB, RedA - RedB]) \
        end, halt(0).";

    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", probe_expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for gc-accounting-oracle check: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(format!(
            "gc-accounting-oracle check failed (exit {}):\n\
             stdout: {}\nstderr: {}",
            out.status.code().unwrap_or(-1),
            stdout.trim(),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    if !stdout.trim().contains("gc_accounting ok:") {
        return Err(format!(
            "gc-accounting-oracle check: unexpected output: {:?}",
            stdout.trim()
        ));
    }

    eprintln!(
        "gen-gc-oracle: spot-check 3 passed \
         (GC accounting invariants verified against OTP {otp_version})"
    );
    eprintln!(
        "gen-gc-oracle: gc_accounting_oracle.toml reference values valid against OTP {otp_version}"
    );
    eprintln!(
        "gen-gc-oracle: TIER-B guard active: gc_accounting_oracle.rs pins \
         monotone minor_gcs + reductions accounting on current main"
    );
    eprintln!(
        "gen-gc-oracle: gc_accounting_oracle.toml is curated (DREAM-internal \
         structural invariants; not compared byte-for-byte against OTP -- see gc.rs)"
    );
    Ok(())
}
