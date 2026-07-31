//! Trace-events fixtures + oracle (erly-trace-events binary trace files)
//!
//! Generates the four committed binary trace files by spinning up an ephemeral
//! OTP node with `-noshell -no_epmd`, running a known trace scenario via
//! `dbg:tracer(port, dbg:trace_port(file, _))`, and copying the result.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::shared::{
    mise_exec_for_canonical, otp_release, render_body, run_probe, write_oracle_file, xtask_dir,
};

const TRACE_EVENTS_FIXTURE_DIR_REL: &str = "crates/erly-trace-events/tests/fixtures";

/// Erlang escript source that generates a single trace fixture.
/// The first argument selects which scenario to run; the second is the output
/// file path.
// The escript uses -sname to start a named node so the recorded
// pids carry non-zero creation, matching the typical real-world
// scenario where trace recordings come from distributed nodes.
// Non-distributed (creation=0) recordings are now accepted (ADR
// 0012); -sname is retained because it produces fixtures more
// representative of typical production traces.
const TRACE_EVENTS_GEN_ERL: &str = include_str!("../../oracles/trace-events/gen.erl");

/// Generate all four trace-events fixture files.
pub fn gen_trace_events_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join(TRACE_EVENTS_FIXTURE_DIR_REL);
    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let release = otp_release()?;
    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;

    // Write the escript source to a temp file.
    let script_path = tmpdir.path().join("gen_trace_fixtures.erl");
    fs::write(&script_path, TRACE_EVENTS_GEN_ERL)
        .map_err(|e| format!("writing fixture gen script: {e}"))?;

    let scenarios: &[(&str, &str)] = &[
        ("basic_procs", "basic-procs.trc"),
        ("call_return", "call-return.trc"),
        ("gc_events", "gc-events.trc"),
        ("send_recv", "send-recv.trc"),
        ("port_link", "port-link.trc"),
    ];

    for (scenario, filename) in scenarios {
        eprintln!("gen-trace-events-fixtures: generating {filename} ...");
        let dest = fixtures_dest.join(filename);
        let dest_str = dest
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 dest path: {:?}", dest))?
            .to_string();

        let status = mise_exec_for_canonical("escript")?
            .arg(&script_path)
            .arg(scenario)
            .arg(&dest_str)
            .current_dir(tmpdir.path())
            .status()
            .map_err(|e| format!("spawning escript for {scenario}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "escript exited non-zero for scenario {scenario} (exit {})",
                status.code().unwrap_or(-1)
            ));
        }

        if !dest.exists() {
            return Err(format!(
                "escript did not produce fixture at {}",
                dest.display()
            ));
        }
        eprintln!("  wrote {}", dest.display());
    }

    eprintln!(
        "gen-trace-events-fixtures: wrote {} fixtures to {} (OTP {release})",
        scenarios.len(),
        fixtures_dest.display()
    );
    Ok(())
}

const TRACE_EVENTS_PROBE_REL: &str = "oracles/trace-events/probe.erl";
const TRACE_EVENTS_ORACLE_REL: &str =
    "../erly-trace-events/tests/fixtures/trace_events_oracle.toml";
// Note: TRACE_EVENTS_ORACLE_REL is joined to xtask_dir (crates/xtask/), so the
// resolved path is crates/erly-trace-events/tests/fixtures/trace_events_oracle.toml.
const TRACE_EVENTS_FIXTURE_NAMES: &[&str] = &[
    "basic-procs.trc",
    "call-return.trc",
    "gc-events.trc",
    "send-recv.trc",
    "port-link.trc",
];

#[derive(Serialize)]
struct TraceEventsOracleEntry {
    fixture: String,
    frame_count: u64,
    drop_frame_count: u64,
    event_tags: Vec<String>,
    has_timestamps: bool,
}

/// Regenerate the trace-events differential oracle.
pub fn gen_trace_events_oracle() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dir = workspace_root.join(TRACE_EVENTS_FIXTURE_DIR_REL);
    let probe = xtask_dir.join(TRACE_EVENTS_PROBE_REL);
    let output = xtask_dir.join(TRACE_EVENTS_ORACLE_REL);

    if !probe.exists() {
        return Err(format!(
            "probe not found at {}; create it first",
            probe.display()
        ));
    }

    let release = otp_release()?;

    let fixture_paths: Vec<PathBuf> = TRACE_EVENTS_FIXTURE_NAMES
        .iter()
        .filter_map(|name| {
            let p = fixtures_dir.join(name);
            if p.exists() {
                Some(p)
            } else {
                eprintln!("gen-trace-events-oracle: skipping missing fixture {name}");
                None
            }
        })
        .collect();

    if fixture_paths.is_empty() {
        return Err(
            "no trace-events fixtures found; run gen-trace-events-fixtures first".to_string(),
        );
    }

    let stdin_lines: Vec<String> = fixture_paths
        .iter()
        .map(|p| {
            p.to_str()
                .ok_or_else(|| format!("non-UTF-8 path: {:?}", p))
                .map(|s| s.to_string())
        })
        .collect::<Result<_, _>>()?;

    let mut probe_cmd = mise_exec_for_canonical("escript")?;
    probe_cmd.arg(&probe);
    let lines = run_probe(probe_cmd, &stdin_lines)?;

    let entries: Vec<TraceEventsOracleEntry> = fixture_paths
        .iter()
        .zip(&lines)
        .map(|(fixture_path, line)| parse_trace_events_oracle_line(fixture_path, line))
        .collect::<Result<_, String>>()?;

    let header = format!(
        "# trace_events_oracle.toml -- committed differential oracle for erly-trace-events\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   cargo xtask gen-trace-events-oracle\n\
         #\n\
         # OTP release: {release}\n\
         # Probe:       crates/xtask/oracles/trace-events/probe.erl\n\
         # Fixtures:    crates/erly-trace-events/tests/fixtures/\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   fixture           -- fixture filename\n\
         #   frame_count       -- total frames in the file\n\
         #   drop_frame_count  -- number of Op==1 or in-band drop frames\n\
         #   event_tags        -- sorted list of distinct trace tag names seen\n\
         #   has_timestamps    -- true if any event carried a timestamp\n",
    );

    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "gen-trace-events-oracle: wrote {count} oracle entries to {} (OTP {release})",
        output.display()
    );
    Ok(())
}

/// Parse one tab-separated oracle output line from the probe.
///
/// The probe emits one line per fixture in the format:
///   fixture\tframe_count\tdrop_frame_count\ttags_csv\thas_timestamps
fn parse_trace_events_oracle_line(
    fixture_path: &Path,
    line: &str,
) -> Result<TraceEventsOracleEntry, String> {
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 5 {
        return Err(format!(
            "probe output for {} has {} fields, expected >=5: {line:?}",
            fixture_path.display(),
            parts.len()
        ));
    }

    let fixture = fixture_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown")
        .to_string();

    let frame_count: u64 = parts[1]
        .parse()
        .map_err(|e| format!("frame_count parse error for {fixture}: {e}"))?;
    let drop_frame_count: u64 = parts[2]
        .parse()
        .map_err(|e| format!("drop_frame_count parse error for {fixture}: {e}"))?;

    let mut event_tags: Vec<String> = if parts[3].is_empty() {
        vec![]
    } else {
        parts[3].split(',').map(|s| s.to_string()).collect()
    };
    event_tags.sort();
    event_tags.dedup();

    let has_timestamps: bool = parts[4].trim() == "true";

    Ok(TraceEventsOracleEntry {
        fixture,
        frame_count,
        drop_frame_count,
        event_tags,
        has_timestamps,
    })
}
