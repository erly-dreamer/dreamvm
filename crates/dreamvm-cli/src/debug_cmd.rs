//! `dreamvm debug`: standard Debug Adapter Protocol (DAP) server (`stdio` and
//! `127.0.0.1` TCP) plus operator interrogation subcommands (`arm-shadow`,
//! `freeze`, `thaw`, `rings`).
//!
//! All verb implementations live in shared `pub(crate)` functions so `dreamvm mcp`
//! invokes the exact same Rust handlers without a parallel API.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Subcommand, ValueEnum};
use dreamvm_core_actor::{
    ActorSliceCheckpoint, DEFAULT_FREEZE_LEASE_MS, DetachedTerm, FreezeScope, LocalTimerWheel,
};
use dreamvm_core_code::{CodeServer, beam_loader};
use dreamvm_core_exec::SimCluster;
use dreamvm_core_exec::sim_replay::{
    CounterfactualMutation, ReplayScenarioConfig, ReplayStop, SimReplayEngine,
};
use dreamvm_core_exec::snapshot_cbor::format_pid_for_dump;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_host_runtime::logging::crashdump::{
    SnapshotTier, query_crashdump_value, read_crashdump,
};
use dreamvm_host_runtime::logging::sim_reproducer::read_sim_reproducer;
use serde_json::{Value, json};

use crate::test_sim_cmd::collect_beam_blobs;

/// Arguments for `dreamvm debug`.
#[derive(Args, Debug)]
pub(crate) struct DebugArgs {
    /// Debug subcommand to execute.
    #[command(subcommand)]
    pub command: DebugSubcommand,
}

/// Blast-radius scope for debugger process freezes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub(crate) enum CliFreezeScope {
    /// Suspend only the target process (safe production default).
    #[default]
    Process,
    /// Suspend the transitive child/supervision subtree rooted at target.
    Tree,
    /// Pause all non-system schedulers (requires `+D` dev mode).
    Node,
}

impl CliFreezeScope {
    pub(crate) const fn to_core(self) -> FreezeScope {
        match self {
            Self::Process => FreezeScope::Process,
            Self::Tree => FreezeScope::Tree,
            Self::Node => FreezeScope::Node,
        }
    }
}

/// Subcommands under `dreamvm debug`.
#[derive(Subcommand, Debug)]
pub(crate) enum DebugSubcommand {
    /// Serve the standard Debug Adapter Protocol (DAP) over `--stdio` or `127.0.0.1:PORT`.
    Dap {
        /// Speak Content-Length framed JSON-RPC over stdin/stdout (default when `--listen` is omitted).
        #[arg(long)]
        stdio: bool,
        /// Bind a loopback TCP socket (`127.0.0.1:PORT`) for editor DAP attachment.
        #[arg(long, value_name = "ADDR")]
        listen: Option<SocketAddr>,
        /// Default freeze scope when a breakpoint hits (`process`, `tree`, or dev-only `node`).
        #[arg(long, value_enum, default_value_t = CliFreezeScope::Process)]
        freeze_scope: CliFreezeScope,
        /// Mandatory auto-thaw lease duration in milliseconds (`120000` default).
        #[arg(long, default_value_t = DEFAULT_FREEZE_LEASE_MS)]
        lease_ms: u64,
        /// Enable `+D` dev-mode debugger support on the debugged VM session.
        #[arg(long)]
        dev_mode: bool,
        /// Directories or `.beam` files preloaded into the DAP session's code server.
        #[arg(long = "pa", value_name = "PATH")]
        beam_paths: Vec<PathBuf>,
    },
    /// Inspect or arm `ShadowRing` tail-call recording on a crashdump or target spec.
    ArmShadow {
        /// Target PID (`<0.42.0>`) or registered process name.
        target: String,
        /// Frozen head capacity (`1..=256`).
        #[arg(long, default_value_t = dreamvm_core_actor::SHADOW_HEAD_CAP)]
        head: usize,
        /// Rolling tail capacity (`2..=512`).
        #[arg(long, default_value_t = dreamvm_core_actor::SHADOW_TAIL_CAP)]
        tail: usize,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Acquire a scoped debugger freeze lease (`process`, `tree`, or `+D` `node`) with mandatory auto-thaw.
    Freeze {
        /// Target PID or registered name.
        target: String,
        /// Freeze blast-radius scope.
        #[arg(long, value_enum, default_value_t = CliFreezeScope::Process)]
        scope: CliFreezeScope,
        /// Auto-thaw lease duration in milliseconds (`120000` default, `600000` ceiling).
        #[arg(long, default_value_t = DEFAULT_FREEZE_LEASE_MS)]
        lease_ms: u64,
        /// Allow `node` scope when targeting a `+D` dev-mode session.
        #[arg(long)]
        dev_mode: bool,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Explicitly thaw an active debugger freeze lease before its auto-thaw timer expires.
    Thaw {
        /// Lease identifier returned by `dreamvm debug freeze`.
        lease_id: u64,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Query `FlightRing` and `ShadowRing` excerpts from a unified CBOR crashdump or snapshot.
    Rings {
        /// Path to a `.dump` / `.cbor` snapshot artifact.
        path: PathBuf,
        /// Optional `IncidentId` filter.
        #[arg(long)]
        incident: Option<u64>,
        /// Emit compact JSON.
        #[arg(long)]
        json: bool,
    },
    /// Deterministically replay a `.sim.cbor` scenario with `goto`, `step-back`, `step-cause`, and counterfactual branching.
    Replay {
        /// Path to a `.sim.cbor` deterministic simulation scenario.
        scenario: PathBuf,
        /// Additional `.beam` file or directory paths loaded onto every simulated node.
        #[arg(long = "pa", value_name = "PATH")]
        pa: Vec<PathBuf>,
        /// Fast-forward deterministically to exact scheduler turn `N`.
        #[arg(long)]
        turn: Option<usize>,
        /// Fast-forward to the first turn whose flight rings reach event sequence `SEQ`.
        #[arg(long)]
        flight_seq: Option<u64>,
        /// Reverse `K` turns (`step-back`) after seeking.
        #[arg(long)]
        step_back: Option<usize>,
        /// Jump backward to the sampled send a received message is linked to (`step-cause`).
        #[arg(long)]
        step_cause: bool,
        /// Scheduler turns between saved replay checkpoints; a smaller interval makes
        /// stepping back faster and uses more memory.
        #[arg(long, default_value_t = 32)]
        checkpoint_interval: usize,
        /// Scripted replay commands (`goto N`, `step [K]`, `step-back [K]`, `step-cause`, `inspect`, `branch ...`).
        #[arg(long = "command", value_name = "CMD")]
        commands: Vec<String>,
        /// Fork counterfactual network partition (`NODE_A:NODE_B`) at the paused turn.
        #[arg(long, value_name = "A:B")]
        branch_partition: Option<String>,
        /// Make `--branch-partition` one-way (`NODE_A -> NODE_B`).
        #[arg(long)]
        branch_asymmetric: bool,
        /// Fork counterfactual branch dropping active timers at the paused turn.
        #[arg(long)]
        branch_drop_timers: bool,
        /// Fork counterfactual branch permuting runnable scheduler/actor turns at the paused turn.
        #[arg(long)]
        branch_permute: bool,
        /// Enter interactive stdin REPL after initial seek.
        #[arg(short, long)]
        interactive: bool,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Inspect `StateLineage` state-mutating transitions from a CBOR snapshot or emit live arming spec.
    Lineage {
        /// Path to a `.dump` / `.cbor` snapshot, or target PID / registered name.
        target: String,
        /// Optional `IncidentId` filter when reading a CBOR snapshot.
        #[arg(long)]
        incident: Option<u64>,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Arm an ingress `CausalToken` rule (`M:F/A`) or explicit route context (`SEQ_CAUSAL`).
    ArmContext {
        /// Ingress MFA rule (`module:function/arity`) or target process/route name.
        #[arg(long = "match", visible_alias = "target")]
        mfa_or_target: String,
        /// Human-readable ingress route label (e.g. `POST /v1/orders`).
        #[arg(long, default_value = "ingress")]
        route: String,
        /// Auto-expiry lease for MFA ingress rules in milliseconds (`300000` = 5m default).
        #[arg(long, default_value_t = 300_000)]
        ttl_ms: u64,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Export a crash-frozen incident into a `.sim.cbor` deterministic simulation fixture,
    /// minimized unless `--no-shrink` is given.
    Export(crate::incident_cmd::ExportArgs),
    /// Binary-search git commits against a fixed `.sim.cbor` scenario and seed.
    Bisect(crate::bisect_cmd::BisectArgs),
}

/// Shared verb handler for `debug.arm_shadow` (invoked by both `dreamvm debug arm-shadow` and `dreamvm mcp`).
pub(crate) fn verb_arm_shadow_plan(target: &str, head: usize, tail: usize) -> Value {
    let head = head.clamp(1, 256);
    let tail = tail.clamp(2, 512);
    let approx_bytes = (head + tail) * core::mem::size_of::<dreamvm_core_actor::ShadowFrame>() + 64;
    json!({
        "status": "armed_spec",
        "target": target,
        "head_cap": head,
        "tail_cap": tail,
        "estimated_cold_bytes": approx_bytes,
        "auto_arm_note": "crash-looping named/MFA workers auto-arm SHADOW_STACK via ANY_RECENT_CRASH on respawn",
        "beam_call": format!("dreamvm_debug:shadow_stack({target}, #{{head => {head}, tail => {tail}}})"),
        "next_verbs": [
            "dreamvm_incident_info(section: 'shadow_ring')",
            "dreamvm inspect crashdump query <dump> --tier section --section shadow_stacks"
        ]
    })
}

/// Shared verb handler for `debug.freeze` policy validation & lease planning.
pub(crate) fn verb_freeze_plan(
    target: &str,
    scope: FreezeScope,
    lease_ms: u64,
    dev_mode: bool,
) -> Result<Value, Value> {
    if scope == FreezeScope::Node && !dev_mode {
        return Err(json!({
            "error": "dev_mode_required",
            "reason": "whole-node freeze pauses all non-system schedulers and is refused outside +D dev mode",
            "next_verbs": [
                format!("dreamvm debug freeze {target} --scope tree --lease-ms {}", lease_ms.clamp(1, 600_000)),
                format!("dreamvm debug freeze {target} --scope process --lease-ms {}", lease_ms.clamp(1, 600_000))
            ]
        }));
    }
    let bounded_ms = if lease_ms == 0 {
        DEFAULT_FREEZE_LEASE_MS
    } else {
        lease_ms.min(600_000)
    };
    Ok(json!({
        "status": "freeze_spec",
        "target": target,
        "scope": scope.as_str(),
        "auto_thaw_lease_ms": bounded_ms,
        "beam_call": format!("dreamvm_debug:freeze({target}, {}, {bounded_ms})", scope.as_str()),
        "next_verbs": [
            "dreamvm debug thaw <lease_id>"
        ]
    }))
}

/// Appends the truncation markers of a [`query_crashdump_value`] projection that `into` lacks.
fn collect_truncations(projection: &Value, into: &mut Vec<Value>) {
    for marker in projection
        .get("truncations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if !into.contains(marker) {
            into.push(marker.clone());
        }
    }
}

/// Shared verb handler for `debug.rings` over a CBOR crashdump/snapshot file.
pub(crate) fn verb_inspect_rings(path: &Path, incident: Option<u64>) -> Result<Value, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let dump = read_crashdump(bytes.as_slice()).map_err(|e| format!("{}: {e}", path.display()))?;
    let flight = query_crashdump_value(
        &dump,
        SnapshotTier::Section,
        &[String::from("flight_ring")],
        None,
    );
    let shadow = query_crashdump_value(
        &dump,
        SnapshotTier::Section,
        &[String::from("shadow_stacks")],
        None,
    );
    let mut truncations = Vec::new();
    let incidents_val = if let Some(inc_id) = incident {
        serde_json::to_value(
            dump.incidents
                .iter()
                .filter(|i| i.incident_id == inc_id)
                .collect::<Vec<_>>(),
        )
        .unwrap_or(Value::Null)
    } else {
        let all = query_crashdump_value(
            &dump,
            SnapshotTier::Section,
            &[String::from("incidents")],
            None,
        );
        collect_truncations(&all, &mut truncations);
        all.get("incidents").cloned().unwrap_or(Value::Null)
    };
    collect_truncations(&flight, &mut truncations);
    collect_truncations(&shadow, &mut truncations);
    Ok(json!({
        "preface": dump.preface,
        "incidents": incidents_val,
        "flight_ring": flight.get("flight_ring").cloned().unwrap_or(Value::Null),
        "shadow_stacks": shadow.get("shadow_stacks").cloned().unwrap_or(Value::Null),
        // Capture-time and per-section omissions; empty means every excerpt above is complete.
        "truncations": truncations,
        "next_verbs": [
            "dreamvm inspect crashdump query <path> --tier section --section incidents",
            "dreamvm test --sim --replay"
        ]
    }))
}

/// Dispatches `dreamvm debug`.
pub(crate) fn dispatch(args: DebugArgs) -> ExitCode {
    match args.command {
        DebugSubcommand::Dap {
            stdio: _,
            listen,
            freeze_scope,
            lease_ms,
            dev_mode,
            beam_paths,
        } => run_dap_server(
            listen,
            freeze_scope.to_core(),
            lease_ms,
            dev_mode,
            &beam_paths,
        ),
        DebugSubcommand::ArmShadow {
            target,
            head,
            tail,
            json: want_json,
        } => {
            let out = verb_arm_shadow_plan(&target, head, tail);
            if want_json {
                println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
            } else {
                println!(
                    "ShadowRing spec for {}: head={}, tail={} (~{} B); eval `{}`",
                    target,
                    out["head_cap"],
                    out["tail_cap"],
                    out["estimated_cold_bytes"],
                    out["beam_call"].as_str().unwrap_or_default()
                );
            }
            ExitCode::from(crate::EXIT_SUCCESS)
        }
        DebugSubcommand::Freeze {
            target,
            scope,
            lease_ms,
            dev_mode,
            json: want_json,
        } => match verb_freeze_plan(&target, scope.to_core(), lease_ms, dev_mode) {
            Ok(out) => {
                if want_json {
                    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
                } else {
                    println!(
                        "Scoped freeze ({}, auto-thaw {}ms): eval `{}`",
                        scope.to_core().as_str(),
                        out["auto_thaw_lease_ms"],
                        out["beam_call"].as_str().unwrap_or_default()
                    );
                }
                ExitCode::from(crate::EXIT_SUCCESS)
            }
            Err(err) => {
                if want_json {
                    eprintln!("{}", serde_json::to_string_pretty(&err).unwrap_or_default());
                } else {
                    eprintln!(
                        "dreamvm debug freeze: {} (try `{}`)",
                        err["reason"].as_str().unwrap_or("refused"),
                        err["next_verbs"][0]
                            .as_str()
                            .unwrap_or("dreamvm debug freeze <target> --scope tree")
                    );
                }
                ExitCode::from(crate::EXIT_USAGE)
            }
        },
        DebugSubcommand::Thaw {
            lease_id,
            json: want_json,
        } => {
            let out = json!({
                "status": "thaw_spec",
                "lease_id": lease_id,
                "beam_call": format!("dreamvm_debug:thaw({lease_id})")
            });
            if want_json {
                println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
            } else {
                println!("Thaw lease #{lease_id}: eval `dreamvm_debug:thaw({lease_id})`");
            }
            ExitCode::from(crate::EXIT_SUCCESS)
        }
        DebugSubcommand::Rings {
            path,
            incident,
            json: want_json,
        } => match verb_inspect_rings(&path, incident) {
            Ok(val) => {
                if want_json {
                    println!("{}", serde_json::to_string(&val).unwrap_or_default());
                } else {
                    println!("{}", serde_json::to_string_pretty(&val).unwrap_or_default());
                }
                ExitCode::from(crate::EXIT_SUCCESS)
            }
            Err(msg) => {
                eprintln!("dreamvm debug rings: {msg}");
                ExitCode::from(crate::EXIT_LOAD_ERROR)
            }
        },
        DebugSubcommand::Replay {
            scenario,
            pa,
            turn,
            flight_seq,
            step_back,
            step_cause,
            checkpoint_interval,
            commands,
            branch_partition,
            branch_asymmetric,
            branch_drop_timers,
            branch_permute,
            interactive,
            json: want_json,
        } => run_debug_replay(
            &scenario,
            &pa,
            turn,
            flight_seq,
            step_back,
            step_cause,
            checkpoint_interval,
            &commands,
            branch_partition.as_deref(),
            branch_asymmetric,
            branch_drop_timers,
            branch_permute,
            interactive,
            want_json,
        ),
        DebugSubcommand::Lineage {
            target,
            incident,
            json: want_json,
        } => run_debug_lineage(&target, incident, want_json),
        DebugSubcommand::ArmContext {
            mfa_or_target,
            route,
            ttl_ms,
            json: want_json,
        } => run_debug_arm_context(&mfa_or_target, &route, ttl_ms, want_json),
        DebugSubcommand::Export(args) => crate::incident_cmd::run(args),
        DebugSubcommand::Bisect(args) => crate::bisect_cmd::dispatch(args),
    }
}

#[derive(Clone)]
struct DapSliceCheckpoint {
    turn: usize,
    is_breakpoint: bool,
    in_place_valid: bool,
    world_fingerprint: u64,
    run_queue: VecDeque<u32>,
    timer_wheel: LocalTimerWheel,
    actors: Vec<(u32, ActorSliceCheckpoint)>,
}

/// Source file names to module atoms. Names recorded in a module's line table
/// outrank names inferred from `.beam` file stems, and the first module loaded wins
/// within each tier.
#[derive(Default)]
struct SourceIndex {
    recorded: HashMap<String, u32>,
    inferred: HashMap<String, u32>,
}

impl SourceIndex {
    fn get(&self, name: &str) -> Option<u32> {
        self.recorded
            .get(name)
            .or_else(|| self.inferred.get(name))
            .copied()
    }
}

/// Module, function and arguments of the launched call.
type LaunchSpec = (String, String, Vec<DetachedTerm>);

struct BeamStepState {
    depth: usize,
    mod_atom: u32,
    loc: Option<(String, u32)>,
    pc: u32,
}

/// Live embedded `CoreVm` DAP session state backing `dreamvm debug dap`.
pub(crate) struct DapSession {
    atoms: Arc<AtomTable>,
    code_server: Arc<CodeServer>,
    dev_mode: bool,
    beam_paths: Vec<PathBuf>,
    cluster: SimCluster,
    freeze_scope: FreezeScope,
    lease_ms: u64,
    active_leases: Vec<u64>,
    source_to_mod: SourceIndex,
    target_pid: Option<RawWord>,
    launch_spec: Option<LaunchSpec>,
    seq: u64,
    dap_turn_cursor: usize,
    dap_checkpoints: Vec<DapSliceCheckpoint>,
    pid_to_thread_id: HashMap<RawWord, u64>,
    thread_id_to_pid: HashMap<u64, RawWord>,
    next_thread_id: u64,
    user_breakpoints: HashMap<u32, std::collections::HashSet<u32>>,
}

/// Spawns the launched call on `cluster` with break and shadow-stack recording armed.
/// Both control signals target the slot the spawn just reserved.
fn spawn_debuggee(cluster: &mut SimCluster, (m, f, args): &LaunchSpec) -> RawWord {
    let pid = cluster.spawn_beam_mfa(m, f, args);
    let _ = cluster.dir.send_signal(
        pid,
        dreamvm_core_actor::SignalEnvelope::DebugControl(
            dreamvm_core_actor::DebugControlOp::ArmBreak { on: true },
        ),
    );
    let _ = cluster.dir.send_signal(
        pid,
        dreamvm_core_actor::SignalEnvelope::DebugControl(
            dreamvm_core_actor::DebugControlOp::ArmShadow {
                head_cap: dreamvm_core_actor::SHADOW_HEAD_CAP,
                tail_cap: dreamvm_core_actor::SHADOW_TAIL_CAP,
                backtrace_depth: Some(32),
                include_in_beam_stacktrace: false,
            },
        ),
    );
    for shard in &mut cluster.shards {
        shard.drain_spawns_and_signals();
    }
    pid
}

/// Releases every debugger freeze lease on `cluster`. Holds a process took itself
/// with `erlang:suspend_process/1` are pids, not lease tokens, and stay in place.
fn thaw_cluster(cluster: &mut SimCluster) {
    let leases: Vec<u64> = cluster
        .dir
        .debug_freezes
        .active_leases()
        .into_iter()
        .map(|l| l.lease_id)
        .collect();
    for lid in leases.iter().copied() {
        if let Some(lease) = cluster.dir.debug_freezes.thaw_lease(lid) {
            let suspender = dreamvm_core_exec::dream_debug::lease_suspender_word(lease.lease_id);
            for p in lease.frozen_pids {
                let _ = cluster.dir.send_signal(
                    p,
                    dreamvm_core_actor::SignalEnvelope::Suspend(
                        dreamvm_core_actor::SuspendSignal::Demonitor { suspender },
                    ),
                );
            }
        }
    }
    // A lease that expired inside the cluster is gone from the registry but its
    // token can still be held.
    let mut stale: Vec<(RawWord, RawWord)> = Vec::new();
    for shard in &cluster.shards {
        for actor in shard.slots.iter().flatten() {
            if let Some(cold) = actor.exec.cold_suspended.as_deref() {
                for &suspender in &cold.suspended_by {
                    if dreamvm_core_exec::dream_debug::is_lease_suspender(suspender) {
                        stale.push((actor.hot.pid, suspender));
                    }
                }
            }
        }
    }
    for (pid, suspender) in &stale {
        let _ = cluster.dir.send_signal(
            *pid,
            dreamvm_core_actor::SignalEnvelope::Suspend(
                dreamvm_core_actor::SuspendSignal::Demonitor {
                    suspender: *suspender,
                },
            ),
        );
    }
    if !leases.is_empty() || !stale.is_empty() {
        for shard in &mut cluster.shards {
            shard.drain_spawns_and_signals();
        }
    }
}

/// Thaw one specific debugger freeze lease without disturbing other leases.
fn thaw_single_lease(cluster: &mut SimCluster, lease_id: u64) {
    if let Some(lease) = cluster.dir.debug_freezes.thaw_lease(lease_id) {
        let suspender = dreamvm_core_exec::dream_debug::lease_suspender_word(lease.lease_id);
        for p in lease.frozen_pids {
            let _ = cluster.dir.send_signal(
                p,
                dreamvm_core_actor::SignalEnvelope::Suspend(
                    dreamvm_core_actor::SuspendSignal::Demonitor { suspender },
                ),
            );
        }
        for shard in &mut cluster.shards {
            shard.drain_spawns_and_signals();
        }
    }
}

/// RAII guard that always disarms temporary CoW step-over line breakpoints on
/// exit or unwind without touching user-set breakpoints.
struct TempBreakpointGuard {
    code_server: Arc<CodeServer>,
    bps: Vec<(u32, u32)>,
}

impl TempBreakpointGuard {
    fn new(code_server: Arc<CodeServer>) -> Self {
        Self {
            code_server,
            bps: Vec::new(),
        }
    }

    fn push(&mut self, mod_atom: u32, line: u32) {
        if !self.bps.contains(&(mod_atom, line)) {
            self.bps.push((mod_atom, line));
        }
    }
}

impl Drop for TempBreakpointGuard {
    fn drop(&mut self) {
        for (mod_atom, line) in self.bps.drain(..) {
            let _ = self
                .code_server
                .set_cow_line_breakpoint(mod_atom, line, false);
        }
    }
}

impl DapSession {
    pub(crate) fn new(
        freeze_scope: FreezeScope,
        lease_ms: u64,
        dev_mode: bool,
        beam_paths: &[PathBuf],
    ) -> Self {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut cs_mut = CodeServer::new();
        if dev_mode {
            cs_mut.debugger.enable();
        }
        let mut source_to_mod = SourceIndex::default();
        for p in beam_paths {
            Self::preload_path(&atoms, &mut cs_mut, &mut source_to_mod, p);
        }
        let code_server = Arc::new(cs_mut);
        let cluster =
            SimCluster::with_code_and_atoms(1, 1, Arc::clone(&code_server), Arc::clone(&atoms));
        Self {
            atoms,
            code_server,
            dev_mode,
            beam_paths: beam_paths.to_vec(),
            cluster,
            freeze_scope,
            lease_ms: if lease_ms == 0 {
                DEFAULT_FREEZE_LEASE_MS
            } else {
                lease_ms.min(600_000)
            },
            active_leases: Vec::new(),
            source_to_mod,
            target_pid: None,
            launch_spec: None,
            seq: 1,
            dap_turn_cursor: 0,
            dap_checkpoints: Vec::new(),
            pid_to_thread_id: HashMap::new(),
            thread_id_to_pid: HashMap::new(),
            next_thread_id: 1,
            user_breakpoints: HashMap::new(),
        }
    }

    fn preload_path(
        atoms: &AtomTable,
        cs: &mut CodeServer,
        source_to_mod: &mut SourceIndex,
        path: &Path,
    ) {
        if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("beam") {
            Self::load_one_beam(atoms, cs, source_to_mod, path);
        } else if let Ok(rd) = std::fs::read_dir(path) {
            // Directory order is unspecified; sort so alias precedence is stable.
            let mut beams: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("beam"))
                .collect();
            beams.sort();
            for beam in beams {
                Self::load_one_beam(atoms, cs, source_to_mod, &beam);
            }
        }
    }

    fn load_one_beam(
        atoms: &AtomTable,
        cs: &mut CodeServer,
        source_to_mod: &mut SourceIndex,
        beam_file: &Path,
    ) {
        let Ok(bytes) = std::fs::read(beam_file) else {
            return;
        };
        let Ok(module) = beam_loader::load_beam_module(&bytes, atoms) else {
            return;
        };
        let mod_atom = module.name_atom;
        for lf in &*module.line_files {
            if let Ok(s) = core::str::from_utf8(lf) {
                source_to_mod
                    .recorded
                    .entry(s.to_string())
                    .or_insert(mod_atom);
                if let Some((_, base)) = s.rsplit_once(['/', '\\']) {
                    source_to_mod
                        .recorded
                        .entry(base.to_string())
                        .or_insert(mod_atom);
                }
            }
        }
        // File-name aliases are inferred, so they never displace a recorded source name.
        if let Some(stem) = beam_file.file_stem().and_then(|s| s.to_str()) {
            for alias in [
                format!("{stem}.erl"),
                format!("{stem}.ex"),
                format!("{stem}.gleam"),
                stem.to_string(),
            ] {
                source_to_mod.inferred.entry(alias).or_insert(mod_atom);
            }
        }
        let _ = cs.register_module(module);
    }

    fn next_seq(&mut self) -> u64 {
        let s = self.seq;
        self.seq += 1;
        s
    }

    fn resolve_module_for_source(&self, source_path: &str) -> Option<u32> {
        if let Some(m) = self.source_to_mod.get(source_path) {
            return Some(m);
        }
        if let Some((_, base)) = source_path.rsplit_once(['/', '\\']) {
            if let Some(m) = self.source_to_mod.get(base) {
                return Some(m);
            }
            if let Some((stem, _)) = base.rsplit_once('.') {
                return self.atoms.lookup(stem);
            }
        }
        self.atoms.lookup(source_path)
    }

    fn error_response(&mut self, req_seq: u64, cmd: &str, message: &str) -> Value {
        let seq = self.next_seq();
        json!({
            "seq": seq,
            "type": "response",
            "request_seq": req_seq,
            "success": false,
            "command": cmd,
            "message": message
        })
    }

    /// Converts launch `args` to spawn arguments, rejecting any entry that is not an
    /// integer in the small-integer range instead of dropping it.
    fn parse_launch_args(args: &Value) -> Result<Vec<DetachedTerm>, String> {
        let Some(list) = args.get("args") else {
            return Ok(Vec::new());
        };
        let Some(list) = list.as_array() else {
            return Err("launch_args_must_be_an_array".to_owned());
        };
        list.iter()
            .enumerate()
            .map(|(i, v)| {
                v.as_i64()
                    .and_then(RawWord::try_from_i64)
                    .map(DetachedTerm::immediate)
                    .ok_or_else(|| format!("launch_args[{i}]_must_be_a_small_integer"))
            })
            .collect()
    }

    fn reset_cluster(&mut self) {
        for &mod_atom in self.user_breakpoints.keys() {
            self.code_server.clear_cow_module_breakpoints(mod_atom);
        }
        self.user_breakpoints.clear();
        self.cluster = SimCluster::with_code_and_atoms(
            1,
            1,
            Arc::clone(&self.code_server),
            Arc::clone(&self.atoms),
        );
        // The replaced cluster owned the target, leases and history.
        self.target_pid = None;
        self.launch_spec = None;
        self.active_leases.clear();
        self.dap_turn_cursor = 0;
        self.dap_checkpoints.clear();
        self.pid_to_thread_id.clear();
        self.thread_id_to_pid.clear();
        self.next_thread_id = 1;
    }

    fn launch(&mut self, args: &Value) -> Result<(), String> {
        let spawn = match (
            args.get("module").and_then(Value::as_str),
            args.get("function").and_then(Value::as_str),
        ) {
            (Some(m), Some(f)) => {
                Some((m.to_owned(), f.to_owned(), Self::parse_launch_args(args)?))
            }
            _ => None,
        };
        let new_code = args.get("beamPath").and_then(Value::as_str);
        if let Some(beam_dir) = new_code {
            self.beam_paths.push(PathBuf::from(beam_dir));
            let mut cs_mut = CodeServer::new();
            if self.dev_mode {
                cs_mut.debugger.enable();
            }
            self.source_to_mod = SourceIndex::default();
            for p in &self.beam_paths {
                Self::preload_path(&self.atoms, &mut cs_mut, &mut self.source_to_mod, p);
            }
            self.code_server = Arc::new(cs_mut);
        }
        // A launch starts from a fresh cluster and history, so rewinding can
        // replay exactly the one launched call.
        if new_code.is_some() || spawn.is_some() {
            self.reset_cluster();
        }
        if let Some(spec) = spawn {
            self.target_pid = Some(spawn_debuggee(&mut self.cluster, &spec));
            self.launch_spec = Some(spec);
            self.capture_dap_slice_checkpoint(true);
        }
        Ok(())
    }

    /// Processes a single DAP request JSON object and returns `(responses_and_events, should_exit)`.
    pub(crate) fn handle_dap_request(&mut self, req: &Value) -> (Vec<Value>, bool) {
        let req_seq = req.get("seq").and_then(Value::as_u64);
        let cmd = req.get("command").and_then(Value::as_str);
        let (Some(req_seq), Some(cmd)) = (req_seq, cmd) else {
            let what = if req_seq.is_none() { "seq" } else { "command" };
            let resp = self.error_response(
                req_seq.unwrap_or(0),
                cmd.unwrap_or(""),
                &format!("malformed_request:missing_{what}"),
            );
            return (vec![resp], false);
        };
        let args = req.get("arguments").unwrap_or(&Value::Null);
        let mut out = Vec::new();

        match cmd {
            "initialize" => {
                let seq = self.next_seq();
                out.push(json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": true,
                    "command": cmd,
                    "body": {
                        "supportsConfigurationDoneRequest": true,
                        "supportsEvaluateForHovers": false,
                        "supportsSingleThreadExecutionRequests": true,
                        "supportsStepBack": true,
                        "supportsTerminateRequest": true
                    }
                }));
                let ev_seq = self.next_seq();
                out.push(json!({
                    "seq": ev_seq,
                    "type": "event",
                    "event": "initialized"
                }));
            }
            "launch" | "attach" => match self.launch(args) {
                Ok(()) => {
                    let seq = self.next_seq();
                    out.push(json!({
                        "seq": seq,
                        "type": "response",
                        "request_seq": req_seq,
                        "success": true,
                        "command": cmd,
                        "body": {
                            "freezeScope": self.freeze_scope.as_str(),
                            "autoThawLeaseMs": self.lease_ms
                        }
                    }));
                }
                Err(message) => out.push(self.error_response(req_seq, cmd, &message)),
            },
            "setBreakpoints" => {
                let src_path = args
                    .get("source")
                    .and_then(|s| s.get("path").or_else(|| s.get("name")))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                // One result per requested entry, in request order: an entry whose
                // line is missing or out of range is reported unverified.
                let requested: Vec<Result<u32, Option<u64>>> = args
                    .get("breakpoints")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|bp| {
                                let line = bp.get("line").and_then(Value::as_u64);
                                line.and_then(|l| u32::try_from(l).ok()).ok_or(line)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let mut verified_bps = Vec::with_capacity(requested.len());
                if let Some(mod_atom) = self.resolve_module_for_source(src_path) {
                    self.code_server.clear_cow_module_breakpoints(mod_atom);
                    let user_lines = self.user_breakpoints.entry(mod_atom).or_default();
                    user_lines.clear();
                    for req in requested {
                        let req_line = match req {
                            Ok(line) => line,
                            Err(raw) => {
                                verified_bps.push(json!({
                                    "verified": false,
                                    "line": raw,
                                    "message": "invalid_line"
                                }));
                                continue;
                            }
                        };
                        match self
                            .code_server
                            .set_cow_line_breakpoint(mod_atom, req_line, true)
                        {
                            Ok(vline) => {
                                user_lines.insert(vline);
                                verified_bps.push(json!({
                                    "verified": true,
                                    "line": vline,
                                    "message": "per-actor CoW instrumented (pending next module entry if mid-call)"
                                }));
                            }
                            Err(reason) => {
                                verified_bps.push(json!({
                                    "verified": false,
                                    "line": req_line,
                                    "message": reason
                                }));
                            }
                        }
                    }
                } else {
                    for req in requested {
                        verified_bps.push(json!({
                            "verified": false,
                            "line": req.map_or_else(|raw| json!(raw), |l| json!(l)),
                            "message": "module_not_loaded"
                        }));
                    }
                }
                let seq = self.next_seq();
                out.push(json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": true,
                    "command": cmd,
                    "body": { "breakpoints": verified_bps }
                }));
            }
            "configurationDone" => {
                let seq = self.next_seq();
                out.push(json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": true,
                    "command": cmd
                }));
                self.step_and_emit_stop(&mut out);
            }
            "continue" => {
                let req_tid = args.get("threadId").and_then(Value::as_u64);
                if let Some(pid) = self.resolve_pid_for_thread(req_tid) {
                    self.target_pid = Some(pid);
                }
                self.thaw_dap_suspensions();
                let seq = self.next_seq();
                out.push(json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": true,
                    "command": cmd,
                    "body": { "allThreadsContinued": false }
                }));
                self.step_and_emit_stop(&mut out);
            }
            "next" => {
                let req_tid = args.get("threadId").and_then(Value::as_u64);
                let step_pid = self.resolve_pid_for_thread(req_tid).or(self.target_pid);
                if let Some(pid) = step_pid {
                    self.target_pid = Some(pid);
                }
                let start_state = step_pid.and_then(|pid| self.beam_step_state(pid));
                self.thaw_dap_suspensions();
                let seq = self.next_seq();
                out.push(json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": true,
                    "command": cmd
                }));
                self.step_over_and_emit_stop(step_pid, start_state, &mut out);
            }
            "pause" => {
                if self.freeze_scope == FreezeScope::Node
                    && !self.cluster.shards[0].code_server.debugger.enabled()
                {
                    let seq = self.next_seq();
                    out.push(json!({
                        "seq": seq,
                        "type": "response",
                        "request_seq": req_seq,
                        "success": false,
                        "command": cmd,
                        "message": "dev_mode_required: node freeze requires +D; use process or tree scope"
                    }));
                } else {
                    let req_tid = args.get("threadId").and_then(Value::as_u64);
                    let pause_pid = self.resolve_pid_for_thread(req_tid).or(self.target_pid);
                    if let Some(pid) = pause_pid {
                        self.target_pid = Some(pid);
                        let frozen = match self.freeze_scope {
                            FreezeScope::Process => vec![pid],
                            FreezeScope::Tree => self.cluster.dir.collect_process_subtree(pid),
                            FreezeScope::Node => self.cluster.dir.all_live_pids(),
                        };
                        let lid = self.cluster.dir.debug_freezes.register_lease(
                            self.freeze_scope,
                            pid,
                            frozen.clone(),
                            self.cluster.virtual_ms(),
                            self.lease_ms,
                        );
                        let suspender = dreamvm_core_exec::dream_debug::lease_suspender_word(lid);
                        for p in frozen {
                            let _ = self.cluster.dir.send_signal(
                                p,
                                dreamvm_core_actor::SignalEnvelope::Suspend(
                                    dreamvm_core_actor::SuspendSignal::Monitor { suspender },
                                ),
                            );
                        }
                        self.active_leases.push(lid);
                    }
                    let seq = self.next_seq();
                    out.push(json!({
                        "seq": seq,
                        "type": "response",
                        "request_seq": req_seq,
                        "success": true,
                        "command": cmd
                    }));
                    if pause_pid.is_some() {
                        let tid = self.thread_id_of(pause_pid);
                        let ev_seq = self.next_seq();
                        out.push(json!({
                            "seq": ev_seq,
                            "type": "event",
                            "event": "stopped",
                            "body": {
                                "reason": "pause",
                                "threadId": tid,
                                "allThreadsStopped": self.freeze_scope == FreezeScope::Node
                            }
                        }));
                    }
                }
            }
            "threads" => {
                let mut threads = Vec::new();
                for p in self.cluster.dir.all_live_pids() {
                    let tid = self.assign_thread_id(p);
                    threads.push(json!({
                        "id": tid,
                        "name": format!("pid:{:#x}", p.0)
                    }));
                }
                if threads.is_empty() {
                    threads.push(json!({ "id": 1, "name": "main" }));
                }
                let seq = self.next_seq();
                out.push(json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": true,
                    "command": cmd,
                    "body": { "threads": threads }
                }));
            }
            "stackTrace" => {
                let req_tid = args.get("threadId").and_then(Value::as_u64);
                let pid = self.resolve_pid_for_thread(req_tid).or(self.target_pid);
                let tid = self.thread_id_of(pid);
                let frames = self.collect_dap_stack_frames(pid, tid);
                let total = frames.len();
                let seq = self.next_seq();
                out.push(json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": true,
                    "command": cmd,
                    "body": {
                        "stackFrames": frames,
                        "totalFrames": total
                    }
                }));
            }
            "scopes" => {
                let frame_id = args.get("frameId").and_then(Value::as_u64).unwrap_or(0);
                let decoded_tid = frame_id >> 16;
                let vars_ref = if decoded_tid > 0 {
                    frame_id
                } else {
                    (self.thread_id_of(self.target_pid) << 16) | 1
                };
                let seq = self.next_seq();
                out.push(json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": true,
                    "command": cmd,
                    "body": {
                        "scopes": [
                            { "name": "Registers & state", "variablesReference": vars_ref, "expensive": false }
                        ]
                    }
                }));
            }
            "variables" => {
                let vars_ref = args
                    .get("variablesReference")
                    .and_then(Value::as_u64)
                    .filter(|&v| v > 0);
                let (pid, frame_idx) = match vars_ref {
                    Some(v) if (v >> 16) > 0 => {
                        let tid = v >> 16;
                        let low = (v & 0xFFFF) as usize;
                        let frame_idx = if (low & 0x8000) != 0 {
                            None
                        } else {
                            Some(low.saturating_sub(1))
                        };
                        (
                            self.resolve_pid_for_thread(Some(tid)).or(self.target_pid),
                            frame_idx,
                        )
                    }
                    Some(raw_tid) => (
                        self.resolve_pid_for_thread(Some(raw_tid))
                            .or(self.target_pid),
                        Some(0),
                    ),
                    None => (self.target_pid, Some(0)),
                };
                let vars = match frame_idx {
                    Some(idx) => self.collect_dap_variables(pid, idx),
                    None => Vec::new(),
                };
                let seq = self.next_seq();
                out.push(json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": true,
                    "command": cmd,
                    "body": { "variables": vars }
                }));
            }
            "stepBack" | "reverseContinue" => {
                let want_bp = cmd == "reverseContinue";
                let restored = self.restore_previous_dap_checkpoint(want_bp);
                let seq = self.next_seq();
                out.push(json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": restored.is_ok(),
                    "command": cmd,
                    "message": restored.err().map_or(Value::Null, |m| json!(m))
                }));
                if restored.is_ok() {
                    let ev_seq = self.next_seq();
                    out.push(json!({
                        "seq": ev_seq,
                        "type": "event",
                        "event": "stopped",
                        "body": {
                            "reason": if self.dap_turn_cursor == 0 {
                                "entry"
                            } else if want_bp {
                                "breakpoint"
                            } else {
                                "step"
                            },
                            "threadId": self.thread_id_of(self.target_pid),
                            "allThreadsStopped": self.freeze_scope == FreezeScope::Node
                        }
                    }));
                }
            }
            "disconnect" | "terminate" => {
                let seq = self.next_seq();
                out.push(json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": true,
                    "command": cmd
                }));
                return (out, true);
            }
            _ => {
                let seq = self.next_seq();
                out.push(json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": false,
                    "command": cmd,
                    "message": format!("unsupported_dap_command:{cmd}")
                }));
            }
        }
        (out, false)
    }

    fn capture_dap_slice_checkpoint(&mut self, is_breakpoint_stop: bool) {
        let shard = &self.cluster.shards[0];
        let mut in_place_valid = !shard.has_pending_inbox_work() && !shard.has_pending_outbox();
        let mut actors = Vec::new();
        if in_place_valid {
            for (slot_idx, slot_opt) in shard.slots.iter().enumerate() {
                if let Some(actor) = slot_opt.as_ref() {
                    if let Some(cp) = actor.capture_slice_checkpoint() {
                        actors.push((slot_idx as u32, cp));
                    } else {
                        in_place_valid = false;
                        actors.clear();
                        break;
                    }
                }
            }
            if actors.is_empty() {
                in_place_valid = false;
            }
        }
        if !in_place_valid && !is_breakpoint_stop {
            return;
        }
        let world_fingerprint = self.cluster.dir.world_state_fingerprint();
        if let Some(last) = self.dap_checkpoints.last_mut()
            && last.turn == self.dap_turn_cursor
        {
            last.is_breakpoint |= is_breakpoint_stop;
            last.in_place_valid = in_place_valid;
            last.world_fingerprint = world_fingerprint;
            last.run_queue = shard.run_queue.clone();
            last.timer_wheel = shard.timer_wheel.clone();
            last.actors = actors;
            return;
        }
        if self.dap_checkpoints.len() >= 128 {
            self.dap_checkpoints.remove(1);
        }
        self.dap_checkpoints.push(DapSliceCheckpoint {
            turn: self.dap_turn_cursor,
            is_breakpoint: is_breakpoint_stop,
            in_place_valid,
            world_fingerprint,
            run_queue: shard.run_queue.clone(),
            timer_wheel: shard.timer_wheel.clone(),
            actors,
        });
    }

    fn thaw_dap_suspensions(&mut self) {
        thaw_cluster(&mut self.cluster);
        self.active_leases.clear();
    }

    /// Rewinds to an earlier checkpoint in place when its world still matches, or by
    /// replaying the launched call on a staged cluster. History, leases, target and
    /// cluster change only once a rewind has succeeded; a replay that cannot reach
    /// the checkpoint leaves the live session as it was.
    fn restore_previous_dap_checkpoint(
        &mut self,
        breakpoint_only: bool,
    ) -> Result<(), &'static str> {
        let cur = self.dap_turn_cursor;
        let idx = self
            .dap_checkpoints
            .iter()
            .enumerate()
            .rev()
            .find(|(_, cp)| cp.turn < cur && (!breakpoint_only || cp.is_breakpoint))
            .map(|(i, _)| i)
            .or_else(|| (!self.dap_checkpoints.is_empty() && cur > 0).then_some(0))
            .ok_or("at_initial_checkpoint")?;
        let cp = self.dap_checkpoints[idx].clone();

        // The checkpoint's world fingerprint was taken with its leases active,
        // so the registry is cleared before it is compared.
        for lease in self.cluster.dir.debug_freezes.active_leases() {
            let _ = self.cluster.dir.debug_freezes.thaw_lease(lease.lease_id);
        }

        let can_restore_in_place = cp.in_place_valid
            && self.cluster.dir.world_state_fingerprint() == cp.world_fingerprint
            && !self.cluster.shards[0].has_pending_inbox_work()
            && !self.cluster.shards[0].has_pending_outbox()
            && self.cluster.shards[0]
                .slots
                .iter()
                .filter(|o| o.is_some())
                .count()
                == cp.actors.len()
            && cp.actors.iter().all(|(slot_idx, actor_cp)| {
                self.cluster.shards[0]
                    .slots
                    .get(*slot_idx as usize)
                    .and_then(Option::as_ref)
                    .is_some_and(|a| a.hot.pid == actor_cp.hot.pid)
            });

        if can_restore_in_place {
            let cs = Arc::clone(&self.code_server);
            let shard = &mut self.cluster.shards[0];
            shard.run_queue = cp.run_queue.clone();
            shard.timer_wheel = cp.timer_wheel.clone();
            let all_ok = cp.actors.iter().all(|(slot_idx, actor_cp)| {
                match shard.slots.get_mut(*slot_idx as usize) {
                    Some(Some(actor)) => actor
                        .restore_slice_checkpoint(actor_cp, |mid| cs.get_arc_by_id(mid).cloned()),
                    _ => true,
                }
            });
            if all_ok {
                self.commit_rewind(idx, cp.turn);
                return Ok(());
            }
        }

        // Stage the replay: the live cluster is replaced only when it reaches the turn.
        let spec = self.launch_spec.clone().ok_or("replay_unavailable")?;
        let mut staged = SimCluster::with_code_and_atoms(
            1,
            1,
            Arc::clone(&self.code_server),
            Arc::clone(&self.atoms),
        );
        let pid = spawn_debuggee(&mut staged, &spec);
        let mut turns = 0;
        while turns < cp.turn {
            thaw_cluster(&mut staged);
            if !staged.step_one_cluster_turn(1_000) {
                break;
            }
            turns += 1;
        }
        // Replay is deterministic; a run that goes quiet early did not reach the
        // checkpoint, so it is not a restore.
        if turns != cp.turn {
            return Err("replay_diverged");
        }
        self.cluster = staged;
        self.target_pid = Some(pid);
        self.commit_rewind(idx, cp.turn);
        Ok(())
    }

    fn commit_rewind(&mut self, checkpoint_idx: usize, turn: usize) {
        self.dap_checkpoints.truncate(checkpoint_idx + 1);
        self.active_leases.clear();
        self.dap_turn_cursor = turn;
    }

    /// Steps until a breakpoint freezes a process, the program ends, or the budget
    /// is spent, and reports which of those happened. A freeze the client asked for
    /// with `pause` was already reported by that request.
    fn step_and_emit_stop(&mut self, out: &mut Vec<Value>) {
        /// Turns one request may run; one more turn tells whether the program ended on the last.
        const STEP_BUDGET: usize = 10_000;
        let mut quiescent = false;
        for _ in 0..=STEP_BUDGET {
            if self.cluster.dir.debug_freezes.has_active_leases() {
                break;
            }
            if !self.cluster.step_one_cluster_turn(1_000) {
                quiescent = true;
                break;
            }
            self.dap_turn_cursor += 1;
            if self.dap_turn_cursor.is_multiple_of(16) {
                self.capture_dap_slice_checkpoint(false);
            }
        }
        let hit = self
            .cluster
            .dir
            .debug_freezes
            .active_leases()
            .into_iter()
            .find(|l| !self.active_leases.contains(&l.lease_id));
        let (event, body) = if let Some(lease) = hit {
            self.capture_dap_slice_checkpoint(true);
            let frozen = lease.frozen_pids.first().copied();
            (
                "stopped",
                json!({
                    "reason": "breakpoint",
                    "threadId": self.thread_id_of(frozen),
                    "allThreadsStopped": self.freeze_scope == FreezeScope::Node
                }),
            )
        } else if self.cluster.dir.debug_freezes.has_active_leases() {
            return;
        } else if quiescent {
            ("terminated", Value::Null)
        } else {
            (
                "stopped",
                json!({
                    "reason": "pause",
                    "description": "step budget exhausted",
                    "threadId": self.thread_id_of(self.target_pid),
                    "allThreadsStopped": false
                }),
            )
        };
        let seq = self.next_seq();
        let mut ev = json!({ "seq": seq, "type": "event", "event": event });
        if !body.is_null() {
            ev["body"] = body;
        }
        out.push(ev);
    }

    /// Assigns a stable positive DAP `threadId` to `pid` that never shifts when
    /// other processes exit.
    fn assign_thread_id(&mut self, pid: RawWord) -> u64 {
        if let Some(&id) = self.pid_to_thread_id.get(&pid) {
            return id;
        }
        let id = self.next_thread_id;
        self.next_thread_id = self.next_thread_id.saturating_add(1);
        self.pid_to_thread_id.insert(pid, id);
        self.thread_id_to_pid.insert(id, pid);
        id
    }

    /// The stable `threads` id of `pid`, or `1` when absent.
    fn thread_id_of(&mut self, pid: Option<RawWord>) -> u64 {
        match pid {
            Some(p) => self.assign_thread_id(p),
            None => 1,
        }
    }

    fn resolve_pid_for_thread(&self, thread_id: Option<u64>) -> Option<RawWord> {
        let tid = thread_id?;
        self.thread_id_to_pid.get(&tid).copied()
    }

    /// Snapshot of a BEAM actor's call depth, module atom, source location, and
    /// PC for step-over (`next`) tracking.
    fn beam_step_state(&self, pid: RawWord) -> Option<BeamStepState> {
        let shard = &self.cluster.shards[0];
        let slot_idx = shard.local_index(pid)?;
        let actor = shard.slots.get(slot_idx as usize)?.as_ref()?;
        if let dreamvm_core_actor::ExecutionHome::Beam(ref beam) = actor.exec.home {
            let depth = beam.call_frames.len();
            let cur_mod = shard
                .code_server
                .get_by_id(beam.active_mod_id)
                .unwrap_or(&beam.module);
            let loc = cur_mod
                .function_containing_pc(actor.hot.pc)
                .and_then(|f| cur_mod.location_at_pc(actor.hot.pc, f.func_info_pc))
                .map(|(fl, ln)| (fl.to_owned(), ln));
            Some(BeamStepState {
                depth,
                mod_atom: cur_mod.name_atom,
                loc,
                pc: actor.hot.pc,
            })
        } else {
            None
        }
    }

    /// Collect candidate modules (current frame + caller frames) for temporary
    /// CoW step-over line breakpoints.
    fn step_candidate_modules(&self, pid: RawWord) -> Vec<u32> {
        let mut mods = Vec::new();
        let shard = &self.cluster.shards[0];
        let Some(slot_idx) = shard.local_index(pid) else {
            return mods;
        };
        let Some(Some(actor)) = shard.slots.get(slot_idx as usize) else {
            return mods;
        };
        if let dreamvm_core_actor::ExecutionHome::Beam(ref beam) = actor.exec.home {
            let cur_mod = shard
                .code_server
                .get_by_id(beam.active_mod_id)
                .unwrap_or(&beam.module);
            mods.push(cur_mod.name_atom);
            for cf in beam.call_frames.iter().rev() {
                if cf.ret_dst == dreamvm_core_code::CALL_FRAME_BEAM_MARKER
                    && let Some(cm) = shard.code_server.get_by_id(cf.caller_mod_id)
                    && !mods.contains(&cm.name_atom)
                {
                    mods.push(cm.name_atom);
                }
            }
        }
        mods
    }

    /// Executes DAP `next` (step over): temporarily arms CoW line breakpoints on
    /// executable lines of the current and caller modules, advances until
    /// `step_pid` reaches a different source line at `depth <= start_depth` (or
    /// hits a user breakpoint / terminates), and cleans up temporary breakpoints.
    fn step_over_and_emit_stop(
        &mut self,
        step_pid: Option<RawWord>,
        start_state: Option<BeamStepState>,
        out: &mut Vec<Value>,
    ) {
        const NEXT_STEP_BUDGET: usize = 10_000;
        let Some((
            start_pid,
            BeamStepState {
                depth: start_depth,
                mod_atom: start_mod,
                loc: start_loc,
                pc: start_pc,
            },
        )) = step_pid.zip(start_state)
        else {
            self.step_and_emit_stop(out);
            return;
        };

        // Arm temporary CoW line breakpoints on other executable lines in the
        // current module and caller modules so straight-line execution stops at
        // the next line even without an intervening reduction yield.
        let mut temp_bp_guard = TempBreakpointGuard::new(Arc::clone(&self.code_server));
        let start_line = start_loc.as_ref().map(|(_, ln)| *ln);
        for mod_atom in self.step_candidate_modules(start_pid) {
            let exec_lines = self
                .code_server
                .get_active(mod_atom)
                .map(|m| m.executable_lines())
                .unwrap_or_default();
            for line in exec_lines {
                if mod_atom == start_mod && Some(line) == start_line {
                    continue;
                }
                if self
                    .user_breakpoints
                    .get(&mod_atom)
                    .is_some_and(|set| set.contains(&line))
                {
                    continue;
                }
                if let Ok(vline) = self
                    .code_server
                    .set_cow_line_breakpoint(mod_atom, line, true)
                    && !self
                        .user_breakpoints
                        .get(&mod_atom)
                        .is_some_and(|set| set.contains(&vline))
                {
                    temp_bp_guard.push(mod_atom, vline);
                }
            }
        }

        let mut quiescent = false;
        let mut stop_reason: Option<(&'static str, Option<RawWord>)> = None;

        for _ in 0..=NEXT_STEP_BUDGET {
            if let Some(reason) =
                self.inspect_step_over_leases(start_pid, start_depth, start_mod, &start_loc)
            {
                stop_reason = Some(reason);
                break;
            }

            if !self.cluster.step_one_cluster_turn(1_000) {
                quiescent = true;
                break;
            }
            self.dap_turn_cursor += 1;
            if self.dap_turn_cursor.is_multiple_of(16) {
                self.capture_dap_slice_checkpoint(false);
            }

            if let Some(reason) =
                self.inspect_step_over_leases(start_pid, start_depth, start_mod, &start_loc)
            {
                stop_reason = Some(reason);
                break;
            }

            match self.beam_step_state(start_pid) {
                Some(BeamStepState {
                    depth,
                    mod_atom: cur_mod,
                    loc,
                    pc,
                }) if depth <= start_depth => {
                    let moved = cur_mod != start_mod
                        || match (&start_loc, &loc) {
                            (Some(s), Some(c)) => c != s,
                            (None, Some(_)) | (Some(_), None) => true,
                            (None, None) => pc != start_pc,
                        };
                    if moved {
                        stop_reason = Some(("step", Some(start_pid)));
                        break;
                    }
                }
                None => {
                    if self.cluster.dir.all_live_pids().is_empty() {
                        quiescent = true;
                    } else {
                        stop_reason = Some(("step", Some(start_pid)));
                    }
                    break;
                }
                _ => {}
            }
        }

        drop(temp_bp_guard);

        let (event, body) = if let Some((reason, pid)) = stop_reason {
            self.capture_dap_slice_checkpoint(true);
            let tid = self.thread_id_of(pid);
            (
                "stopped",
                json!({
                    "reason": reason,
                    "threadId": tid,
                    "allThreadsStopped": reason == "breakpoint" && self.freeze_scope == FreezeScope::Node
                }),
            )
        } else if self.cluster.dir.debug_freezes.has_active_leases() {
            return;
        } else if quiescent {
            ("terminated", Value::Null)
        } else {
            let tid = self.thread_id_of(Some(start_pid));
            (
                "stopped",
                json!({
                    "reason": "pause",
                    "description": "step budget exhausted",
                    "threadId": tid,
                    "allThreadsStopped": false
                }),
            )
        };
        let seq = self.next_seq();
        let mut ev = json!({ "seq": seq, "type": "event", "event": event });
        if !body.is_null() {
            ev["body"] = body;
        }
        out.push(ev);
    }

    fn is_user_breakpoint_at(&self, mod_atom: u32, loc: &Option<(String, u32)>) -> bool {
        loc.as_ref().is_some_and(|(_, ln)| {
            self.user_breakpoints
                .get(&mod_atom)
                .is_some_and(|set| set.contains(ln))
        })
    }

    /// Inspect newly-active freeze leases during `next` (step-over).
    ///
    /// - If another PID `p2 != start_pid` hit a user breakpoint, stop on
    ///   `"breakpoint"` for `p2` instead of thawing it.
    /// - If `p2 != start_pid` hit only a temporary step-over breakpoint, thaw
    ///   that lease so `start_pid` keeps stepping.
    /// - If `start_pid` froze, stop on `"breakpoint"` for user breakpoints,
    ///   `"step"` once `depth <= start_depth` at a different source location,
    ///   or thaw when a temporary breakpoint fired inside a deeper callee.
    fn inspect_step_over_leases(
        &mut self,
        start_pid: RawWord,
        start_depth: usize,
        start_mod: u32,
        start_loc: &Option<(String, u32)>,
    ) -> Option<(&'static str, Option<RawWord>)> {
        loop {
            let lease = self
                .cluster
                .dir
                .debug_freezes
                .active_leases()
                .into_iter()
                .find(|l| !self.active_leases.contains(&l.lease_id))?;
            let frozen_pid = lease.frozen_pids.first().copied();
            if let Some(p2) = frozen_pid
                && p2 != start_pid
            {
                if let Some(st) = self.beam_step_state(p2) {
                    if self.is_user_breakpoint_at(st.mod_atom, &st.loc) {
                        return Some(("breakpoint", Some(p2)));
                    }
                    // `p2` only hit a temporary step-over breakpoint: thaw `p2` and keep stepping.
                    thaw_single_lease(&mut self.cluster, lease.lease_id);
                    continue;
                }
                return Some(("breakpoint", Some(p2)));
            }
            if let Some(BeamStepState {
                depth,
                mod_atom: cur_mod,
                loc,
                pc: _,
            }) = self.beam_step_state(start_pid)
            {
                if self.is_user_breakpoint_at(cur_mod, &loc) {
                    return Some(("breakpoint", Some(start_pid)));
                }
                if depth <= start_depth && (cur_mod != start_mod || &loc != start_loc) {
                    return Some(("step", Some(start_pid)));
                }
                thaw_single_lease(&mut self.cluster, lease.lease_id);
                continue;
            }
            return Some(("breakpoint", frozen_pid));
        }
    }

    fn collect_dap_stack_frames(&self, pid: Option<RawWord>, tid: u64) -> Vec<Value> {
        let mut frames = Vec::new();
        let Some(pid) = pid else {
            return frames;
        };
        let shard = &self.cluster.shards[0];
        let Some(slot_idx) = shard.local_index(pid) else {
            return frames;
        };
        let Some(Some(actor)) = shard.slots.get(slot_idx as usize) else {
            return frames;
        };
        // Low 16 bits encode `(beam_frame_idx + 1)` for live BEAM frames (`1` = active
        // frame, `2..=0x7fff` = caller frames matching `beam.call_frames` in reverse), and
        // `0x8000 | synth_idx` for synthetic shadow/boundary frames without live Y slots.
        let mut next_synth_id = (tid << 16) | 0x8000;
        if let dreamvm_core_actor::ExecutionHome::Beam(ref beam) = actor.exec.home {
            let cur_mod = shard
                .code_server
                .get_by_id(beam.active_mod_id)
                .unwrap_or(&beam.module);
            if let Some(f) = cur_mod.function_containing_pc(actor.hot.pc) {
                let loc = cur_mod.location_at_pc(actor.hot.pc, f.func_info_pc);
                frames.push(json!({
                    "id": (tid << 16) | 1,
                    "name": format!(
                        "{}:{}/{}",
                        self.atoms.resolve(cur_mod.name_atom).unwrap_or_default(),
                        self.atoms.resolve(f.fun_atom).unwrap_or_default(),
                        f.arity
                    ),
                    "source": loc.map(|(fl, _)| json!({ "name": fl, "path": fl })),
                    "line": loc.map_or(0, |(_, ln)| ln),
                    "column": 1
                }));
            }
            if let Some(ring) = actor
                .exec
                .cold_suspended
                .as_deref()
                .and_then(|c| c.shadow_ring.as_deref())
            {
                let (head, dropped, tail) = ring.ordered_frames();
                for sf in tail.into_iter().rev() {
                    frames.push(self.format_shadow_dap_frame(&mut next_synth_id, sf));
                }
                if dropped > 0 {
                    frames.push(json!({
                        "id": next_synth_id,
                        "name": format!("[elided gap: {dropped} frames]"),
                        "line": 0,
                        "column": 0,
                        "presentationHint": "label"
                    }));
                    next_synth_id += 1;
                }
                for sf in head.into_iter().rev() {
                    frames.push(self.format_shadow_dap_frame(&mut next_synth_id, sf));
                }
            }
            let total_call_frames = beam.call_frames.len();
            for (idx, cf) in beam.call_frames.iter().enumerate().rev() {
                if cf.ret_dst == dreamvm_core_code::CALL_FRAME_BEAM_MARKER {
                    let cpc = cf.ret_pc.saturating_sub(1);
                    if let Some(cm) = shard.code_server.get_by_id(cf.caller_mod_id)
                        && let Some(fd) = cm.function_containing_pc(cpc)
                    {
                        let loc = cm.location_at_pc(cpc, fd.func_info_pc);
                        let beam_frame_idx = total_call_frames - idx;
                        let frame_id = if beam_frame_idx < 0x7fff {
                            (tid << 16) | ((beam_frame_idx as u64) + 1)
                        } else {
                            let id = next_synth_id;
                            next_synth_id += 1;
                            id
                        };
                        frames.push(json!({
                            "id": frame_id,
                            "name": format!(
                                "{}:{}/{}",
                                self.atoms.resolve(cm.name_atom).unwrap_or_default(),
                                self.atoms.resolve(fd.fun_atom).unwrap_or_default(),
                                fd.arity
                            ),
                            "source": loc.map(|(fl, _)| json!({ "name": fl, "path": fl })),
                            "line": loc.map_or(0, |(_, ln)| ln),
                            "column": 1
                        }));
                    }
                }
            }
        }
        if let Some(cold) = actor.exec.cold_suspended.as_deref() {
            for frame in cold.caller_frames.iter().rev() {
                match frame {
                    dreamvm_core_actor::ParkedActivation::Native(pna) => {
                        let bm = pna.boundary_marker();
                        frames.push(json!({
                            "id": next_synth_id,
                            "name": format!(
                                "[boundary:{}] {}:{}/{}",
                                bm.kind.as_str(),
                                self.atoms.resolve(bm.mod_atom).unwrap_or_default(),
                                self.atoms.resolve(bm.fun_atom).unwrap_or_default(),
                                bm.arity
                            ),
                            "line": 0,
                            "column": 0,
                            "presentationHint": "subtle"
                        }));
                        next_synth_id += 1;
                    }
                    dreamvm_core_actor::ParkedActivation::Beam(pba) => {
                        let outer_mod = shard
                            .code_server
                            .get_by_id(pba.beam.active_mod_id)
                            .unwrap_or(&pba.beam.module);
                        if matches!(
                            pba.call_site.completion,
                            dreamvm_core_actor::CallSiteCompletion::NextInsn { .. }
                        ) {
                            let cm = shard
                                .code_server
                                .get_by_id(pba.call_site.caller_mod_id)
                                .unwrap_or(outer_mod);
                            if let Some(fd) = cm.function_containing_pc(pba.call_site.call_pc) {
                                let loc = cm.location_at_pc(pba.call_site.call_pc, fd.func_info_pc);
                                frames.push(json!({
                                    "id": next_synth_id,
                                    "name": format!(
                                        "{}:{}/{}",
                                        self.atoms.resolve(cm.name_atom).unwrap_or_default(),
                                        self.atoms.resolve(fd.fun_atom).unwrap_or_default(),
                                        fd.arity
                                    ),
                                    "source": loc.map(|(fl, _)| json!({ "name": fl, "path": fl })),
                                    "line": loc.map_or(0, |(_, ln)| ln),
                                    "column": 1
                                }));
                                next_synth_id += 1;
                            }
                        }
                        for cf in pba.beam.call_frames.iter().rev() {
                            if cf.ret_dst == dreamvm_core_code::CALL_FRAME_BEAM_MARKER {
                                let cpc = cf.ret_pc.saturating_sub(1);
                                let cm_opt =
                                    shard.code_server.get_by_id(cf.caller_mod_id).or_else(|| {
                                        (cf.caller_mod_id == pba.beam.active_mod_id)
                                            .then_some(outer_mod)
                                    });
                                if let Some(cm) = cm_opt
                                    && let Some(fd) = cm.function_containing_pc(cpc)
                                {
                                    let loc = cm.location_at_pc(cpc, fd.func_info_pc);
                                    frames.push(json!({
                                        "id": next_synth_id,
                                        "name": format!(
                                            "{}:{}/{}",
                                            self.atoms.resolve(cm.name_atom).unwrap_or_default(),
                                            self.atoms.resolve(fd.fun_atom).unwrap_or_default(),
                                            fd.arity
                                        ),
                                        "source": loc.map(|(fl, _)| json!({ "name": fl, "path": fl })),
                                        "line": loc.map_or(0, |(_, ln)| ln),
                                        "column": 1
                                    }));
                                    next_synth_id += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        frames
    }

    fn format_shadow_dap_frame(
        &self,
        next_id: &mut u64,
        sf: dreamvm_core_actor::ShadowFrame,
    ) -> Value {
        let id = *next_id;
        *next_id += 1;
        let m_s = self.atoms.resolve(sf.module_atom).unwrap_or_default();
        let f_s = self.atoms.resolve(sf.fun_atom).unwrap_or_default();
        // Resolve the generation the frame recorded, not whichever one is active now.
        let loc = self.cluster.shards[0]
            .code_server
            .get_by_id(sf.mod_id())
            .and_then(|m| {
                let fd = m.function_containing_pc(sf.insn_pc)?;
                m.location_at_pc(sf.insn_pc, fd.func_info_pc)
                    .map(|(fl, ln)| (fl.to_owned(), ln))
            });
        let label = if sf.repeat > 1 {
            format!("[elided] {m_s}:{f_s}/{} x{}", sf.arity, sf.repeat)
        } else {
            format!("[elided] {m_s}:{f_s}/{}", sf.arity)
        };
        json!({
            "id": id,
            "name": label,
            "source": loc.as_ref().map(|(fl, _)| json!({ "name": fl, "path": fl })),
            "line": loc.map_or(0, |(_, ln)| ln),
            "column": 1,
            "presentationHint": "subtle"
        })
    }

    fn render_dap_word(&self, actor: &dreamvm_core_actor::Actor, w: RawWord) -> String {
        actor
            .exec
            .heap
            .with_turn_read(w, |read, _| {
                dreamvm_core_heap::term_printer::render_term(
                    read,
                    &self.atoms,
                    None,
                    w,
                    32,
                    Some(256),
                )
                .ok()
                .map(|bytes| bytes.iter().map(|&b| char::from(b)).collect::<String>())
            })
            .flatten()
            .unwrap_or_else(|| {
                if let Some(n) = w.as_small() {
                    n.to_string()
                } else if let Some(a) = w.as_atom() {
                    self.atoms.resolve(a).unwrap_or_else(|| format!("atom#{a}"))
                } else if w.is_nil() {
                    "[]".to_owned()
                } else {
                    "#Term<>".to_owned()
                }
            })
    }

    fn collect_dap_variables(&self, pid: Option<RawWord>, frame_idx: usize) -> Vec<Value> {
        let mut out = Vec::new();
        let Some(pid) = pid else {
            return out;
        };
        let shard = &self.cluster.shards[0];
        let Some(slot_idx) = shard.local_index(pid) else {
            return out;
        };
        let Some(Some(actor)) = shard.slots.get(slot_idx as usize) else {
            return out;
        };
        if frame_idx == 0 {
            for (i, &w) in actor.hot.x.iter().enumerate() {
                if !w.is_nil() {
                    out.push(json!({
                        "name": format!("X{i}"),
                        "value": self.render_dap_word(actor, w),
                        "variablesReference": 0
                    }));
                }
            }
            for (i, &w) in actor.exec.x_ext.iter().enumerate() {
                if !w.is_nil() {
                    out.push(json!({
                        "name": format!("X{}", actor.hot.x.len() + i),
                        "value": self.render_dap_word(actor, w),
                        "variablesReference": 0
                    }));
                }
            }
        }
        fn push_beam_y_frames<'a>(
            beam: &'a dreamvm_core_actor::BeamHome,
            include_top: bool,
            dst: &mut Vec<(&'a [RawWord], usize, usize)>,
        ) {
            let top = beam.saved_words.len();
            let mut base = 0usize;
            let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(beam.call_frames.len() + 1);
            for cf in &beam.call_frames {
                let end = (cf.saved_base as usize).clamp(base, top);
                if cf.ret_dst == dreamvm_core_code::CALL_FRAME_BEAM_MARKER {
                    ranges.push((base, end));
                }
                base = end;
            }
            if include_top {
                ranges.push((base, top));
            }
            for (b, e) in ranges.into_iter().rev() {
                dst.push((&beam.saved_words, b, e));
            }
        }
        let mut y_frames_newest_first: Vec<(&[RawWord], usize, usize)> = Vec::new();
        if let dreamvm_core_actor::ExecutionHome::Beam(ref beam) = actor.exec.home {
            push_beam_y_frames(beam, true, &mut y_frames_newest_first);
        }
        if let Some(cold) = actor.exec.cold_suspended.as_deref() {
            for frame in cold.caller_frames.iter().rev() {
                match frame {
                    dreamvm_core_actor::ParkedActivation::Native(_) => {
                        y_frames_newest_first.push((&[], 0, 0));
                    }
                    dreamvm_core_actor::ParkedActivation::Beam(pba) => {
                        let include_top = matches!(
                            pba.call_site.completion,
                            dreamvm_core_actor::CallSiteCompletion::NextInsn { .. }
                        );
                        push_beam_y_frames(&pba.beam, include_top, &mut y_frames_newest_first);
                    }
                }
            }
        }
        let mapped_idx = if frame_idx >= 10_000 {
            let active_beam_count = match &actor.exec.home {
                dreamvm_core_actor::ExecutionHome::Beam(beam) => {
                    1 + beam
                        .call_frames
                        .iter()
                        .filter(|cf| cf.ret_dst == dreamvm_core_code::CALL_FRAME_BEAM_MARKER)
                        .count()
                }
                _ => 0,
            };
            active_beam_count + (frame_idx - 10_000)
        } else {
            frame_idx
        };
        if let Some(&(saved, frame_base, frame_end)) = y_frames_newest_first.get(mapped_idx) {
            for y_idx in 0..frame_end.saturating_sub(frame_base) {
                let w = saved[frame_end - 1 - y_idx];
                out.push(json!({
                    "name": format!("Y{y_idx}"),
                    "value": self.render_dap_word(actor, w),
                    "variablesReference": 0
                }));
            }
        }
        if frame_idx == 0
            && let Some(cold) = actor.exec.cold_suspended.as_deref()
        {
            if let Some(ct) = cold.causal_token.as_deref() {
                out.push(json!({
                    "name": "CausalToken",
                    "value": format!("context_id=0x{:016x} serial={}", ct.context_id, ct.serial),
                    "variablesReference": 0
                }));
            }
            if let Some(lin) = cold.state_lineage.as_deref() {
                out.push(json!({
                    "name": "StateLineageTransitions",
                    "value": lin.total_transitions().to_string(),
                    "variablesReference": 0
                }));
            }
        }
        out
    }
}

/// Longest accepted DAP header line, `Content-Length: N` included.
const MAX_DAP_HEADER_LINE_BYTES: u64 = 8 * 1024;
/// Most header lines accepted before the blank line that ends a DAP frame header.
const MAX_DAP_HEADER_LINES: usize = 64;

/// Reads one DAP `Content-Length: N\r\n\r\n` JSON frame. The header is bounded in line length and
/// line count, and the body in size, before anything is allocated for it.
pub(crate) fn read_dap_frame(reader: &mut impl BufRead) -> std::io::Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    let mut header_lines = 0usize;
    loop {
        line.clear();
        let n = reader
            .by_ref()
            .take(MAX_DAP_HEADER_LINE_BYTES + 1)
            .read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        if n as u64 > MAX_DAP_HEADER_LINE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("DAP header line exceeds {MAX_DAP_HEADER_LINE_BYTES} bytes"),
            ));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        header_lines += 1;
        if header_lines > MAX_DAP_HEADER_LINES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("DAP header has more than {MAX_DAP_HEADER_LINES} lines"),
            ));
        }
        if let Some(rest) = trimmed
            .strip_prefix("Content-Length:")
            .or_else(|| trimmed.strip_prefix("content-length:"))
        {
            content_length = rest.trim().parse::<usize>().ok();
        }
    }
    let Some(len) = content_length else {
        return Ok(None);
    };
    if len > 16 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "DAP frame exceeds 16 MiB limit",
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    let val: Value = serde_json::from_slice(&buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    Ok(Some(val))
}

/// Writes one DAP `Content-Length: N\r\n\r\n` JSON frame.
pub(crate) fn write_dap_frame(writer: &mut impl Write, payload: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(payload)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())?;
    writer.write_all(&body)?;
    writer.flush()
}

fn serve_dap_stream(
    mut reader: impl BufRead,
    mut writer: impl Write,
    session: &mut DapSession,
) -> std::io::Result<()> {
    while let Some(req) = read_dap_frame(&mut reader)? {
        let (frames, should_exit) = session.handle_dap_request(&req);
        for f in &frames {
            write_dap_frame(&mut writer, f)?;
        }
        if should_exit {
            break;
        }
    }
    Ok(())
}

fn run_dap_server(
    listen: Option<SocketAddr>,
    freeze_scope: FreezeScope,
    lease_ms: u64,
    dev_mode: bool,
    beam_paths: &[PathBuf],
) -> ExitCode {
    if freeze_scope == FreezeScope::Node && !dev_mode {
        eprintln!(
            "dreamvm debug dap: --freeze-scope node requires --dev-mode (+D); use --freeze-scope process or tree"
        );
        return ExitCode::from(crate::EXIT_USAGE);
    }
    let mut session = DapSession::new(freeze_scope, lease_ms, dev_mode, beam_paths);
    if let Some(addr) = listen {
        let is_loopback = match addr.ip() {
            IpAddr::V4(v4) => v4.is_loopback(),
            IpAddr::V6(v6) => v6.is_loopback(),
        };
        if !is_loopback {
            eprintln!("dreamvm debug dap: refusing non-loopback bind {addr} (use 127.0.0.1:PORT)");
            return ExitCode::from(crate::EXIT_USAGE);
        }
        let listener = match TcpListener::bind(addr) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("dreamvm debug dap: bind {addr} failed: {e}");
                return ExitCode::from(crate::EXIT_LOAD_ERROR);
            }
        };
        let Ok((stream, _)) = listener.accept() else {
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        };
        let Ok(writer) = stream.try_clone() else {
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        };
        if let Err(e) = serve_dap_stream(BufReader::new(stream), writer, &mut session) {
            eprintln!("dreamvm debug dap: stream error: {e}");
            return ExitCode::from(crate::EXIT_INTERNAL);
        }
    } else {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        if let Err(e) = serve_dap_stream(stdin.lock(), stdout.lock(), &mut session) {
            eprintln!("dreamvm debug dap: stdio error: {e}");
            return ExitCode::from(crate::EXIT_INTERNAL);
        }
    }
    let _ = Read::read(&mut std::io::empty(), &mut []);
    ExitCode::from(crate::EXIT_SUCCESS)
}

fn format_inspection_json(engine: &SimReplayEngine) -> Value {
    // The engine only stores focus on nodes of its own cluster.
    let ins = engine
        .inspect_turn(None)
        .expect("stored replay focus names a node of the cluster");
    json!({
        "turn": ins.turn,
        "total_recorded_turns": ins.total_recorded_turns,
        "virtual_ms": ins.virtual_ms,
        "trace_digest": format!("0x{:016x}", ins.trace_digest),
        "focus_node": ins.focus_node_name,
        "focus_pid": ins.focus_pid.map(format_pid_for_dump),
        "focus_mfa": ins.focus_mfa,
        "stitched_stack": ins.stitched_stack,
        "heap_registers": ins.heap_registers,
        "mailbox_preview": ins.mailbox_preview,
        "causal_token": ins.causal_token.map(|ct| json!({
            "context_id": format!("0x{:016x}", ct.context_id),
            "serial": ct.serial,
            "ingress": ins.causal_ingress,
        })),
        "state_lineage": ins.state_lineage.iter().map(|e| json!({
            "sender_pid": format_pid_for_dump(e.sender_pid),
            "msg_hash": format!("0x{:016x}", e.msg_summary_hash),
            "pre_digest": format!("0x{:016x}", e.pre_state_digest),
            "post_digest": format!("0x{:016x}", e.post_state_digest),
            "ts_ns": e.ts_ns,
        })).collect::<Vec<_>>(),
        "checkpoints_retained": ins.checkpoints_retained,
        "checkpoint_raw_words": ins.checkpoint_raw_words,
        "last_replay_steps": ins.last_replay_steps,
    })
}

fn execute_replay_script_cmd(
    engine: &mut SimReplayEngine,
    raw_cmd: &str,
    max_turns: usize,
) -> Result<Value, String> {
    let parts: Vec<&str> = raw_cmd.split_whitespace().collect();
    let Some(&verb) = parts.first() else {
        return Ok(Value::Null);
    };
    match verb {
        "goto" => {
            let n = parts
                .get(1)
                .ok_or("usage: goto <turn>")?
                .parse::<usize>()
                .map_err(|e| format!("invalid turn: {e}"))?;
            let reached = engine.goto_turn(n)?;
            Ok(json!({
                "action": "goto",
                "turn": reached,
                "replay_steps": engine.last_replay_steps(),
                "inspection": format_inspection_json(engine),
            }))
        }
        "step" | "next" => {
            let k = parts
                .get(1)
                .map_or(Ok(1usize), |s| s.parse::<usize>())
                .map_err(|e| format!("invalid step count: {e}"))?;
            let ran = engine.step_forward(k);
            Ok(json!({
                "action": "step",
                "advanced": ran,
                "turn": engine.cursor_turn(),
                "inspection": format_inspection_json(engine),
            }))
        }
        "step-back" | "back" => {
            let k = parts
                .get(1)
                .map_or(Ok(1usize), |s| s.parse::<usize>())
                .map_err(|e| format!("invalid step-back count: {e}"))?;
            let reached = engine.step_back(k)?;
            Ok(json!({
                "action": "step_back",
                "turn": reached,
                "replay_steps_from_checkpoint": engine.last_replay_steps(),
                "inspection": format_inspection_json(engine),
            }))
        }
        "step-cause" | "cause" => match engine.step_cause(None)? {
            Some(jump) => Ok(json!({
                "action": "step_cause",
                "found": true,
                "recv_turn": jump.recv_turn,
                "recv_node": jump.recv_node_name,
                "recv_pid": format_pid_for_dump(jump.recv_pid),
                "send_turn": jump.send_turn,
                "send_node": jump.send_node_name,
                "sender_pid": format_pid_for_dump(jump.sender_pid),
                "description": jump.description,
                "causal_serial": jump.causal_serial,
                "replay_steps_from_checkpoint": jump.replay_steps_from_checkpoint,
                "inspection": format_inspection_json(engine),
            })),
            None => Ok(json!({
                "action": "step_cause",
                "found": false,
                "turn": engine.cursor_turn(),
            })),
        },
        "inspect" | "status" | "lineage" | "causal" => Ok(json!({
            "action": verb,
            "inspection": format_inspection_json(engine),
        })),
        "branch" => {
            let kind = *parts
                .get(1)
                .ok_or("usage: branch <partition|asymmetric|heal|drop-timers|permute> [args]")?;
            let mutation = match kind {
                "partition" | "asymmetric" => {
                    let spec = *parts
                        .get(2)
                        .ok_or("usage: branch partition <node_a>:<node_b>")?;
                    let (a, b) = spec
                        .split_once(':')
                        .ok_or("expected <node_a>:<node_b> pair")?;
                    CounterfactualMutation::InjectPartition {
                        node_a: a.to_owned(),
                        node_b: b.to_owned(),
                        asymmetric: kind == "asymmetric",
                    }
                }
                "heal" => CounterfactualMutation::HealNetwork,
                "drop-timers" => CounterfactualMutation::DropTimers {
                    node_idx: None,
                    pid: None,
                },
                "permute" => CounterfactualMutation::PermuteRunnableTurns,
                other => return Err(format!("unknown branch mutation {other:?}")),
            };
            let out = engine.fork_counterfactual(mutation, max_turns)?;
            Ok(json!({
                "action": "branch",
                "branched_at_turn": out.branched_at_turn,
                "mutation": out.mutation_description,
                "failure_observed": out.failure_observed,
                "failure_reason": out.failure_reason,
                "turns_executed": out.turns_executed,
                "trace_digest": format!("0x{:016x}", out.trace_digest),
            }))
        }
        other => Err(format!("unknown replay command {other:?}")),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_debug_replay(
    scenario: &Path,
    pa: &[PathBuf],
    turn: Option<usize>,
    flight_seq: Option<u64>,
    step_back: Option<usize>,
    step_cause: bool,
    checkpoint_interval: usize,
    commands: &[String],
    branch_partition: Option<&str>,
    branch_asymmetric: bool,
    branch_drop_timers: bool,
    branch_permute: bool,
    interactive: bool,
    want_json: bool,
) -> ExitCode {
    let bytes = match std::fs::read(scenario) {
        Ok(b) => b,
        Err(e) => {
            eprintln!(
                "dreamvm debug replay: failed reading {}: {e}",
                scenario.display()
            );
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        }
    };
    let art = match read_sim_reproducer(bytes.as_slice()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("dreamvm debug replay: {}: {e}", scenario.display());
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        }
    };
    let mut beam_blobs = match collect_beam_blobs(pa) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("dreamvm debug replay: {e}");
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        }
    };
    beam_blobs.insert(0, dreamvm_host_runtime::DREAMVM_SIM_MODULE_BEAM.to_vec());
    let max_turns = art.max_turns.max(1);
    let mut cfg = ReplayScenarioConfig::new(art.clone(), beam_blobs);
    cfg.checkpoint_interval = checkpoint_interval.max(1);
    let mut engine = match SimReplayEngine::new(cfg) {
        Ok(eng) => eng,
        Err(e) => {
            eprintln!("dreamvm debug replay: {e}");
            return ExitCode::FAILURE;
        }
    };

    // Initial seek: `--flight-seq`, `--turn`, or default to `max_turns`:
    if let Some(seq_target) = flight_seq {
        if let Err(e) = engine.goto_flight_seq(seq_target, max_turns) {
            eprintln!("dreamvm debug replay: {e}");
            return ExitCode::FAILURE;
        }
    } else {
        let initial_target = turn.unwrap_or(max_turns);
        match engine.goto_turn(initial_target) {
            // Without `--turn` the default target is the replay budget, which a scenario that
            // finishes earlier legitimately does not reach.
            Ok(reached) if turn.is_some() && reached != initial_target => {
                let why = match engine.stop_reason() {
                    Some(ReplayStop::IdleAdvanceLimit) => {
                        "the scenario was still waiting on timers or deliveries when the replay \
                         ran out of idle clock advances"
                    }
                    Some(ReplayStop::Quiescent) => {
                        "the scenario went quiescent: nothing is runnable and no timer, \
                         delivery or fault remains"
                    }
                    None => "no further turn could be run",
                };
                eprintln!(
                    "dreamvm debug replay: the replay stopped at turn {reached} before the \
                     requested turn {initial_target}: {why}"
                );
                return ExitCode::FAILURE;
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("dreamvm debug replay: {e}");
                return ExitCode::FAILURE;
            }
        }
    }

    let mut events = Vec::new();
    if let Some(back_k) = step_back {
        match engine.step_back(back_k) {
            Ok(t) => events.push(json!({
                "action": "step_back",
                "turn": t,
                "replay_steps_from_checkpoint": engine.last_replay_steps(),
            })),
            Err(e) => {
                eprintln!("dreamvm debug replay: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    if step_cause {
        match engine.step_cause(None) {
            Ok(Some(jump)) => events.push(json!({
                "action": "step_cause",
                "found": true,
                "recv_turn": jump.recv_turn,
                "recv_node": jump.recv_node_name,
                "recv_pid": format_pid_for_dump(jump.recv_pid),
                "send_turn": jump.send_turn,
                "send_node": jump.send_node_name,
                "sender_pid": format_pid_for_dump(jump.sender_pid),
                "description": jump.description,
                "causal_serial": jump.causal_serial,
                "replay_steps_from_checkpoint": jump.replay_steps_from_checkpoint,
            })),
            Ok(None) => events.push(json!({ "action": "step_cause", "found": false })),
            Err(e) => {
                eprintln!("dreamvm debug replay: {e}");
                return ExitCode::FAILURE;
            }
        }
    }

    let mut branch_outcomes = Vec::new();
    if let Some(pair) = branch_partition {
        let Some((na, nb)) = pair.split_once(':') else {
            eprintln!("dreamvm debug replay: --branch-partition expects <node_a>:<node_b>");
            return ExitCode::from(crate::EXIT_USAGE);
        };
        match engine.fork_counterfactual(
            CounterfactualMutation::InjectPartition {
                node_a: na.to_owned(),
                node_b: nb.to_owned(),
                asymmetric: branch_asymmetric,
            },
            max_turns,
        ) {
            Ok(out) => branch_outcomes.push(json!({
                "branched_at_turn": out.branched_at_turn,
                "mutation": out.mutation_description,
                "failure_observed": out.failure_observed,
                "failure_reason": out.failure_reason,
                "turns_executed": out.turns_executed,
                "trace_digest": format!("0x{:016x}", out.trace_digest),
            })),
            Err(e) => {
                eprintln!("dreamvm debug replay: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    if branch_drop_timers {
        match engine.fork_counterfactual(
            CounterfactualMutation::DropTimers {
                node_idx: None,
                pid: None,
            },
            max_turns,
        ) {
            Ok(out) => branch_outcomes.push(json!({
                "branched_at_turn": out.branched_at_turn,
                "mutation": out.mutation_description,
                "failure_observed": out.failure_observed,
                "failure_reason": out.failure_reason,
                "turns_executed": out.turns_executed,
                "trace_digest": format!("0x{:016x}", out.trace_digest),
            })),
            Err(e) => {
                eprintln!("dreamvm debug replay: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    if branch_permute {
        match engine.fork_counterfactual(CounterfactualMutation::PermuteRunnableTurns, max_turns) {
            Ok(out) => branch_outcomes.push(json!({
                "branched_at_turn": out.branched_at_turn,
                "mutation": out.mutation_description,
                "failure_observed": out.failure_observed,
                "failure_reason": out.failure_reason,
                "turns_executed": out.turns_executed,
                "trace_digest": format!("0x{:016x}", out.trace_digest),
            })),
            Err(e) => {
                eprintln!("dreamvm debug replay: {e}");
                return ExitCode::FAILURE;
            }
        }
    }

    // A failure after the engine has advanced still prints what was gathered up to it.
    let mut failure: Option<(String, u8)> = None;
    'script: for cmd_group in commands {
        for sub in cmd_group
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match execute_replay_script_cmd(&mut engine, sub, max_turns) {
                Ok(val) if !val.is_null() => events.push(val),
                Ok(_) => {}
                Err(e) => {
                    failure = Some((e, crate::EXIT_USAGE));
                    break 'script;
                }
            }
        }
    }

    if interactive && failure.is_none() {
        let stdin = std::io::stdin();
        if let Err(e) = run_interactive_replay(
            &mut engine,
            stdin.lock().lines(),
            max_turns,
            &mut std::io::stdout(),
        ) {
            failure = Some((e, crate::EXIT_INTERNAL));
        }
    }

    let mut summary = json!({
        "scenario": art.scenario,
        "master_seed": format!("0x{:016x}", art.master_seed),
        "cursor_turn": engine.cursor_turn(),
        "inspection": format_inspection_json(&engine),
        "events": events,
        "counterfactual_branches": branch_outcomes,
    });
    if let Some((message, _)) = &failure {
        summary["error"] = json!(message);
    }
    if want_json {
        println!("{}", serde_json::to_string(&summary).unwrap_or_default());
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&summary).unwrap_or_default()
        );
    }
    match failure {
        Some((message, code)) => {
            eprintln!("dreamvm debug replay: {message}");
            ExitCode::from(code)
        }
        None => ExitCode::from(crate::EXIT_SUCCESS),
    }
}

/// Runs the `--interactive` REPL over `lines` until EOF, `quit`, `exit` or `q`. A command that
/// fails is reported and the session goes on; an unreadable input line ends it as an error
/// instead of looking like end of input.
fn run_interactive_replay(
    engine: &mut SimReplayEngine,
    lines: impl Iterator<Item = std::io::Result<String>>,
    max_turns: usize,
    out: &mut impl Write,
) -> Result<(), String> {
    for line in lines {
        let line = line.map_err(|e| format!("cannot read interactive input: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if matches!(trimmed, "quit" | "exit" | "q") {
            break;
        }
        match execute_replay_script_cmd(engine, trimmed, max_turns) {
            Ok(val) => {
                writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&val).unwrap_or_default()
                )
                .map_err(|e| format!("cannot write interactive output: {e}"))?;
            }
            Err(e) => eprintln!("error: {e}"),
        }
    }
    Ok(())
}

/// What `dreamvm debug lineage TARGET` was asked about.
#[derive(Debug, PartialEq, Eq)]
enum LineageTarget<'a> {
    /// An existing snapshot or crashdump file.
    Artifact(&'a Path),
    /// A live process (`<0.42.0>`) or registered name; the command only prints its arming spec.
    Live(&'a str),
}

/// Explicit pid syntax (`<0.42.0>`, exactly three numbers) is a live process whatever the
/// filesystem holds; other angle-bracketed targets are classified as paths. Otherwise an
/// existing file is an artifact. A bare name that is not a file, even one that collides with a
/// directory, is a registered name; only a target spelled like a path (a separator, `.`, `..`, or
/// a `.dump` / `.cbor` extension) reports its missing, unreadable or non-file target instead of
/// being mistaken for a live one.
fn classify_lineage_target(target: &str) -> Result<LineageTarget<'_>, String> {
    if is_pid_syntax(target) {
        return Ok(LineageTarget::Live(target));
    }
    let path = Path::new(target);
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(LineageTarget::Artifact(path)),
        Ok(_) if !looks_like_path(target) => Ok(LineageTarget::Live(target)),
        Ok(_) => Err(format!(
            "{target} exists but is not a file; pass a snapshot or crashdump file, or a process"
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !looks_like_path(target) => {
            Ok(LineageTarget::Live(target))
        }
        Err(e) => Err(format!(
            "cannot read snapshot {target}: {e}; a live process is written as <0.42.0> or its \
             registered name"
        )),
    }
}

/// `<digits.digits.digits>`. Any other angle-bracketed target is a path like any other.
fn is_pid_syntax(target: &str) -> bool {
    let Some(inner) = target.strip_prefix('<').and_then(|t| t.strip_suffix('>')) else {
        return false;
    };
    let mut parts = inner.split('.');
    let numbers = parts
        .by_ref()
        .take(3)
        .filter(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        .count();
    numbers == 3 && parts.next().is_none()
}

fn looks_like_path(target: &str) -> bool {
    target.contains(['/', '\\'])
        || matches!(target, "." | "..")
        || Path::new(target)
            .extension()
            .is_some_and(|ext| ext == "dump" || ext == "cbor")
}

fn run_debug_lineage(target: &str, incident: Option<u64>, want_json: bool) -> ExitCode {
    let target = match classify_lineage_target(target) {
        Ok(LineageTarget::Live(name)) => name,
        Ok(LineageTarget::Artifact(path)) => {
            return run_debug_lineage_artifact(path, incident, want_json);
        }
        Err(e) => {
            eprintln!("dreamvm debug lineage: {e}");
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        }
    };
    let out = json!({
        "status": "lineage_spec",
        "target": target,
        "ring_slots": dreamvm_core_actor::STATE_LINEAGE_CAP,
        "arm_call": format!("dreamvm_debug:arm_lineage({target}, true)"),
        "query_call": format!("dreamvm_debug:lineage({target})"),
    });
    if want_json {
        println!("{}", serde_json::to_string(&out).unwrap_or_default());
    } else {
        println!(
            "StateLineage (16-slot ring) for {target}: arm `{}` | inspect `{}`",
            out["arm_call"].as_str().unwrap_or_default(),
            out["query_call"].as_str().unwrap_or_default()
        );
    }
    ExitCode::from(crate::EXIT_SUCCESS)
}

fn run_debug_lineage_artifact(path: &Path, incident: Option<u64>, want_json: bool) -> ExitCode {
    let raw = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!(
                "dreamvm debug lineage: failed reading {}: {e}",
                path.display()
            );
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        }
    };
    let dump = match read_crashdump(raw.as_slice()) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("dreamvm debug lineage: {}: {e}", path.display());
            return ExitCode::from(crate::EXIT_LOAD_ERROR);
        }
    };
    let mut items = Vec::new();
    for inc in &dump.incidents {
        if incident.is_some_and(|want| inc.incident_id != want) {
            continue;
        }
        for ann in &inc.annotations {
            if ann.principal == "dreamvm:state_lineage" {
                items.push(json!({
                    "incident_id": inc.incident_id,
                    "crashed_pid": inc.crashed_pid,
                    "summary": ann.summary,
                    "transitions": ann.proposed_next_steps,
                }));
            }
        }
    }
    let out = json!({
        "source": path.display().to_string(),
        "lineage_incidents": items,
    });
    if want_json {
        println!("{}", serde_json::to_string(&out).unwrap_or_default());
    } else {
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    }
    ExitCode::from(crate::EXIT_SUCCESS)
}

fn run_debug_arm_context(
    mfa_or_target: &str,
    route: &str,
    ttl_ms: u64,
    want_json: bool,
) -> ExitCode {
    let bounded_ttl = ttl_ms.clamp(1, 3_600_000);
    let beam_call = if let Some((mf, arity_s)) = mfa_or_target.rsplit_once('/')
        && let Some((m, f)) = mf.split_once(':')
        && let Ok(arity) = arity_s.parse::<u8>()
    {
        format!(
            "dreamvm_debug:arm_context({{{m}, {f}, {arity}}}, #{{route => <<\"{route}\">>, ttl_ms => {bounded_ttl}}})"
        )
    } else {
        format!("dreamvm_debug:arm_context({mfa_or_target}, <<\"{route}\">>)")
    };
    let out = json!({
        "status": "armed_context_spec",
        "match": mfa_or_target,
        "route": route,
        "ttl_ms": bounded_ttl,
        "beam_call": beam_call,
    });
    if want_json {
        println!("{}", serde_json::to_string(&out).unwrap_or_default());
    } else {
        println!(
            "CausalToken ingress spec ({route}, ttl={bounded_ttl}ms): eval `{}`",
            out["beam_call"].as_str().unwrap_or_default()
        );
    }
    ExitCode::from(crate::EXIT_SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> DapSession {
        DapSession::new(FreezeScope::Process, 0, false, &[])
    }

    fn one_response(session: &mut DapSession, req: Value) -> Value {
        let (mut out, exit) = session.handle_dap_request(&req);
        assert!(!exit);
        out.remove(0)
    }

    fn launch_args(args: Value) -> Value {
        json!({ "seq": 1, "command": "launch",
                "arguments": { "module": "arith", "function": "add", "args": args } })
    }

    #[test]
    fn malformed_envelopes_are_rejected_without_dispatch() {
        for (req, missing) in [
            (json!({ "seq": 4, "type": "request" }), "command"),
            (json!({ "type": "request", "command": "initialize" }), "seq"),
        ] {
            let mut s = session();
            let (out, exit) = s.handle_dap_request(&req);
            assert!(!exit);
            assert_eq!(
                out.len(),
                1,
                "no initialized event or other dispatch: {out:?}"
            );
            assert_eq!(out[0]["success"], false);
            assert_eq!(
                out[0]["message"],
                format!("malformed_request:missing_{missing}")
            );
        }
    }

    #[test]
    fn launch_rejects_arguments_it_cannot_convert() {
        for bad in [
            json!(["one"]),
            json!([1, 2.5]),
            json!([1_i64 << 62]),
            json!("not-a-list"),
        ] {
            let mut s = session();
            let resp = one_response(&mut s, launch_args(bad.clone()));
            assert_eq!(resp["success"], false, "{bad}: {resp}");
            assert!(s.target_pid.is_none(), "{bad}: nothing is spawned");
        }
    }

    #[test]
    fn launch_with_beam_path_resets_state_of_the_replaced_cluster() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut s = session();
        s.target_pid = Some(RawWord::small(7));
        s.dap_turn_cursor = 5;
        s.active_leases.push(1);
        let resp = one_response(
            &mut s,
            json!({ "seq": 1, "command": "launch",
                    "arguments": { "beamPath": dir.path().to_str().unwrap() } }),
        );
        assert_eq!(resp["success"], true);
        assert!(s.target_pid.is_none());
        assert_eq!(s.dap_turn_cursor, 0);
        assert!(s.active_leases.is_empty());
        assert!(s.dap_checkpoints.is_empty());
    }

    #[test]
    fn set_breakpoints_answers_every_requested_entry_in_order() {
        let resp = one_response(
            &mut session(),
            json!({ "seq": 1, "command": "setBreakpoints", "arguments": {
                "source": { "path": "nowhere.erl" },
                "breakpoints": [{ "line": 3 }, {}, { "line": 5_000_000_000_u64 }] } }),
        );
        let bps = resp["body"]["breakpoints"].as_array().unwrap();
        assert_eq!(bps.len(), 3);
        assert_eq!(bps[0]["line"], 3);
        assert!(bps[1]["line"].is_null());
        assert_eq!(bps[2]["line"], 5_000_000_000_u64);
    }

    #[test]
    fn recorded_source_names_outrank_inferred_file_stem_aliases() {
        let mut index = SourceIndex::default();
        index.inferred.insert("a.erl".into(), 1);
        index.recorded.insert("a.erl".into(), 2);
        assert_eq!(index.get("a.erl"), Some(2));
        assert_eq!(index.get("missing.erl"), None);
    }

    const FIXTURE: &str = "-module(dap_misc).
-export([quick/0, loop/1, hold/0, waiter/0]).
quick() -> ok.
loop(0) -> ok;
loop(N) -> erlang:yield(), loop(N - 1).
hold() ->
    _ = spawn(dap_misc, waiter, []),
    loop(100000).
waiter() -> receive stop -> ok end.
";

    fn erlc(dir: &Path, module: &str, source: &str) {
        let src = dir.join(format!("{module}.erl"));
        std::fs::write(&src, source).expect("write erl");
        let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("discover OTP");
        let mut cmd = std::process::Command::new(otp.executable("erlc").expect("erlc"));
        cmd.arg("-o").arg(dir).arg(&src);
        let run = dreamvm_test::toolchain::run_bounded(cmd, std::time::Duration::from_secs(60));
        assert!(
            !run.timed_out && run.status.success(),
            "erlc: {}",
            run.combined()
        );
    }

    fn launched(function: &str, args: Value) -> (tempfile::TempDir, DapSession) {
        let dir = tempfile::tempdir().expect("tempdir");
        erlc(dir.path(), "dap_misc", FIXTURE);
        let mut s = session();
        let resp = one_response(
            &mut s,
            json!({ "seq": 1, "command": "launch", "arguments": {
                "beamPath": dir.path().to_str().unwrap(),
                "module": "dap_misc", "function": function, "args": args } }),
        );
        assert_eq!(resp["success"], true, "{resp}");
        (dir, s)
    }

    fn events(out: &[Value]) -> Vec<&Value> {
        out.iter().filter(|v| v["type"] == "event").collect()
    }

    #[test]
    fn a_pause_request_reports_pause_and_configuration_done_adds_no_breakpoint() {
        let (_dir, mut s) = launched("loop", json!([100000]));
        let (out, _) = s.handle_dap_request(&json!({ "seq": 2, "command": "pause" }));
        let ev = events(&out);
        assert_eq!(ev.len(), 1, "{out:?}");
        assert_eq!(ev[0]["body"]["reason"], "pause");
        let (out, _) = s.handle_dap_request(&json!({ "seq": 3, "command": "configurationDone" }));
        assert!(events(&out).is_empty(), "already stopped by pause: {out:?}");
    }

    #[test]
    fn an_exhausted_step_budget_pauses_and_a_finished_program_terminates() {
        let (_dir, mut s) = launched("loop", json!([100000]));
        let (out, _) = s.handle_dap_request(&json!({ "seq": 2, "command": "configurationDone" }));
        let ev = events(&out);
        assert_eq!(ev[0]["event"], "stopped");
        assert_eq!(ev[0]["body"]["reason"], "pause");
        assert_eq!(ev[0]["body"]["description"], "step budget exhausted");

        let (_dir, mut s) = launched("quick", json!([]));
        let (out, _) = s.handle_dap_request(&json!({ "seq": 2, "command": "configurationDone" }));
        assert_eq!(events(&out)[0]["event"], "terminated");
    }

    #[test]
    fn a_program_that_ends_on_the_last_budgeted_turn_terminates() {
        let run = |n: usize| {
            let (_dir, mut s) = launched("loop", json!([n]));
            let (out, _) =
                s.handle_dap_request(&json!({ "seq": 2, "command": "configurationDone" }));
            (events(&out)[0].clone(), s.dap_turn_cursor)
        };
        // Turns the program needs beyond one per call.
        let (ev, cursor) = run(100);
        assert_eq!(ev["event"], "terminated");
        let overhead = cursor - 100;
        // Finishing on exactly the 10,000th turn is a finished program.
        let (ev, cursor) = run(10_000 - overhead);
        assert_eq!(cursor, 10_000);
        assert_eq!(ev["event"], "terminated");
        // One more turn of work is a pause.
        let (ev, _) = run(10_001 - overhead);
        assert_eq!(ev["body"]["reason"], "pause");
    }

    #[test]
    fn a_second_launch_starts_fresh_history_and_cluster() {
        let (_dir, mut s) = launched("loop", json!([100000]));
        s.handle_dap_request(&json!({ "seq": 2, "command": "configurationDone" }));
        assert!(s.dap_turn_cursor > 0 && s.dap_checkpoints.len() > 1);
        let resp = one_response(
            &mut s,
            json!({ "seq": 3, "command": "launch", "arguments": {
                "module": "dap_misc", "function": "quick", "args": [] } }),
        );
        assert_eq!(resp["success"], true, "{resp}");
        assert_eq!(s.dap_turn_cursor, 0);
        assert_eq!(s.dap_checkpoints.len(), 1);
        let back = one_response(&mut s, json!({ "seq": 4, "command": "stepBack" }));
        assert_eq!(back["success"], false);
        assert_eq!(back["message"], "at_initial_checkpoint");
        assert_eq!(s.cluster.dir.all_live_pids().len(), 1);
    }

    #[test]
    fn a_failed_rewind_leaves_the_session_alone() {
        let (_dir, mut s) = launched("quick", json!([]));
        s.handle_dap_request(&json!({ "seq": 2, "command": "configurationDone" }));
        // A checkpoint past the end of the program: the staged replay goes quiet
        // before reaching it.
        s.dap_checkpoints.push(DapSliceCheckpoint {
            turn: 1_000,
            is_breakpoint: true,
            in_place_valid: false,
            world_fingerprint: 0,
            run_queue: VecDeque::new(),
            timer_wheel: s.cluster.shards[0].timer_wheel.clone(),
            actors: Vec::new(),
        });
        s.dap_turn_cursor = 2_000;
        let target = s.target_pid;
        let history = s.dap_checkpoints.len();
        let back = one_response(&mut s, json!({ "seq": 3, "command": "reverseContinue" }));
        assert_eq!(back["success"], false, "{back}");
        assert_eq!(back["message"], "replay_diverged");
        assert_eq!(s.dap_checkpoints.len(), history);
        assert_eq!(s.dap_turn_cursor, 2_000);
        assert_eq!(s.target_pid, target);
    }

    #[test]
    fn continue_releases_only_debugger_leases_not_a_beam_suspension() {
        let (_dir, mut s) = launched("hold", json!([]));
        for _ in 0..20 {
            s.cluster.step_one_cluster_turn(1_000);
        }
        let target = s.target_pid.expect("launched");
        let waiter = s
            .cluster
            .dir
            .all_live_pids()
            .into_iter()
            .find(|&p| p != target)
            .expect("the program spawned a second process");
        // The signal `erlang:suspend_process/1` sends: the target holds `waiter`.
        assert!(s.cluster.dir.send_signal(
            waiter,
            dreamvm_core_actor::SignalEnvelope::Suspend(
                dreamvm_core_actor::SuspendSignal::Monitor { suspender: target },
            ),
        ));
        // Freezing the waiter as well gives it a lease token next to the pid hold.
        let lid = s.cluster.dir.debug_freezes.register_lease(
            FreezeScope::Process,
            waiter,
            vec![waiter],
            s.cluster.virtual_ms(),
            s.lease_ms,
        );
        s.cluster.dir.send_signal(
            waiter,
            dreamvm_core_actor::SignalEnvelope::Suspend(
                dreamvm_core_actor::SuspendSignal::Monitor {
                    suspender: dreamvm_core_exec::dream_debug::lease_suspender_word(lid),
                },
            ),
        );
        for shard in &mut s.cluster.shards {
            shard.drain_spawns_and_signals();
        }
        let holds = |s: &DapSession| -> Vec<RawWord> {
            s.cluster.shards[0]
                .slots
                .iter()
                .flatten()
                .find(|a| a.hot.pid == waiter)
                .and_then(|a| a.exec.cold_suspended.as_deref())
                .map(|c| c.suspended_by.to_vec())
                .unwrap_or_default()
        };
        assert_eq!(
            holds(&s).len(),
            2,
            "pid hold and lease token: {:?}",
            holds(&s)
        );

        s.thaw_dap_suspensions();
        assert_eq!(
            holds(&s),
            vec![target],
            "only the program's own pid hold is left"
        );
        assert!(!s.cluster.dir.debug_freezes.has_active_leases());
    }

    #[test]
    fn recorded_names_beat_file_stem_aliases_in_either_load_order() {
        for first_beam in ["aaa.beam", "zzz.beam"] {
            let src = tempfile::tempdir().expect("tempdir");
            erlc(
                src.path(),
                "first",
                "-module(first).\n-export([f/0]).\nf() -> 1.\n",
            );
            erlc(
                src.path(),
                "other",
                "-module(other).\n-export([g/0]).\ng() -> 2.\n",
            );
            // `first.erl` is recorded by module `first`; the file named
            // `first.beam` holds module `other`, so it only infers that alias.
            let dir = tempfile::tempdir().expect("tempdir");
            std::fs::copy(src.path().join("first.beam"), dir.path().join(first_beam)).unwrap();
            std::fs::copy(src.path().join("other.beam"), dir.path().join("first.beam")).unwrap();
            let s = DapSession::new(FreezeScope::Process, 0, false, &[dir.path().to_path_buf()]);
            let first = s.atoms.lookup("first").expect("module first loaded");
            assert_eq!(
                s.resolve_module_for_source("first.erl"),
                Some(first),
                "{first_beam}"
            );
        }
    }

    #[test]
    fn dap_next_steps_over_lines_and_variables_render_y_regs_as_erlang() {
        let dir = tempfile::tempdir().expect("tempdir");
        erlc(
            dir.path(),
            "step_demo",
            "-module(step_demo).\n\
             -export([run/0, helper/1]).\n\
             run() ->\n\
                 A = {pair, 1, 2},\n\
                 B = helper(A),\n\
                 C = helper(B),\n\
                 {done, A, B, C}.\n\
             helper(X) ->\n\
                 {wrapped, X}.\n",
        );
        let mut s = DapSession::new(FreezeScope::Process, 0, true, &[dir.path().to_path_buf()]);
        let _ = one_response(
            &mut s,
            json!({
                "seq": 1,
                "command": "launch",
                "arguments": { "module": "step_demo", "function": "run" }
            }),
        );
        let _ = one_response(
            &mut s,
            json!({
                "seq": 2,
                "command": "setBreakpoints",
                "arguments": {
                    "source": { "path": "step_demo.erl" },
                    "breakpoints": [{ "line": 5 }]
                }
            }),
        );
        let (done_frames, _) = s.handle_dap_request(&json!({
            "seq": 3,
            "command": "configurationDone"
        }));
        let stopped_ev = done_frames
            .iter()
            .find(|f| f["event"] == "stopped")
            .expect("should hit breakpoint on line 5");
        assert_eq!(stopped_ev["body"]["reason"], "breakpoint");
        let tid = stopped_ev["body"]["threadId"].as_u64().expect("threadId");

        // Inspect stackTrace -> scopes -> variables at breakpoint: Y0 holds `{pair,1,2}`
        // rendered in Erlang term syntax (never raw `RawWord(...)` Debug output).
        let st = one_response(
            &mut s,
            json!({ "seq": 4, "command": "stackTrace", "arguments": { "threadId": tid } }),
        );
        let top_frame = &st["body"]["stackFrames"][0];
        let frame_id = top_frame["id"].as_u64().expect("frameId");
        let line_before = top_frame["line"].as_u64().expect("line");

        let scopes = one_response(
            &mut s,
            json!({ "seq": 5, "command": "scopes", "arguments": { "frameId": frame_id } }),
        );
        let vars_ref = scopes["body"]["scopes"][0]["variablesReference"]
            .as_u64()
            .expect("variablesReference");
        let vars_resp = one_response(
            &mut s,
            json!({ "seq": 6, "command": "variables", "arguments": { "variablesReference": vars_ref } }),
        );
        let vars = vars_resp["body"]["variables"]
            .as_array()
            .expect("variables");
        assert!(
            !vars
                .iter()
                .any(|v| v["value"].as_str().is_some_and(|s| s.contains("RawWord("))),
            "variables must render as Erlang terms, not RawWord debug: {vars:?}"
        );
        assert!(
            vars.iter()
                .any(|v| v["name"].as_str().is_some_and(|n| n.starts_with('Y'))
                    || v["value"].as_str().is_some_and(|s| s.contains("pair"))),
            "expected live Y/X register with Erlang term value: {vars:?}"
        );

        // `next` must step over `helper(A)` onto the next line with reason "step"
        // instead of aliasing `continue` and running straight to `terminated`.
        let (next_frames, _) = s.handle_dap_request(&json!({
            "seq": 7,
            "command": "next",
            "arguments": { "threadId": tid }
        }));
        let step_ev = next_frames
            .iter()
            .find(|f| f["event"] == "stopped")
            .expect("next should emit a stopped event rather than terminating");
        assert_eq!(step_ev["body"]["reason"], "step");
        assert_eq!(step_ev["body"]["threadId"], tid);
        let st_after = one_response(
            &mut s,
            json!({ "seq": 8, "command": "stackTrace", "arguments": { "threadId": tid } }),
        );
        let line_after = st_after["body"]["stackFrames"][0]["line"].as_u64().unwrap();
        assert_ne!(line_before, line_after, "next must advance source line");
    }

    #[test]
    fn dap_variables_slice_caller_and_callee_y_registers_in_reversed_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        erlc(
            dir.path(),
            "frame_vars",
            "-module(frame_vars).\n\
             -export([run/0, helper/1, id/1]).\n\
             run() ->\n\
                 A = id({first_var, 111}),\n\
                 B = id({second_var, 222}),\n\
                 C = helper(B),\n\
                 {done, A, B, C}.\n\
             helper(X) ->\n\
                 Local = id({callee_local, 333}),\n\
                 Res = id(X),\n\
                 {wrapped, Local, Res}.\n\
             id(V) -> V.\n",
        );
        let mut s = DapSession::new(FreezeScope::Process, 0, true, &[dir.path().to_path_buf()]);
        let _ = one_response(
            &mut s,
            json!({
                "seq": 1,
                "command": "launch",
                "arguments": { "module": "frame_vars", "function": "run" }
            }),
        );
        // Line 10 is `Res = id(X),` inside `helper/1`, after `Local` is saved in helper's Y slot
        // while caller `run/0` has two distinct live Y slots (`A` and `B`).
        let _ = one_response(
            &mut s,
            json!({
                "seq": 2,
                "command": "setBreakpoints",
                "arguments": {
                    "source": { "path": "frame_vars.erl" },
                    "breakpoints": [{ "line": 10 }]
                }
            }),
        );
        let (done_frames, _) = s.handle_dap_request(&json!({
            "seq": 3,
            "command": "configurationDone"
        }));
        let stopped_ev = done_frames
            .iter()
            .find(|f| f["event"] == "stopped")
            .expect("should hit breakpoint inside helper/1");
        assert_eq!(stopped_ev["body"]["reason"], "breakpoint");
        let tid = stopped_ev["body"]["threadId"].as_u64().expect("threadId");

        let st = one_response(
            &mut s,
            json!({ "seq": 4, "command": "stackTrace", "arguments": { "threadId": tid } }),
        );
        let stack_frames = st["body"]["stackFrames"].as_array().expect("stackFrames");
        assert!(
            stack_frames.len() >= 2,
            "expected active helper/1 frame plus caller run/0 frame: {stack_frames:?}"
        );
        assert!(
            stack_frames[0]["name"]
                .as_str()
                .is_some_and(|n| n.contains("frame_vars:helper/1")),
            "top frame: {stack_frames:?}"
        );
        assert!(
            stack_frames[1]["name"]
                .as_str()
                .is_some_and(|n| n.contains("frame_vars:run/0")),
            "caller frame: {stack_frames:?}"
        );

        let fetch_vars = |s: &mut DapSession, frame_id: u64, seq_base: u64| -> Vec<Value> {
            let scopes = one_response(
                s,
                json!({ "seq": seq_base, "command": "scopes", "arguments": { "frameId": frame_id } }),
            );
            let vars_ref = scopes["body"]["scopes"][0]["variablesReference"]
                .as_u64()
                .expect("variablesReference");
            let resp = one_response(
                s,
                json!({ "seq": seq_base + 1, "command": "variables", "arguments": { "variablesReference": vars_ref } }),
            );
            resp["body"]["variables"]
                .as_array()
                .expect("variables")
                .clone()
        };

        let active_id = stack_frames[0]["id"].as_u64().unwrap();
        let caller_id = stack_frames[1]["id"].as_u64().unwrap();
        let active_vars = fetch_vars(&mut s, active_id, 10);
        let caller_vars = fetch_vars(&mut s, caller_id, 20);

        // Active frame (`helper/1`) sees `X` registers and its own `Local` Y slot, NOT caller's `A`/`B`.
        let active_y: Vec<(&str, &str)> = active_vars
            .iter()
            .filter_map(|v| {
                let n = v["name"].as_str()?;
                n.starts_with('Y').then_some((n, v["value"].as_str()?))
            })
            .collect();
        assert!(
            active_y.iter().any(|(_, val)| val.contains("callee_local")),
            "active frame Y slots must contain callee_local: {active_vars:?}"
        );
        assert!(
            !active_y
                .iter()
                .any(|(_, val)| val.contains("first_var") || val.contains("second_var")),
            "active frame Y slots must not bleed caller frame slots: {active_vars:?}"
        );

        // Caller frame (`run/0`) omits `X` registers and exposes BOTH `Y0` and `Y1`
        // matching `saved_words[frame_end - 1]` and `saved_words[frame_end - 2]`.
        assert!(
            !caller_vars
                .iter()
                .any(|v| v["name"].as_str().is_some_and(|n| n.starts_with('X'))),
            "caller frame must not emit active X registers: {caller_vars:?}"
        );
        let caller_y: Vec<(&str, &str)> = caller_vars
            .iter()
            .filter_map(|v| {
                let n = v["name"].as_str()?;
                n.starts_with('Y').then_some((n, v["value"].as_str()?))
            })
            .collect();
        assert!(
            caller_y.len() >= 2,
            "caller frame must have at least 2 distinct Y registers: {caller_vars:?}"
        );
        assert!(
            caller_y.iter().any(|(_, val)| val.contains("first_var"))
                && caller_y.iter().any(|(_, val)| val.contains("second_var")),
            "caller frame must contain both first_var and second_var: {caller_y:?}"
        );
        assert!(
            !caller_y.iter().any(|(_, val)| val.contains("callee_local")),
            "caller frame must not contain callee_local: {caller_y:?}"
        );

        // Directly assert Y0/Y1 order matches `saved_words[frame_end - 1]` / `[frame_end - 2]`.
        let pid = s.target_pid.expect("target_pid");
        let shard = &s.cluster.shards[0];
        let actor = shard.slots[shard.local_index(pid).unwrap() as usize]
            .as_ref()
            .unwrap();
        if let dreamvm_core_actor::ExecutionHome::Beam(ref beam) = actor.exec.home {
            let caller_end =
                (beam.call_frames.last().unwrap().saved_base as usize).min(beam.saved_words.len());
            let expected_y0 = s.render_dap_word(actor, beam.saved_words[caller_end - 1]);
            let expected_y1 = s.render_dap_word(actor, beam.saved_words[caller_end - 2]);
            assert_eq!(caller_y[0], ("Y0", expected_y0.as_str()));
            assert_eq!(caller_y[1], ("Y1", expected_y1.as_str()));
            assert_ne!(expected_y0, expected_y1);
        } else {
            panic!("expected BEAM execution home");
        }

        // Verify `reset_cluster` clears CoW module breakpoints on `code_server`.
        let mod_atom = s.atoms.lookup("frame_vars").expect("frame_vars atom");
        assert!(
            !s.code_server.cow_breakpoints_of_module(mod_atom).is_empty(),
            "breakpoint should be armed before reset"
        );
        s.reset_cluster();
        assert!(
            s.code_server.cow_breakpoints_of_module(mod_atom).is_empty(),
            "reset_cluster must disarm CoW breakpoints on code_server"
        );
    }

    #[test]
    fn dap_header_is_bounded_before_the_body_is_read() {
        let mut long_line = b"X-Pad: ".to_vec();
        long_line.extend(std::iter::repeat_n(
            b'a',
            MAX_DAP_HEADER_LINE_BYTES as usize,
        ));
        long_line.extend_from_slice(b"\r\n\r\n");
        let err = read_dap_frame(&mut std::io::Cursor::new(long_line)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("header line"), "{err}");

        let many: String = (0..=MAX_DAP_HEADER_LINES)
            .map(|n| format!("X-{n}: v\r\n"))
            .collect::<String>()
            + "Content-Length: 2\r\n\r\n{}";
        let err = read_dap_frame(&mut std::io::Cursor::new(many.into_bytes())).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("more than"), "{err}");

        // A header at both limits is still accepted.
        let mut ok = String::new();
        for n in 0..MAX_DAP_HEADER_LINES - 1 {
            ok.push_str(&format!("X-{n}: v\r\n"));
        }
        ok.push_str("Content-Length: 2\r\n\r\n{}");
        let frame = read_dap_frame(&mut std::io::Cursor::new(ok.into_bytes())).unwrap();
        assert_eq!(frame, Some(json!({})));
    }

    #[test]
    fn lineage_target_keeps_file_failures_on_the_artifact_route() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("snap.dump");
        std::fs::write(&file, b"x").unwrap();
        let file = file.to_str().unwrap();
        assert!(matches!(
            classify_lineage_target(file),
            Ok(LineageTarget::Artifact(_))
        ));
        // Live targets stay live.
        assert_eq!(
            classify_lineage_target("<0.42.0>"),
            Ok(LineageTarget::Live("<0.42.0>"))
        );
        assert_eq!(
            classify_lineage_target("my_server"),
            Ok(LineageTarget::Live("my_server"))
        );
        // A path-shaped target that is missing, a directory, or unreadable is an error.
        let missing = tmp.path().join("gone.dump");
        let err = classify_lineage_target(missing.to_str().unwrap()).unwrap_err();
        assert!(
            err.contains("cannot read snapshot") && err.contains("<0.42.0>"),
            "{err}"
        );
        assert!(classify_lineage_target("gone.cbor").is_err());
        let err = classify_lineage_target(tmp.path().to_str().unwrap()).unwrap_err();
        assert!(err.contains("not a file"), "{err}");
    }

    #[test]
    fn lineage_registered_name_may_collide_with_a_directory() {
        // Tests run from the package root, which has a `src` directory.
        assert!(Path::new("src").is_dir());
        assert_eq!(
            classify_lineage_target("src"),
            Ok(LineageTarget::Live("src"))
        );
        // Spelled like a path, the same directory is an error rather than a live target.
        for pathy in ["./src", "src/", ".", ".."] {
            let err = classify_lineage_target(pathy).unwrap_err();
            assert!(err.contains("not a file"), "{pathy}: {err}");
        }
        assert!(classify_lineage_target("nowhere/src").is_err());
        // Explicit pid syntax is live even when such a path exists.
        assert_eq!(
            classify_lineage_target("<0.1.0>"),
            Ok(LineageTarget::Live("<0.1.0>"))
        );
    }

    #[test]
    fn lineage_angle_brackets_alone_do_not_make_a_pid() {
        for pid in ["<0.42.0>", "<10.0.123>"] {
            assert!(is_pid_syntax(pid), "{pid}");
        }
        for other in [
            "<0.42>",
            "<0.42.0.1>",
            "<a.b.c>",
            "<0..0>",
            "<>",
            "<captures/session.cbor>",
            "0.42.0",
        ] {
            assert!(!is_pid_syntax(other), "{other}");
        }

        // Real entries with angle-bracketed names, made relative to the package root where
        // the tests run. An existing artifact is read, and a path-shaped directory is refused.
        let file = tempfile::Builder::new()
            .prefix("<lineage-")
            .suffix(".cbor>")
            .tempfile_in(".")
            .unwrap();
        let name = file
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            classify_lineage_target(&name),
            Ok(LineageTarget::Artifact(Path::new(&name)))
        );

        let dir = tempfile::Builder::new()
            .prefix("<lineage-")
            .tempdir_in(".")
            .unwrap();
        let dir_name = dir.path().file_name().unwrap().to_str().unwrap().to_owned();
        std::fs::write(dir.path().join("session.cbor>"), b"").unwrap();
        let session = format!("{dir_name}/session.cbor>");
        assert!(matches!(
            classify_lineage_target(&session),
            Ok(LineageTarget::Artifact(_))
        ));
        let err = classify_lineage_target(&format!("{dir_name}/")).unwrap_err();
        assert!(err.contains("not a file"), "{err}");
    }

    #[test]
    fn ring_projection_carries_truncation_markers() {
        use dreamvm_host_runtime::logging::crashdump::{
            CrashDump, ShadowStackEntry, write_crashdump,
        };
        let mut dump = CrashDump::new("boom", "2026-12-07T00:00:00Z", "DREAM test");
        dump.shadow_stacks = (0..150)
            .map(|n| ShadowStackEntry {
                pid: format!("<0.{n}.0>"),
                frames: Vec::new(),
                elided_gap: 0,
            })
            .collect();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("rings.dump");
        let mut bytes = Vec::new();
        write_crashdump(&dump, &mut bytes).unwrap();
        std::fs::write(&path, bytes).unwrap();

        let rings = verb_inspect_rings(&path, None).unwrap();
        assert_eq!(rings["shadow_stacks"].as_array().unwrap().len(), 100);
        assert_eq!(
            rings["truncations"],
            json!([{ "reason": "section_shadow_stacks_max_items", "omitted_bytes": 50 }])
        );

        dump.shadow_stacks.truncate(3);
        let mut bytes = Vec::new();
        write_crashdump(&dump, &mut bytes).unwrap();
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(
            verb_inspect_rings(&path, None).unwrap()["truncations"],
            json!([])
        );
    }
}
