//! `dreamvm incident`: export crash-frozen CBOR incidents (`FlightRing` + mailbox heads +
//! `CausalToken` + `StateLineage`) into minimized `.sim.cbor` deterministic simulation fixtures.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};
use dreamvm_core_exec::incident_export::reconstruct_sim_scenario_from_incident;
use dreamvm_host_runtime::logging::crashdump::read_crashdump;
use dreamvm_host_runtime::logging::sim_reproducer::write_sim_reproducer;
use serde_json::json;

use crate::test_sim_cmd::collect_beam_blobs;

/// CLI arguments for `dreamvm incident`.
#[derive(Args, Debug)]
pub(crate) struct IncidentArgs {
    /// Incident subcommand to execute.
    #[command(subcommand)]
    pub command: IncidentSubcommand,
}

/// Subcommands under `dreamvm incident`.
#[derive(Subcommand, Debug)]
pub(crate) enum IncidentSubcommand {
    /// Export a crash-frozen incident into a minimized `.sim.cbor` deterministic simulation fixture.
    Export {
        /// Optional `IncidentId` (defaults to the latest incident in `--dump`).
        incident_id: Option<u64>,
        /// Path to the input `.dump` / `.cbor` crash snapshot.
        #[arg(long, value_name = "FILE")]
        dump: PathBuf,
        /// Output `.sim.cbor` scenario path.
        #[arg(long, value_name = "OUT")]
        out: PathBuf,
        /// `.beam` files or directories containing code that reproduces the incident (required for export).
        #[arg(long = "pa", value_name = "PATH")]
        pa: Vec<PathBuf>,
        /// Optional entrypoint module override (`Module:Function/0`).
        #[arg(long)]
        module: Option<String>,
        /// Optional entrypoint function override (defaults to `sim_entry` when `--module` is set).
        #[arg(long, default_value = "sim_entry")]
        function: String,
        /// Skip `ddmin` fault & schedule shrinking.
        #[arg(long)]
        no_shrink: bool,
        /// Emit structured JSON summary on stdout.
        #[arg(long)]
        json: bool,
    },
}

/// Dispatches `dreamvm incident`.
pub(crate) fn dispatch(args: IncidentArgs) -> ExitCode {
    match args.command {
        IncidentSubcommand::Export {
            incident_id,
            dump,
            out,
            pa,
            module,
            function,
            no_shrink,
            json: want_json,
        } => {
            let raw = match std::fs::read(&dump) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!(
                        "dreamvm incident export: failed reading {}: {e}",
                        dump.display()
                    );
                    return ExitCode::from(crate::EXIT_LOAD_ERROR);
                }
            };
            let parsed = match read_crashdump(raw.as_slice()) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("dreamvm incident export: {}: {e}", dump.display());
                    return ExitCode::from(crate::EXIT_LOAD_ERROR);
                }
            };
            let mut beam_blobs = match collect_beam_blobs(&pa) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("dreamvm incident export: {e}");
                    return ExitCode::from(crate::EXIT_LOAD_ERROR);
                }
            };
            beam_blobs.insert(0, dreamvm_host_runtime::DREAMVM_SIM_MODULE_BEAM.to_vec());
            let override_mfa = module.as_deref().map(|m| (m, function.as_str()));
            let artifact = match reconstruct_sim_scenario_from_incident(
                &parsed,
                incident_id,
                &beam_blobs,
                override_mfa,
                !no_shrink,
            ) {
                Ok(a) => a,
                Err(msg) => {
                    eprintln!("dreamvm incident export: {msg}");
                    return ExitCode::FAILURE;
                }
            };
            let mut cbor_bytes = Vec::new();
            if let Err(e) = write_sim_reproducer(&artifact, &mut cbor_bytes) {
                eprintln!("dreamvm incident export: CBOR encode error: {e}");
                return ExitCode::FAILURE;
            }
            if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty())
                && let Err(e) = std::fs::create_dir_all(parent)
            {
                eprintln!(
                    "dreamvm incident export: failed creating directory {}: {e}",
                    parent.display()
                );
                return ExitCode::FAILURE;
            }
            if let Err(e) = std::fs::write(&out, &cbor_bytes) {
                eprintln!(
                    "dreamvm incident export: failed writing {}: {e}",
                    out.display()
                );
                return ExitCode::FAILURE;
            }

            if want_json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "status": "exported",
                        "out": out.display().to_string(),
                        "scenario": artifact.scenario,
                        "master_seed": format!("0x{:016x}", artifact.master_seed),
                        "nodes": artifact.nodes,
                        "max_turns": artifact.max_turns,
                        "fault_count": artifact.faults.len(),
                        "trace_digest": format!("0x{:016x}", artifact.trace_digest),
                        "causal_steps_count": artifact.causal_steps.len(),
                        "next_verbs": [
                            format!("dreamvm test --sim --scenario {}", out.display()),
                            format!("dreamvm debug replay {}", out.display()),
                        ]
                    }))
                    .unwrap_or_default()
                );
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
    }
}
