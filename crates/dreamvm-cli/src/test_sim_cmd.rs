//! `dreamvm test --sim`: Multi-Node Deterministic Simulation CLI runner, chaos
//! fault generator, `ddmin` + preemption-coalescing counterexample shrinker, and
//! `.sim.cbor` deterministic replay verifier.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_exec::sim_cluster_multi::{
    MultiNodeSimCluster, SimFailureKind, SimHierarchyRng, SimProbeFailure, SimStreamTag,
    erlang_text, shrink_sim_counterexample_with_initial,
};
use dreamvm_core_word::ATOM_OK;
use dreamvm_host_runtime::logging::sim_reproducer::{
    SimCounterexampleArtifact, SimFaultEntry, read_sim_reproducer, write_sim_reproducer,
};
use serde_json::json;

/// One resolved `dreamvm test --sim` run.
#[derive(Debug, Clone)]
pub(crate) struct SimOptions {
    /// Number of deterministic seeds to explore.
    pub seeds: usize,
    /// Starting 64-bit seed.
    pub seed: u64,
    /// Number of simulated nodes (`1..=16`).
    pub nodes: usize,
    /// Scheduler shards per simulated node.
    pub schedulers: usize,
    /// Comma-separated chaos fault families (`net`, `vfs`).
    pub chaos: String,
    /// Minimize failing traces.
    pub shrink: bool,
    /// Where to write a failing seed's `.sim.cbor` reproducer.
    pub out_reproducer: Option<PathBuf>,
    /// A `.sim.cbor` artifact to replay instead of exploring seeds.
    pub replay: Option<PathBuf>,
    /// `.beam` files or directories loaded onto every node.
    pub pa: Vec<PathBuf>,
    /// Entry module run on node 0 (`None` runs the built-in cluster-quiescence scenario).
    pub module: Option<String>,
    /// Entry function (arity 0). A run fails when it raises or returns a
    /// tuple headed by `error`.
    pub function: String,
    /// Maximum turns per seed.
    pub max_turns: usize,
    /// Emit a JSON summary on stdout.
    pub json: bool,
}

impl Default for SimOptions {
    fn default() -> Self {
        Self {
            seeds: 1,
            seed: 0x51A0_2026,
            nodes: 3,
            schedulers: 2,
            chaos: String::new(),
            shrink: true,
            out_reproducer: None,
            replay: None,
            pa: Vec::new(),
            module: None,
            function: "sim_entry".to_owned(),
            max_turns: 5_000,
            json: false,
        }
    }
}

/// Parse a 64-bit seed written in decimal or as `0x...` hex.
pub(crate) fn parse_seed_str(s: &str) -> Result<u64, String> {
    let trimmed = s.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16).map_err(|e| format!("invalid hex seed {s:?}: {e}"))
    } else {
        trimmed
            .parse::<u64>()
            .map_err(|e| format!("invalid seed {s:?}: {e}"))
    }
}

pub(crate) fn collect_beam_blobs(paths: &[PathBuf]) -> Result<Vec<Vec<u8>>, String> {
    let mut blobs = Vec::new();
    for p in paths {
        let meta = std::fs::metadata(p)
            .map_err(|e| format!("cannot access input path {}: {e}", p.display()))?;
        if meta.is_file() {
            blobs.push(
                std::fs::read(p).map_err(|e| format!("failed reading {}: {e}", p.display()))?,
            );
        } else if meta.is_dir() {
            let mut entries: Vec<PathBuf> = Vec::new();
            for entry in std::fs::read_dir(p)
                .map_err(|e| format!("failed reading dir {}: {e}", p.display()))?
            {
                let entry =
                    entry.map_err(|e| format!("failed reading dir {}: {e}", p.display()))?;
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) == Some("beam") {
                    entries.push(path);
                }
            }
            entries.sort();
            for ep in entries {
                blobs.push(
                    std::fs::read(&ep)
                        .map_err(|e| format!("failed reading {}: {e}", ep.display()))?,
                );
            }
        } else {
            return Err(format!(
                "input path {} is neither a file nor a directory",
                p.display()
            ));
        }
    }
    Ok(blobs)
}

/// The fault families a `--chaos` list enables.
#[derive(Clone, Copy, Default)]
struct ChaosFamilies {
    net: bool,
    vfs: bool,
}

/// Parse a comma-separated `--chaos` list; an empty list enables nothing and
/// any unknown family is an error.
fn parse_chaos(spec: &str) -> Result<ChaosFamilies, String> {
    let mut families = ChaosFamilies::default();
    if spec.trim().is_empty() {
        return Ok(families);
    }
    for token in spec.split(',').map(str::trim) {
        match token {
            "net" => families.net = true,
            "vfs" => families.vfs = true,
            other => {
                return Err(format!(
                    "unknown chaos family {other:?} in {spec:?} (expected net, vfs, or net,vfs)"
                ));
            }
        }
    }
    Ok(families)
}

fn generate_chaos_faults(
    seed: u64,
    node_names: &[String],
    families: ChaosFamilies,
) -> Vec<SimFaultEntry> {
    let ChaosFamilies { net, vfs } = families;
    if (!net && !vfs) || node_names.len() < 2 {
        return Vec::new();
    }
    let rng = SimHierarchyRng::new(seed);
    let mut out = Vec::new();
    for idx in 0..8u64 {
        let step = (rng.draw(idx, SimStreamTag::VfsFault, 0) % 6) as usize;
        let a = &node_names[(rng.draw(idx, SimStreamTag::VfsFault, 1) as usize) % node_names.len()];
        let mut b_idx = (rng.draw(idx, SimStreamTag::VfsFault, 2) as usize) % node_names.len();
        if node_names[b_idx] == *a {
            b_idx = (b_idx + 1) % node_names.len();
        }
        let b = &node_names[b_idx];
        let pick = rng.draw(idx, SimStreamTag::VfsFault, 3) % 5;
        match pick {
            0 if net => out.push(SimFaultEntry {
                step,
                kind: "asymmetric_partition".to_owned(),
                node_a: a.clone(),
                node_b: b.clone(),
                param: 0,
                detail: String::new(),
            }),
            1 if net => out.push(SimFaultEntry {
                step,
                kind: "link_delay".to_owned(),
                node_a: a.clone(),
                node_b: b.clone(),
                param: 5 + (rng.draw(idx, SimStreamTag::VfsFault, 4) % 25),
                detail: String::new(),
            }),
            2 if net => out.push(SimFaultEntry {
                step,
                kind: "reset_link".to_owned(),
                node_a: a.clone(),
                node_b: b.clone(),
                param: 0,
                detail: String::new(),
            }),
            3 if net => out.push(SimFaultEntry {
                step: step + 4,
                kind: "heal_network".to_owned(),
                node_a: String::new(),
                node_b: String::new(),
                param: 0,
                detail: String::new(),
            }),
            _ if vfs => out.push(SimFaultEntry {
                step,
                kind: "fs_fault".to_owned(),
                node_a: a.clone(),
                node_b: "/sim/data".to_owned(),
                param: 0,
                detail: "enospc".to_owned(),
            }),
            _ => {}
        }
    }
    out.sort_by_key(|f| f.step);
    out
}

/// Why one simulated run did not pass: the scenario could not be set up, or it
/// ran and failed.
enum SimRunError {
    /// Loading code or starting peers failed before the entrypoint ran.
    Setup(String),
    /// The scenario ran and violated its contract.
    Failed(Box<RunFailure>),
}

/// A failed run: the probe result the shrinker keys on, plus what replay needs
/// to recognise the same failure again.
struct RunFailure {
    probe: SimProbeFailure,
    /// `exit_reason` of every incident the run recorded, as the incident
    /// recorder stores it, for artifacts exported from a crash dump.
    incident_reasons: Vec<String>,
    /// Why an incomplete run stopped; `None` for other failures.
    stop: Option<StopReason>,
}

/// Why the engine stopped before the entrypoint completed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StopReason {
    /// Nothing left to run and nothing scheduled.
    Quiescent,
    /// Nothing runnable, but a timer was still pending.
    PendingTimers,
    /// The turn budget ran out.
    TurnLimit,
}

impl StopReason {
    fn of(cluster: &MultiNodeSimCluster, turns: usize, max_turns: usize) -> Self {
        let timers_pending = cluster.nodes.iter().any(|sim| {
            sim.dir.earliest_bif_timer_deadline().is_some()
                || sim
                    .shards
                    .iter()
                    .any(|shard| shard.timer_wheel.earliest_active_deadline().is_some())
        });
        if turns >= max_turns {
            Self::TurnLimit
        } else if timers_pending {
            Self::PendingTimers
        } else {
            Self::Quiescent
        }
    }
}

impl SimRunError {
    fn failed(
        probe: SimProbeFailure,
        cluster: &MultiNodeSimCluster,
        stop: Option<StopReason>,
    ) -> Self {
        let incident_reasons = cluster
            .nodes
            .iter()
            .flat_map(|sim| sim.dir.incidents.recent())
            .map(|incident| incident.exit_reason)
            .collect();
        Self::Failed(Box::new(RunFailure {
            probe,
            incident_reasons,
            stop,
        }))
    }
}

#[derive(Clone, Copy)]
struct SimScenarioSpec<'a> {
    node_names: &'a [&'a str],
    schedulers: usize,
    beam_blobs: &'a [Vec<u8>],
    target_mfa: Option<(&'a str, &'a str)>,
}

fn execute_single_sim_run(
    spec: SimScenarioSpec<'_>,
    seed: u64,
    faults: &[SimFaultEntry],
    max_turns: usize,
    burst_turns: usize,
) -> Result<(u64, u64, usize), SimRunError> {
    let mut cluster = MultiNodeSimCluster::new(spec.node_names, spec.schedulers, seed);
    cluster.set_burst_turns(burst_turns);
    cluster.set_scheduled_faults(faults.to_vec());
    cluster
        .load_beam_on_all_nodes(dreamvm_host_runtime::DREAMVM_SIM_MODULE_BEAM)
        .map_err(|e| SimRunError::Setup(format!("failed loading the simulator module: {e}")))?;
    for &(_, beam) in dreamvm_host_runtime::ELIXIR_SUPPORT_MODULES {
        cluster.load_beam_on_all_nodes(beam).map_err(|e| {
            SimRunError::Setup(format!("failed loading an Elixir support module: {e}"))
        })?;
    }
    for blob in spec.beam_blobs {
        cluster
            .load_beam_on_all_nodes(blob)
            .map_err(|e| SimRunError::Setup(format!("failed loading a .beam module: {e}")))?;
    }

    if let Some((m, f)) = spec.target_mfa {
        let ma = cluster.nodes[0].atoms.intern(m);
        let fa = cluster.nodes[0].atoms.intern(f);
        if cluster.nodes[0]
            .code_server
            .resolve_export(ma, fa, 0)
            .is_none()
        {
            return Err(SimRunError::Setup(format!(
                "entrypoint {m}:{f}/0 is missing from the supplied BEAM code"
            )));
        }
    }

    let mut peer_setup_error = None;
    let root_pid = spec.target_mfa.map(|(m, f)| {
        for peer_sim in cluster.nodes.iter_mut().skip(1) {
            let peer_ma = peer_sim.atoms.intern(m);
            let peer_fa = peer_sim.atoms.intern("sim_peer_entry");
            if peer_sim
                .code_server
                .get_active(peer_ma)
                .is_some_and(|lm| lm.exports.contains_key(&(peer_fa, 0)))
            {
                let pp = peer_sim.spawn_beam_mfa(m, "sim_peer_entry", &[]);
                let reg_atom = peer_sim.atoms.intern("sim_peer");
                if !peer_sim.dir.register_name(reg_atom, pp) {
                    peer_setup_error.get_or_insert_with(|| {
                        format!("could not register sim_peer on a peer node for {m}:sim_peer_entry")
                    });
                }
            }
        }
        cluster.nodes[0].spawn_beam_mfa(m, f, &[])
    });
    if let Some(e) = peer_setup_error {
        return Err(SimRunError::Setup(e));
    }
    let summary = cluster.run_until_quiescent(1_000, max_turns);

    if let Some(pid) = root_pid {
        match cluster.nodes[0].completed_record(pid) {
            Some(rec) => {
                if let Some((class, reason)) = &rec.uncaught_exception {
                    return Err(SimRunError::failed(
                        SimProbeFailure {
                            kind: SimFailureKind::uncaught(
                                *class,
                                reason,
                                &rec.exit_reason,
                                &cluster.nodes[0].atoms,
                            ),
                            failure_reason: format!(
                                "uncaught_exception:{}",
                                erlang_text(&rec.exit_reason, &cluster.nodes[0].atoms)
                            ),
                            summary,
                        },
                        &cluster,
                        None,
                    ));
                }
                if let Some(ref ret) = rec.normal_return
                    && !matches!(ret, DetachedTerm::Immediate(w) if *w == dreamvm_core_word::RawWord::atom(ATOM_OK))
                {
                    // Non-`ok` return tuple `{error, ...}` counts as an invariant violation!
                    let mut tmp = dreamvm_core_heap::RegionOwner::with_capacity(16, 2);
                    let rw = ret.materialize_into(&mut tmp);
                    let is_err_tuple = tmp
                        .with_turn_read(rw, |read, bw| {
                            read.tuple_arity(bw).is_some_and(|a| a >= 1)
                                && read.tuple_element_1based(bw, 1).and_then(|e| e.as_atom())
                                    == Some(dreamvm_core_word::ATOM_ERROR)
                        })
                        .unwrap_or(false);
                    if is_err_tuple {
                        return Err(SimRunError::failed(
                            SimProbeFailure {
                                kind: SimFailureKind::invariant(ret, &cluster.nodes[0].atoms),
                                failure_reason: format!(
                                    "invariant_failed:{}",
                                    erlang_text(ret, &cluster.nodes[0].atoms)
                                ),
                                summary,
                            },
                            &cluster,
                            None,
                        ));
                    }
                }
            }
            None => {
                let stop = StopReason::of(&cluster, summary.turns, max_turns);
                let reason = match stop {
                    StopReason::TurnLimit => {
                        format!("entrypoint_did_not_complete:turn_limit_{max_turns}_reached")
                    }
                    StopReason::PendingTimers => format!(
                        "entrypoint_did_not_complete:stopped_with_pending_timers_after_{}_turns",
                        summary.turns
                    ),
                    StopReason::Quiescent => format!(
                        "entrypoint_did_not_complete:quiescent_after_{}_turns",
                        summary.turns
                    ),
                };
                return Err(SimRunError::failed(
                    SimProbeFailure {
                        kind: SimFailureKind::Incomplete,
                        failure_reason: reason,
                        summary,
                    },
                    &cluster,
                    Some(stop),
                ));
            }
        }
    }

    Ok((summary.trace_digest, summary.virtual_ms, summary.turns))
}

/// Whether a replayed failure is the one a counterexample recorded. Artifacts
/// written by a simulation run record the reason verbatim. Artifacts exported
/// from a crash dump record `incident:` followed by an incident's `exit_reason`,
/// which must equal the reason of an incident the replay recorded.
fn recorded_reason_matches(recorded: &str, replayed: &RunFailure) -> bool {
    recorded == replayed.probe.failure_reason
        || recorded
            .strip_prefix("incident:")
            .is_some_and(|reason| replayed.incident_reasons.iter().any(|r| r == reason))
}

type RunResult = Result<(u64, u64, usize), SimRunError>;

/// What two replays of one counterexample amount to.
enum Replay {
    Setup(String),
    Resolved,
    Failed {
        first: Box<RunFailure>,
        outcome: &'static str,
        reproduced: bool,
        deterministic: bool,
    },
}

/// Classify the two replay runs. The failure is identified by its reason, and
/// bit-for-bit determinism of the trace is checked separately.
fn classify_replay(art: &SimCounterexampleArtifact, r1: RunResult, r2: RunResult) -> Replay {
    let (first, second) = match (r1, r2) {
        (Err(SimRunError::Setup(e)), _) | (_, Err(SimRunError::Setup(e))) => {
            return Replay::Setup(e);
        }
        (Ok(_), Ok(_)) => return Replay::Resolved,
        (Err(SimRunError::Failed(first)), Err(SimRunError::Failed(second))) => {
            (first, Some(second))
        }
        // One run failed and the other passed, in either order.
        (Err(SimRunError::Failed(only)), Ok(_)) | (Ok(_), Err(SimRunError::Failed(only))) => {
            (only, None)
        }
    };
    let (outcome, reproduced, deterministic) = match &second {
        Some(second) if first.probe.failure_reason == second.probe.failure_reason => {
            let deterministic = first.probe.summary.trace_digest
                == second.probe.summary.trace_digest
                && first.probe.summary.trace_digest == art.trace_digest;
            if recorded_reason_matches(&art.failure_reason, &first) {
                ("reproduced", true, deterministic)
            } else {
                ("different_failure", false, deterministic)
            }
        }
        _ => ("nondeterministic", false, false),
    };
    Replay::Failed {
        first,
        outcome,
        reproduced,
        deterministic,
    }
}

fn dispatch_replay(path: &Path, beam_blobs: &[Vec<u8>], as_json: bool) -> ExitCode {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!(
                "dreamvm test --sim --replay: failed reading {}: {e}",
                path.display()
            );
            return ExitCode::FAILURE;
        }
    };
    let art: SimCounterexampleArtifact = match read_sim_reproducer(bytes.as_slice()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("dreamvm test --sim --replay: {e}");
            return ExitCode::FAILURE;
        }
    };
    let node_refs: Vec<&str> = art.nodes.iter().map(String::as_str).collect();
    let mfa_pair: Option<(&str, &str)> = art.scenario.split_once(':');
    let spec = SimScenarioSpec {
        node_names: &node_refs,
        schedulers: art.schedulers_per_node,
        beam_blobs,
        target_mfa: mfa_pair,
    };

    // Run TWICE to verify bit-for-bit replay determinism on the counterexample itself!
    let r1 = execute_single_sim_run(
        spec,
        art.master_seed,
        &art.faults,
        art.max_turns,
        art.burst_turns,
    );
    let r2 = execute_single_sim_run(
        spec,
        art.master_seed,
        &art.faults,
        art.max_turns,
        art.burst_turns,
    );

    let (first, outcome, reproduced, deterministic) = match classify_replay(&art, r1, r2) {
        Replay::Setup(e) => {
            eprintln!("dreamvm test --sim --replay: scenario setup failed: {e}");
            return ExitCode::FAILURE;
        }
        Replay::Resolved => {
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "mode": "replay",
                        "reproduced": false,
                        "outcome": "resolved",
                        "master_seed": format!("0x{:016x}", art.master_seed),
                    }))
                    .unwrap_or_default()
                );
            } else {
                println!(
                    "counterexample resolved (seed=0x{:016x} now passes cleanly)",
                    art.master_seed
                );
            }
            return ExitCode::SUCCESS;
        }
        Replay::Failed {
            first,
            outcome,
            reproduced,
            deterministic,
        } => (first, outcome, reproduced, deterministic),
    };
    if as_json {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "mode": "replay",
                "reproduced": reproduced,
                "outcome": outcome,
                "bit_identical_digest": deterministic,
                "master_seed": format!("0x{:016x}", art.master_seed),
                "trace_digest": format!("0x{:016x}", first.probe.summary.trace_digest),
                "failure_reason": first.probe.failure_reason,
                "recorded_failure_reason": art.failure_reason,
                "fault_count": art.faults.len(),
                "schedule_switches": first.probe.summary.schedule_switches,
            }))
            .unwrap_or_default()
        );
    } else {
        eprintln!(
            "replay {outcome} (seed=0x{:016x}, faults={}, digest=0x{:016x}, deterministic={deterministic}): {} (recorded: {})",
            art.master_seed,
            art.faults.len(),
            first.probe.summary.trace_digest,
            first.probe.failure_reason,
            art.failure_reason
        );
    }
    ExitCode::FAILURE
}

pub(crate) fn run_sim(args: &SimOptions) -> ExitCode {
    if args.schedulers == 0 {
        eprintln!("dreamvm test --sim: --schedulers must be at least 1");
        return ExitCode::from(crate::EXIT_USAGE);
    }

    let mut beam_blobs = match collect_beam_blobs(&args.pa) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("dreamvm test --sim: {e}");
            return ExitCode::FAILURE;
        }
    };

    if beam_blobs.is_empty() && args.replay.is_none() {
        eprintln!(
            "dreamvm test --sim: warning: no .beam files loaded; \
             pass --pa <dir> to load modules for the entry function"
        );
    }

    let elixir_map = crate::check_cmd::runtime_library_code_path(None, None)
        .map_err(|error| error.to_string())
        .and_then(|path| {
            path.resolve_module_name_cow("Elixir.Map")
                .map(|module| module.map(|(_, bytes)| bytes.into_owned()))
                .map_err(|error| error.to_string())
        });
    match elixir_map {
        Ok(Some(beam)) => beam_blobs.insert(0, beam),
        Ok(None) => {}
        Err(error) => {
            eprintln!("dreamvm test --sim: failed resolving Elixir.Map: {error}");
            return ExitCode::FAILURE;
        }
    }

    let chaos = match parse_chaos(&args.chaos) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("dreamvm test --sim: {e}");
            return ExitCode::FAILURE;
        }
    };

    if let Some(ref replay_path) = args.replay {
        return dispatch_replay(replay_path, &beam_blobs, args.json);
    }

    let base_seed = args.seed;

    let node_count = args.nodes.clamp(1, 16);
    let owned_names: Vec<String> = (0..node_count)
        .map(|i| {
            let suffix = (b'a' + (i as u8)) as char;
            format!("node_{suffix}@sim")
        })
        .collect();
    let node_refs: Vec<&str> = owned_names.iter().map(String::as_str).collect();
    let target_mfa = args.module.as_deref().map(|m| (m, args.function.as_str()));
    let scenario_label = target_mfa
        .map(|(m, f)| format!("{m}:{f}"))
        .unwrap_or_else(|| "builtin_cluster_quiescence".to_owned());

    let total_seeds = args.seeds.max(1);
    let mut last_digest = 0u64;
    let mut total_turns = 0usize;
    let spec = SimScenarioSpec {
        node_names: &node_refs,
        schedulers: args.schedulers,
        beam_blobs: &beam_blobs,
        target_mfa,
    };

    for idx in 0..total_seeds {
        let seed = base_seed.wrapping_add(idx as u64);
        let faults = generate_chaos_faults(seed, &owned_names, chaos);
        match execute_single_sim_run(spec, seed, &faults, args.max_turns, 1) {
            Ok((digest, _vms, turns)) => {
                last_digest = digest;
                total_turns += turns;
            }
            Err(SimRunError::Setup(e)) => {
                eprintln!("dreamvm test --sim: scenario setup failed: {e}");
                return ExitCode::FAILURE;
            }
            Err(SimRunError::Failed(initial_fail)) => {
                let artifact = if args.shrink {
                    shrink_sim_counterexample_with_initial(
                        &scenario_label,
                        seed,
                        &node_refs,
                        args.schedulers,
                        1_000,
                        args.max_turns,
                        &faults,
                        initial_fail.probe.clone(),
                        |cand_faults, cand_max_turns, cand_burst| {
                            execute_single_sim_run(
                                spec,
                                seed,
                                cand_faults,
                                cand_max_turns,
                                cand_burst,
                            )
                            .err()
                            .and_then(|e| match e {
                                // An incomplete run is a different failure when it
                                // stopped for a different reason.
                                SimRunError::Failed(failure)
                                    if failure.stop == initial_fail.stop =>
                                {
                                    Some(failure.probe)
                                }
                                _ => None,
                            })
                        },
                    )
                } else {
                    SimCounterexampleArtifact {
                        schema_version: 1,
                        scenario: scenario_label.clone(),
                        master_seed: seed,
                        nodes: owned_names.clone(),
                        schedulers_per_node: args.schedulers,
                        reduction_budget: 1_000,
                        max_turns: args.max_turns,
                        burst_turns: 1,
                        original_fault_count: faults.len(),
                        faults,
                        failure_reason: initial_fail.probe.failure_reason.clone(),
                        trace_digest: initial_fail.probe.summary.trace_digest,
                        schedule_switches: initial_fail.probe.summary.schedule_switches,
                        virtual_ms: initial_fail.probe.summary.virtual_ms,
                        causal_steps: initial_fail.probe.summary.causal_steps.clone(),
                    }
                };

                let out_path = args
                    .out_reproducer
                    .clone()
                    .unwrap_or_else(|| PathBuf::from(format!("sim-0x{seed:016x}.sim.cbor")));
                let mut cbor_buf = Vec::new();
                let write_error: Option<String> =
                    match write_sim_reproducer(&artifact, &mut cbor_buf) {
                        Ok(()) => match std::fs::write(&out_path, &cbor_buf) {
                            Ok(()) => None,
                            Err(err) => Some(format!(
                                "failed writing reproducer {}: {err}",
                                out_path.display()
                            )),
                        },
                        Err(err) => Some(format!(
                            "failed encoding reproducer {}: {err}",
                            out_path.display()
                        )),
                    };
                if let Some(ref err) = write_error {
                    eprintln!("dreamvm test --sim: {err}");
                }

                if args.json {
                    println!(
                        "{}",
                        serde_json::to_string(&json!({
                            "status": "failed",
                            "seed": format!("0x{:016x}", seed),
                            "original_faults": artifact.original_fault_count,
                            "shrunk_faults": artifact.faults.len(),
                            "max_turns": artifact.max_turns,
                            "burst_turns": artifact.burst_turns,
                            "schedule_switches": artifact.schedule_switches,
                            "trace_digest": format!("0x{:016x}", artifact.trace_digest),
                            "failure_reason": artifact.failure_reason,
                            "reproducer_cbor": write_error.is_none().then(|| out_path.display().to_string()),
                            "reproducer_write_error": write_error,
                        }))
                        .unwrap_or_default()
                    );
                } else if write_error.is_none() {
                    eprintln!(
                        "FAIL seed=0x{seed:016x} ({}): shrunk {} -> {} faults, turns={}, switches={}, wrote {}",
                        artifact.failure_reason,
                        artifact.original_fault_count,
                        artifact.faults.len(),
                        artifact.max_turns,
                        artifact.schedule_switches,
                        out_path.display()
                    );
                } else {
                    eprintln!(
                        "FAIL seed=0x{seed:016x} ({}): shrunk {} -> {} faults, turns={}, switches={} (reproducer not written)",
                        artifact.failure_reason,
                        artifact.original_fault_count,
                        artifact.faults.len(),
                        artifact.max_turns,
                        artifact.schedule_switches,
                    );
                }
                return ExitCode::FAILURE;
            }
        }
    }

    if args.json {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "status": "ok",
                "seeds_passed": total_seeds,
                "nodes": node_count,
                "schedulers_per_node": args.schedulers,
                "total_turns": total_turns,
                "last_trace_digest": format!("0x{:016x}", last_digest),
            }))
            .unwrap_or_default()
        );
    } else {
        println!(
            "dreamvm test --sim: ok ({total_seeds} seed(s) across {node_count} node(s), {total_turns} turns, digest=0x{last_digest:016x})"
        );
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_exec::sim_cluster_multi::MultiNodeRunSummary;

    fn failure(reason: &str, incidents: &[&str]) -> RunResult {
        Err(SimRunError::Failed(Box::new(RunFailure {
            probe: SimProbeFailure {
                kind: SimFailureKind::Incomplete,
                failure_reason: reason.to_owned(),
                summary: MultiNodeRunSummary {
                    turns: 1,
                    schedule_switches: 0,
                    virtual_ms: 0,
                    trace_digest: 7,
                    net_delivered_and_dropped: (0, 0),
                    causal_steps: Vec::new(),
                },
            },
            incident_reasons: incidents.iter().map(|r| (*r).to_owned()).collect(),
            stop: None,
        })))
    }

    fn artifact(reason: &str) -> SimCounterexampleArtifact {
        SimCounterexampleArtifact {
            schema_version: 1,
            scenario: "m:f".to_owned(),
            master_seed: 1,
            nodes: vec!["node_a@sim".to_owned()],
            schedulers_per_node: 1,
            reduction_budget: 1_000,
            max_turns: 10,
            burst_turns: 1,
            original_fault_count: 0,
            faults: Vec::new(),
            failure_reason: reason.to_owned(),
            trace_digest: 7,
            schedule_switches: 0,
            virtual_ms: 0,
            causal_steps: Vec::new(),
        }
    }

    fn outcome(replay: Replay) -> &'static str {
        match replay {
            Replay::Setup(_) => "setup",
            Replay::Resolved => "resolved",
            Replay::Failed { outcome, .. } => outcome,
        }
    }

    #[test]
    fn sim_preloads_elixir_map() {
        assert_eq!(
            run_sim(&SimOptions {
                nodes: 1,
                schedulers: 1,
                module: Some("Elixir.Map".to_owned()),
                function: "new".to_owned(),
                ..SimOptions::default()
            }),
            ExitCode::SUCCESS
        );
    }

    #[test]
    fn a_mixed_replay_pair_is_nondeterministic_in_either_order() {
        let art = artifact("boom");
        let ok = || -> RunResult { Ok((7, 0, 1)) };
        assert_eq!(
            outcome(classify_replay(&art, failure("boom", &[]), ok())),
            "nondeterministic"
        );
        assert_eq!(
            outcome(classify_replay(&art, ok(), failure("boom", &[]))),
            "nondeterministic"
        );
        assert_eq!(outcome(classify_replay(&art, ok(), ok())), "resolved");
        assert_eq!(
            outcome(classify_replay(
                &art,
                failure("boom", &[]),
                failure("boom", &[])
            )),
            "reproduced"
        );
    }

    #[test]
    fn an_incident_reason_matches_exactly_not_by_prefix() {
        let art = artifact("incident:foo");
        let replay = |incident: &str| {
            outcome(classify_replay(
                &art,
                failure("uncaught_exception:x", &[incident]),
                failure("uncaught_exception:x", &[incident]),
            ))
        };
        assert_eq!(replay("foo"), "reproduced");
        assert_eq!(replay("foobar"), "different_failure");
    }
}
