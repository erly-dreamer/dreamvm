//! `dreamvm debug export`: export crash-frozen CBOR incidents (`FlightRing` + mailbox heads +
//! `CausalToken` + `StateLineage`) into `.sim.cbor` deterministic simulation fixtures, minimized
//! unless `--no-shrink` is given.

use std::io::{BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;
use dreamvm_core_exec::incident_export::reconstruct_sim_scenario_from_incident;
use dreamvm_host_runtime::logging::crashdump::read_crashdump;
use dreamvm_host_runtime::logging::sim_reproducer::write_sim_reproducer;
use serde_json::json;

use crate::test_sim_cmd::collect_beam_blobs;

/// Arguments for `debug export`.
#[derive(Args, Debug)]
pub(crate) struct ExportArgs {
    /// Optional `IncidentId` (defaults to the latest incident in `--dump`).
    incident_id: Option<u64>,
    /// Path to the input `.dump` / `.cbor` crash snapshot.
    #[arg(long, value_name = "FILE")]
    dump: PathBuf,
    /// Output `.sim.cbor` scenario path.
    #[arg(long, value_name = "OUT")]
    out: PathBuf,
    /// `.beam` files or directories containing the code that reproduces the incident.
    #[arg(long = "pa", value_name = "PATH", required = true)]
    pa: Vec<PathBuf>,
    /// Module of the zero-arity replay entry point (defaults to the one inferred from the
    /// incident).
    #[arg(long, value_name = "MODULE")]
    module: Option<String>,
    /// Function of the replay entry point in `--module` (defaults to `sim_entry`).
    #[arg(long, value_name = "FUNCTION", requires = "module")]
    function: Option<String>,
    /// Skip `ddmin` fault and schedule shrinking, exporting the reproduced scenario unminimized.
    #[arg(long)]
    no_shrink: bool,
    /// Emit structured JSON summary on stdout.
    #[arg(long)]
    json: bool,
}

/// Executes `dreamvm debug export`.
pub(crate) fn run(args: ExportArgs) -> ExitCode {
    let ExportArgs {
        incident_id,
        dump,
        out,
        pa,
        module,
        function,
        no_shrink,
        json: want_json,
    } = args;
    let parsed = match std::fs::File::open(&dump)
        .map_err(|e| e.to_string())
        .and_then(|file| read_crashdump(BufReader::new(file)).map_err(|e| e.to_string()))
    {
        Ok(d) => d,
        Err(e) => {
            eprintln!("dreamvm debug export: {}: {e}", dump.display());
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        }
    };
    let mut beam_blobs = match collect_beam_blobs(&pa) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("dreamvm debug export: {e}");
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        }
    };
    if beam_blobs.is_empty() {
        eprintln!(
            "dreamvm debug export: the --pa paths hold no .beam files; pass the compiled modules that reproduce the incident"
        );
        return ExitCode::from(crate::EXIT_LOAD_ERROR);
    }
    beam_blobs.insert(0, dreamvm_host_runtime::DREAMVM_SIM_MODULE_BEAM.to_vec());
    let override_mfa = module
        .as_deref()
        .map(|m| (m, function.as_deref().unwrap_or("sim_entry")));
    let artifact = match reconstruct_sim_scenario_from_incident(
        &parsed,
        incident_id,
        &beam_blobs,
        override_mfa,
        !no_shrink,
    ) {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("dreamvm debug export: {msg}");
            return ExitCode::FAILURE;
        }
    };
    let mut cbor_bytes = Vec::new();
    if let Err(e) = write_sim_reproducer(&artifact, &mut cbor_bytes) {
        eprintln!("dreamvm debug export: CBOR encode error: {e}");
        return ExitCode::FAILURE;
    }
    if let Err(e) = publish(&out, &cbor_bytes) {
        eprintln!("dreamvm debug export: {e}");
        return ExitCode::FAILURE;
    }

    if want_json {
        let mut summary = json!({
            "status": "exported",
            "out": out.display().to_string(),
            "scenario": artifact.scenario,
            "master_seed": format!("0x{:016x}", artifact.master_seed),
            "nodes": artifact.nodes,
            "max_turns": artifact.max_turns,
            "fault_count": artifact.faults.len(),
            "trace_digest": format!("0x{:016x}", artifact.trace_digest),
            "causal_steps_count": artifact.causal_steps.len(),
        });
        // Suggested commands are omitted when a path cannot be written as shell text.
        let words: Option<Vec<String>> = std::iter::once(&out)
            .chain(&pa)
            .map(|p| shell_word(p))
            .collect();
        if let Some((scenario, code_paths)) = words.as_deref().and_then(<[String]>::split_first) {
            let pa_args: String = code_paths.iter().map(|p| format!(" --pa {p}")).collect();
            summary["next_verbs"] = json!([
                format!("dreamvm test --sim --scenario {scenario}{pa_args}"),
                format!("dreamvm debug replay {scenario}{pa_args}"),
            ]);
        }
        println!("{}", serde_json::to_string(&summary).unwrap_or_default());
    } else {
        println!(
            "exported deterministic scenario {} (seed=0x{:016x}, turns={}, faults={}) -> {}",
            artifact.scenario,
            artifact.master_seed,
            artifact.max_turns,
            artifact.faults.len(),
            out.display()
        );
    }
    ExitCode::SUCCESS
}

/// Writes `bytes` to `out` through a file staged beside it, so a failed write leaves any
/// previous export at `out` intact.
fn publish(out: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("failed creating directory {}: {e}", parent.display()))?;
    let mut staged = tempfile::NamedTempFile::new_in(parent).map_err(|e| {
        format!(
            "cannot stage {} in {}: {e}",
            out.display(),
            parent.display()
        )
    })?;
    staged
        .write_all(bytes)
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|e| format!("failed writing {}: {e}", out.display()))?;
    staged
        .persist(out)
        .map_err(|e| format!("failed writing {}: {}", out.display(), e.error))?;
    Ok(())
}

/// `path` as one POSIX shell word that a command reads as a path, quoted when a shell would
/// split or expand it, or `None` when the path is not valid UTF-8 and cannot be written exactly.
fn shell_word(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    // A leading `-` would be read as an option.
    let text = if text.starts_with('-') {
        format!("./{text}")
    } else {
        text.to_owned()
    };
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-./:@%+=,".contains(c));
    Some(if plain {
        text
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggested_commands_quote_paths_a_shell_would_split() {
        let word = |p: &str| shell_word(Path::new(p)).expect("UTF-8 path");
        assert_eq!(word("out/incident.sim.cbor"), "out/incident.sim.cbor");
        assert_eq!(word("my dir/x.sim.cbor"), "'my dir/x.sim.cbor'");
        assert_eq!(word("it's.sim.cbor"), r"'it'\''s.sim.cbor'");
        assert_eq!(word("$HOME/x"), "'$HOME/x'");
        assert_eq!(word("-snapshot.sim.cbor"), "./-snapshot.sim.cbor");
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            let lossy = std::ffi::OsStr::from_bytes(b"bad\xff.sim.cbor");
            assert_eq!(shell_word(Path::new(lossy)), None, "no lossy command text");
        }
    }

    #[derive(clap::Parser, Debug)]
    struct Export {
        #[command(flatten)]
        args: ExportArgs,
    }

    #[test]
    fn options_that_cannot_take_effect_are_rejected_by_name() {
        use clap::Parser as _;
        let base = ["export", "--dump", "d.cbor", "--out", "o.sim.cbor"];
        let err = Export::try_parse_from(base).expect_err("--pa is required");
        assert!(err.to_string().contains("--pa"), "{err}");

        let with_pa = [&base[..], &["--pa", "ebin"]].concat();
        let err = Export::try_parse_from([&with_pa[..], &["--function", "run"]].concat())
            .expect_err("--function without --module would be ignored");
        assert!(err.to_string().contains("--module"), "{err}");

        let parsed = Export::try_parse_from(
            [&with_pa[..], &["--module", "m", "--function", "run"]].concat(),
        )
        .expect("module and function together");
        assert_eq!(parsed.args.function.as_deref(), Some("run"));
    }
}
