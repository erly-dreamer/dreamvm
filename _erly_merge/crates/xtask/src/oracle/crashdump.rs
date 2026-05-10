//! Crashdump fixtures + oracle (rizer-crashdump real-fixture corpus +
//! differential oracle)
//!
//! Spins up ephemeral OTP nodes, triggers erlang:halt/1 with a known reason,
//! and copies the resulting erl_crash.dump to the fixtures directory.
//!
//! Also drives `oracles/crashdump/probe.erl` against every fixture and writes
//! the oracle file, and provides helpers for crashdump-diff and
//! crashdump-resolver fixture regeneration.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use super::shared::{otp_release, render_body, run_probe, write_oracle_file, xtask_dir};

const CRASHDUMP_PROBE_REL: &str = "oracles/crashdump/probe.erl";
const CRASHDUMP_ORACLE_REL: &str = "../rizer-crashdump/tests/fixtures/crashdump_oracle.toml";
const CRASHDUMP_FIXTURE_NAMES: &[&str] = &[
    "minimal.dump",
    "with-many-processes.dump",
    "with-distribution.dump",
];

#[derive(Serialize)]
struct CrashdumpOracleEntry {
    fixture: String,
    slogan: String,
    system_version: String,
    // i64 throughout: -1 is the "unavailable" sentinel emitted by the probe
    // when a field cannot be extracted (matches the Deserialize side in
    // tests/oracle.rs which also uses i64).
    atom_count: i64,
    process_count: i64,
    port_count: i64,
    ets_table_count: i64,
    no_distribution: bool,
    visible_node_count: i64,
    hidden_node_count: i64,
    not_connected_count: i64,
    total_memory: Option<i64>,
    processes_memory: Option<i64>,
    system_memory: Option<i64>,
    atom_memory: Option<i64>,
    binary_memory: Option<i64>,
    code_memory: Option<i64>,
    ets_memory: Option<i64>,
    loaded_module_count: i64,
    truncated: bool,
    /// Verbatim contents of the `Taints:` line (NIFs / drivers with
    /// loaded native code). Empty string when absent. Kept as a String
    /// so `serde` writes an empty string in the TOML rather than
    /// omitting the field entirely.
    taints: String,
    /// Number of `=scheduler:N` sections in the dump.
    scheduler_count: i64,
    /// Number of `=dirty_cpu_scheduler:N` sections.
    dirty_cpu_scheduler_count: i64,
    /// Number of `=dirty_io_scheduler:N` sections.
    dirty_io_scheduler_count: i64,
    /// Whether the dump has a `=dirty_cpu_run_queue` section.
    dirty_cpu_run_queue: bool,
    /// Whether the dump has a `=dirty_io_run_queue` section.
    dirty_io_run_queue: bool,
    /// Number of `=allocator:Name` sections.
    allocator_count: i64,
    /// Number of `=timer:Pid` sections.
    timer_count: i64,
    /// Number of `=proc_stack:Pid` sections.
    proc_stack_count: i64,
    /// Number of `=fun` sections.
    fun_count: i64,
    /// Number of `=proc_heap:Pid` sections.
    proc_heap_count: i64,
    /// Number of `=proc_messages:Pid` sections.
    proc_messages_count: i64,
    /// Number of `=proc_dictionary:Pid` sections.
    proc_dictionary_count: i64,
    /// Whether the dump has a `=persistent_terms` section.
    persistent_terms_present: bool,
    /// Whether the dump has a `=literals` section.
    literals_present: bool,
    /// Number of `=binary:HexAddr` sections.
    binary_count: i64,
}

/// Generate the rizer-crashdump real-fixture crash dumps.
pub fn gen_crashdump_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join("crates/rizer-crashdump/tests/fixtures");
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;

    // Generate minimal.dump.
    eprintln!("gen-crashdump-fixtures: generating minimal.dump ...");
    gen_dump_with_eval(
        &fixtures_dest.join("minimal.dump"),
        "erlang:halt(\"test crash\").",
    )?;

    // Generate with-many-processes.dump.
    eprintln!("gen-crashdump-fixtures: generating with-many-processes.dump ...");
    gen_dump_with_eval(
        &fixtures_dest.join("with-many-processes.dump"),
        "[spawn(fun() -> receive after infinity -> ok end end) || _ <- lists:seq(1, 1500)], \
         erlang:halt(\"many processes\").",
    )?;

    eprintln!(
        "gen-crashdump-fixtures: wrote 2 fixtures to {} (OTP {release})",
        fixtures_dest.display()
    );
    eprintln!(
        "gen-crashdump-fixtures: with-distribution.dump is hand-crafted; \
         see tests/fixtures/README.md"
    );
    Ok(())
}

/// Spawn an OTP node with `-noshell`, run `eval_expr`, and copy the resulting
/// `erl_crash.dump` to `dest_path`.
fn gen_dump_with_eval(dest_path: &Path, eval_expr: &str) -> Result<(), String> {
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let dump_path = tmpdir.path().join("erl_crash.dump");

    let mut cmd = Command::new("erl");
    cmd.args(["-noshell", "-eval", eval_expr])
        .current_dir(tmpdir.path())
        .env(
            "ERL_CRASH_DUMP",
            dump_path.to_str().unwrap_or("erl_crash.dump"),
        );

    let out = cmd.output().map_err(|e| format!("spawning erl: {e}"))?;
    // erlang:halt exits non-zero; that's expected. Check that the dump was written.
    if !dump_path.exists() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "erl did not produce erl_crash.dump at {}; stderr: {}",
            dump_path.display(),
            stderr.trim()
        ));
    }

    fs::copy(&dump_path, dest_path)
        .map_err(|e| format!("copying dump to {}: {e}", dest_path.display()))?;
    eprintln!("  wrote {}", dest_path.display());
    Ok(())
}

/// Regenerate the crashdump differential oracle.
pub fn gen_crashdump_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join("crates/rizer-crashdump/tests/fixtures");
    let probe = xtask_dir.join(CRASHDUMP_PROBE_REL);
    let output = xtask_dir.join(CRASHDUMP_ORACLE_REL);

    if !probe.exists() {
        return Err(format!(
            "probe not found at {}; create it first",
            probe.display()
        ));
    }

    let release = otp_release()?;

    let fixture_paths: Vec<PathBuf> = CRASHDUMP_FIXTURE_NAMES
        .iter()
        .filter_map(|name| {
            let p = fixtures_dir.join(name);
            if p.exists() {
                Some(p)
            } else {
                eprintln!("gen-crashdump-oracle: skipping missing fixture {name}");
                None
            }
        })
        .collect();

    if fixture_paths.is_empty() {
        return Err("no crashdump fixtures found; run gen-crashdump-fixtures first".to_string());
    }

    let stdin_lines: Vec<String> = fixture_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {:?}", p))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = Command::new("escript");
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<CrashdumpOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(fixture_path, line)| parse_crashdump_oracle_line(fixture_path, line))
        .collect::<Result<_, String>>()?;

    let header = format!(
        "# crashdump_oracle.toml -- committed differential oracle for rizer-crashdump\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-crashdump-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/crashdump/probe.erl\n\
         # Fixtures:    crates/rizer-crashdump/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   fixture              -- fixture filename\n\
         #   slogan               -- crash reason\n\
         #   system_version       -- OTP system version string\n\
         #   atom_count           -- number of atoms at crash time\n\
         #   process_count        -- number of processes\n\
         #   port_count           -- number of ports\n\
         #   ets_table_count      -- number of ETS tables\n\
         #   no_distribution      -- true if node was not in a cluster\n\
         #   visible_node_count   -- visible peer nodes\n\
         #   hidden_node_count    -- hidden peer nodes\n\
         #   not_connected_count  -- not-connected peer nodes\n\
         #   total_memory         -- total memory in bytes\n\
         #   processes_memory     -- process heap memory in bytes\n\
         #   system_memory        -- system memory in bytes\n\
         #   atom_memory          -- atom table memory in bytes\n\
         #   binary_memory        -- binary heap memory in bytes\n\
         #   code_memory          -- code memory in bytes\n\
         #   ets_memory           -- ETS memory in bytes\n\
         #   loaded_module_count  -- number of loaded modules\n\
         #   truncated            -- whether the dump lacks =end\n\
         #   taints               -- verbatim Taints: line contents (NIFs /\n\
         #                           drivers with loaded native code), empty\n\
         #                           string when absent\n\
         #   scheduler_count      -- number of =scheduler:N sections\n\
         #   dirty_cpu_scheduler_count -- =dirty_cpu_scheduler:N count\n\
         #   dirty_io_scheduler_count  -- =dirty_io_scheduler:N count\n\
         #   dirty_cpu_run_queue  -- whether =dirty_cpu_run_queue is present\n\
         #   dirty_io_run_queue   -- whether =dirty_io_run_queue is present\n\
         #   allocator_count      -- number of =allocator:Name sections\n\
         #   timer_count          -- number of =timer:Pid sections\n\
         #   proc_stack_count     -- number of =proc_stack:Pid sections\n\
         #   fun_count            -- number of =fun sections\n\
         #   proc_heap_count      -- number of =proc_heap:Pid sections\n\
         #   proc_messages_count  -- number of =proc_messages:Pid sections\n\
         #   proc_dictionary_count -- number of =proc_dictionary:Pid sections\n\
         #   persistent_terms_present -- whether =persistent_terms is present\n\
         #   literals_present     -- whether =literals is present\n\
         #   binary_count         -- number of =binary:HexAddr sections\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-crashdump-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

/// Parse one tab-separated oracle output line from the probe.
fn parse_crashdump_oracle_line(
    fixture_path: &Path,
    line: &str,
) -> Result<CrashdumpOracleEntry, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 36 {
        return Err(format!(
            "probe output for {} has {} fields, expected >=36: {line:?}",
            fixture_path.display(),
            parts.len()
        ));
    }

    let fixture = fixture_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    fn parse_i64_opt(s: &str) -> Option<i64> {
        if s == "-1" || s.is_empty() {
            None
        } else {
            s.parse().ok()
        }
    }
    fn parse_i64(s: &str) -> i64 {
        s.parse().unwrap_or(-1)
    }
    fn parse_bool(s: &str) -> bool {
        s == "true"
    }

    Ok(CrashdumpOracleEntry {
        fixture,
        slogan: parts[1].to_string(),
        system_version: parts[2].to_string(),
        atom_count: parse_i64(parts[3]),
        process_count: parse_i64(parts[4]),
        port_count: parse_i64(parts[5]),
        ets_table_count: parse_i64(parts[6]),
        no_distribution: parse_bool(parts[7]),
        visible_node_count: parse_i64(parts[8]),
        hidden_node_count: parse_i64(parts[9]),
        not_connected_count: parse_i64(parts[10]),
        total_memory: parse_i64_opt(parts[11]),
        processes_memory: parse_i64_opt(parts[12]),
        system_memory: parse_i64_opt(parts[13]),
        atom_memory: parse_i64_opt(parts[14]),
        binary_memory: parse_i64_opt(parts[15]),
        code_memory: parse_i64_opt(parts[16]),
        ets_memory: parse_i64_opt(parts[17]),
        loaded_module_count: parse_i64(parts[18]),
        truncated: parse_bool(parts[19]),
        taints: parts[20].to_string(),
        scheduler_count: parse_i64(parts[21]),
        dirty_cpu_scheduler_count: parse_i64(parts[22]),
        dirty_io_scheduler_count: parse_i64(parts[23]),
        dirty_cpu_run_queue: parse_bool(parts[24]),
        dirty_io_run_queue: parse_bool(parts[25]),
        allocator_count: parse_i64(parts[26]),
        timer_count: parse_i64(parts[27]),
        proc_stack_count: parse_i64(parts[28]),
        fun_count: parse_i64(parts[29]),
        proc_heap_count: parse_i64(parts[30]),
        proc_messages_count: parse_i64(parts[31]),
        proc_dictionary_count: parse_i64(parts[32]),
        persistent_terms_present: parse_bool(parts[33]),
        literals_present: parse_bool(parts[34]),
        binary_count: parse_i64(parts[35]),
    })
}

/// Regenerate the rizer-crashdump-diff digest fixture.
///
/// Runs the `gen_digest` test binary's `generate` case (marked `#[ignore]`)
/// which writes `crates/rizer-crashdump-diff/tests/fixtures/diff_expected.toml`.
/// No OTP toolchain required; uses the already-committed dump fixtures.
pub fn gen_crashdump_diff_fixtures() -> Result<(), String> {
    let status = Command::new("cargo")
        .args([
            "test",
            "--package",
            "rizer-crashdump-diff",
            "--test",
            "gen_digest",
            "--",
            "generate",
            "--ignored",
        ])
        .status()
        .map_err(|e| format!("failed to spawn cargo: {e}"))?;

    if !status.success() {
        return Err(format!(
            "gen_crashdump_diff_fixtures failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    eprintln!("gen-crashdump-diff-fixtures: ok");
    Ok(())
}

/// Regenerate the rizer-crashdump-resolver digest fixture.
///
/// Runs the `gen_digest` test binary's `generate` case (marked
/// `#[ignore]`) which writes
/// `crates/rizer-crashdump-resolver/tests/fixtures/resolver_expected.toml`.
/// No OTP toolchain required; uses the already-committed dump fixtures.
pub fn gen_crashdump_resolver_fixtures() -> Result<(), String> {
    let status = Command::new("cargo")
        .args([
            "test",
            "--package",
            "rizer-crashdump-resolver",
            "--test",
            "gen_digest",
            "--",
            "generate",
            "--ignored",
        ])
        .status()
        .map_err(|e| format!("failed to spawn cargo: {e}"))?;

    if !status.success() {
        return Err(format!(
            "gen_crashdump_resolver_fixtures failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }

    eprintln!("gen-crashdump-resolver-fixtures: ok");
    Ok(())
}
