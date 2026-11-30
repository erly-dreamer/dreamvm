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
    CounterfactualMutation, ReplayScenarioConfig, SimReplayEngine,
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
        /// Fast-forward deterministically to exact `FlightEvent` sequence `SEQ`.
        #[arg(long)]
        flight_seq: Option<u64>,
        /// Reverse `K` turns (`step-back`) after seeking.
        #[arg(long)]
        step_back: Option<usize>,
        /// Jump backward along the causal happens-before message edge (`step-cause`).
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
    /// Export a crash-frozen incident into a minimized `.sim.cbor` deterministic simulation fixture.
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
    let incidents_val = if let Some(inc_id) = incident {
        serde_json::to_value(
            dump.incidents
                .iter()
                .filter(|i| i.incident_id == inc_id)
                .collect::<Vec<_>>(),
        )
        .unwrap_or(Value::Null)
    } else {
        query_crashdump_value(
            &dump,
            SnapshotTier::Section,
            &[String::from("incidents")],
            None,
        )
        .get("incidents")
        .cloned()
        .unwrap_or(Value::Null)
    };
    Ok(json!({
        "preface": dump.preface,
        "incidents": incidents_val,
        "flight_ring": flight.get("flight_ring").cloned().unwrap_or(Value::Null),
        "shadow_stacks": shadow.get("shadow_stacks").cloned().unwrap_or(Value::Null),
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

/// Scheduler index in the pid word that `lease_suspender_word` mints for debugger leases.
const LEASE_SUSPENDER_SCHED: u16 = 0xFFFE;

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
    launch_spec: Option<(String, String, Vec<DetachedTerm>)>,
    seq: u64,
    dap_turn_cursor: usize,
    dap_checkpoints: Vec<DapSliceCheckpoint>,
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

    /// Arms break and shadow-stack recording on the debuggee.
    fn arm_debuggee(&mut self, pid: RawWord) -> Result<(), String> {
        let break_armed = self.cluster.dir.send_signal(
            pid,
            dreamvm_core_actor::SignalEnvelope::DebugControl(
                dreamvm_core_actor::DebugControlOp::ArmBreak { on: true },
            ),
        );
        let shadow_armed = self.cluster.dir.send_signal(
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
        if break_armed && shadow_armed {
            Ok(())
        } else {
            Err("debuggee_not_reachable_for_arming".to_owned())
        }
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
        if let Some(beam_dir) = args.get("beamPath").and_then(Value::as_str) {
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
        }
        if let Some((mod_s, fun_s, call_args)) = spawn {
            let pid = self.cluster.spawn_beam_mfa(&mod_s, &fun_s, &call_args);
            self.arm_debuggee(pid)?;
            self.launch_spec = Some((mod_s, fun_s, call_args));
            self.target_pid = Some(pid);
            for shard in &mut self.cluster.shards {
                shard.drain_spawns_and_signals();
            }
            self.capture_dap_slice_checkpoint(true);
        }
        Ok(())
    }

    /// Processes a single DAP request JSON object and returns `(responses_and_events, should_exit)`.
    pub(crate) fn handle_dap_request(&mut self, req: &Value) -> (Vec<Value>, bool) {
        let req_seq = req.get("seq").and_then(Value::as_u64).unwrap_or(0);
        let Some(cmd) = req.get("command").and_then(Value::as_str) else {
            let resp = self.error_response(req_seq, "", "malformed_request:missing_command");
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
            "continue" | "next" => {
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
                    if let Some(pid) = self.target_pid {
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
                }
            }
            "threads" => {
                let mut threads = Vec::new();
                for (idx, p) in self.cluster.dir.all_live_pids().into_iter().enumerate() {
                    threads.push(json!({
                        "id": (idx + 1) as u64,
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
                let frames = self.collect_dap_stack_frames();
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
                let seq = self.next_seq();
                out.push(json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": true,
                    "command": cmd,
                    "body": {
                        "scopes": [
                            { "name": "X registers & state", "variablesReference": 1, "expensive": false }
                        ]
                    }
                }));
            }
            "variables" => {
                let vars = self.collect_dap_variables();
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
                    "success": restored,
                    "command": cmd,
                    "message": if restored { Value::Null } else { json!("at_initial_checkpoint") }
                }));
                if restored {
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
                            "threadId": self.stopped_thread_id(),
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
        let leases: Vec<u64> = self
            .cluster
            .dir
            .debug_freezes
            .active_leases()
            .into_iter()
            .map(|l| l.lease_id)
            .collect();
        for lid in leases.iter().copied() {
            if let Some(lease) = self.cluster.dir.debug_freezes.thaw_lease(lid) {
                let suspender =
                    dreamvm_core_exec::dream_debug::lease_suspender_word(lease.lease_id);
                for p in lease.frozen_pids {
                    let _ = self.cluster.dir.send_signal(
                        p,
                        dreamvm_core_actor::SignalEnvelope::Suspend(
                            dreamvm_core_actor::SuspendSignal::Demonitor { suspender },
                        ),
                    );
                }
            }
        }
        self.active_leases.clear();

        let mut extra_suspenders: Vec<(RawWord, RawWord)> = Vec::new();
        for shard in &self.cluster.shards {
            for actor in shard.slots.iter().flatten() {
                if let Some(cold) = actor.exec.cold_suspended.as_deref() {
                    // Only lease suspenders belong to the debugger; a process the
                    // debuggee suspended with `erlang:suspend_process/1` stays suspended.
                    for &suspender in &cold.suspended_by {
                        if matches!(suspender.as_pid(), Some((LEASE_SUSPENDER_SCHED, _, _))) {
                            extra_suspenders.push((actor.hot.pid, suspender));
                        }
                    }
                }
            }
        }
        for (pid, suspender) in &extra_suspenders {
            let _ = self.cluster.dir.send_signal(
                *pid,
                dreamvm_core_actor::SignalEnvelope::Suspend(
                    dreamvm_core_actor::SuspendSignal::Demonitor {
                        suspender: *suspender,
                    },
                ),
            );
        }
        if !leases.is_empty() || !extra_suspenders.is_empty() {
            for shard in &mut self.cluster.shards {
                shard.drain_spawns_and_signals();
            }
        }
    }

    fn restore_previous_dap_checkpoint(&mut self, breakpoint_only: bool) -> bool {
        let cur = self.dap_turn_cursor;
        let idx_opt = self
            .dap_checkpoints
            .iter()
            .enumerate()
            .rev()
            .find(|(_, cp)| cp.turn < cur && (!breakpoint_only || cp.is_breakpoint))
            .map(|(i, _)| i)
            .or_else(|| (!self.dap_checkpoints.is_empty() && cur > 0).then_some(0));
        let Some(idx) = idx_opt else {
            return false;
        };
        let cp = self.dap_checkpoints[idx].clone();
        self.dap_checkpoints.truncate(idx + 1);

        let leases: Vec<u64> = self
            .cluster
            .dir
            .debug_freezes
            .active_leases()
            .into_iter()
            .map(|l| l.lease_id)
            .collect();
        for lid in leases {
            let _ = self.cluster.dir.debug_freezes.thaw_lease(lid);
        }
        self.active_leases.clear();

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
            shard.run_queue = cp.run_queue;
            shard.timer_wheel = cp.timer_wheel;
            let mut all_ok = true;
            for (slot_idx, actor_cp) in &cp.actors {
                if let Some(Some(actor)) = shard.slots.get_mut(*slot_idx as usize)
                    && !actor
                        .restore_slice_checkpoint(actor_cp, |mid| cs.get_arc_by_id(mid).cloned())
                {
                    all_ok = false;
                    break;
                }
            }
            if all_ok {
                self.dap_turn_cursor = cp.turn;
                return true;
            }
        }

        let Some((mod_s, fun_s, call_args)) = self.launch_spec.clone() else {
            return false;
        };
        self.cluster = SimCluster::with_code_and_atoms(
            1,
            1,
            Arc::clone(&self.code_server),
            Arc::clone(&self.atoms),
        );
        let pid = self.cluster.spawn_beam_mfa(&mod_s, &fun_s, &call_args);
        if self.arm_debuggee(pid).is_err() {
            return false;
        }
        self.target_pid = Some(pid);
        for shard in &mut self.cluster.shards {
            shard.drain_spawns_and_signals();
        }
        self.dap_turn_cursor = 0;
        for _ in 0..cp.turn {
            self.thaw_dap_suspensions();
            if !self.cluster.step_one_cluster_turn(1_000) {
                break;
            }
            self.dap_turn_cursor += 1;
        }
        // Replay is deterministic; a run that goes quiet early did not reach the
        // checkpoint, so it must not be reported as a restore.
        self.dap_turn_cursor == cp.turn
    }

    fn step_and_emit_stop(&mut self, out: &mut Vec<Value>) {
        let mut quiescent = false;
        for _ in 0..10_000 {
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
        let ev_seq = self.next_seq();
        if self.cluster.dir.debug_freezes.has_active_leases() {
            self.capture_dap_slice_checkpoint(true);
            out.push(json!({
                "seq": ev_seq,
                "type": "event",
                "event": "stopped",
                "body": {
                    "reason": "breakpoint",
                    "threadId": self.stopped_thread_id(),
                    "allThreadsStopped": self.freeze_scope == FreezeScope::Node
                }
            }));
        } else if quiescent {
            out.push(json!({
                "seq": ev_seq,
                "type": "event",
                "event": "terminated"
            }));
        } else {
            // The step budget ran out with work still runnable: the program has
            // not terminated, so report a pause the client can continue from.
            out.push(json!({
                "seq": ev_seq,
                "type": "event",
                "event": "stopped",
                "body": {
                    "reason": "pause",
                    "description": "step budget exhausted",
                    "threadId": self.stopped_thread_id(),
                    "allThreadsStopped": false
                }
            }));
        }
    }

    /// The `threads` id of the frozen lease holder, or of the launch target.
    fn stopped_thread_id(&self) -> u64 {
        let holder = self
            .cluster
            .dir
            .debug_freezes
            .active_leases()
            .first()
            .map(|l| l.holder_pid)
            .or(self.target_pid);
        holder
            .and_then(|h| {
                self.cluster
                    .dir
                    .all_live_pids()
                    .iter()
                    .position(|&p| p == h)
            })
            .map_or(1, |idx| idx as u64 + 1)
    }

    fn collect_dap_stack_frames(&self) -> Vec<Value> {
        let mut frames = Vec::new();
        let Some(pid) = self.target_pid else {
            return frames;
        };
        let shard = &self.cluster.shards[0];
        let Some(slot_idx) = shard.local_index(pid) else {
            return frames;
        };
        let Some(Some(actor)) = shard.slots.get(slot_idx as usize) else {
            return frames;
        };
        let mut next_id = 1u64;
        if let dreamvm_core_actor::ExecutionHome::Beam(ref beam) = actor.exec.home {
            let cur_mod = shard
                .code_server
                .get_by_id(beam.active_mod_id)
                .unwrap_or(&beam.module);
            if let Some(f) = cur_mod.function_containing_pc(actor.hot.pc) {
                let loc = cur_mod.location_at_pc(actor.hot.pc, f.func_info_pc);
                frames.push(json!({
                    "id": next_id,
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
                next_id += 1;
            }
            if let Some(ring) = actor
                .exec
                .cold_suspended
                .as_deref()
                .and_then(|c| c.shadow_ring.as_deref())
            {
                let (head, dropped, tail) = ring.ordered_frames();
                for sf in tail.into_iter().rev() {
                    frames.push(self.format_shadow_dap_frame(&mut next_id, sf));
                }
                if dropped > 0 {
                    frames.push(json!({
                        "id": next_id,
                        "name": format!("[elided gap: {dropped} frames]"),
                        "line": 0,
                        "column": 0,
                        "presentationHint": "label"
                    }));
                    next_id += 1;
                }
                for sf in head.into_iter().rev() {
                    frames.push(self.format_shadow_dap_frame(&mut next_id, sf));
                }
            }
            for cf in beam.call_frames.iter().rev() {
                if cf.ret_dst == dreamvm_core_code::CALL_FRAME_BEAM_MARKER {
                    let cpc = cf.ret_pc.saturating_sub(1);
                    if let Some(cm) = shard.code_server.get_by_id(cf.caller_mod_id)
                        && let Some(fd) = cm.function_containing_pc(cpc)
                    {
                        let loc = cm.location_at_pc(cpc, fd.func_info_pc);
                        frames.push(json!({
                            "id": next_id,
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
                        next_id += 1;
                    }
                }
            }
        }
        if let Some(cold) = actor.exec.cold_suspended.as_deref() {
            for bm in cold.boundary_stack.iter().rev() {
                frames.push(json!({
                    "id": next_id,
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
                next_id += 1;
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

    fn collect_dap_variables(&self) -> Vec<Value> {
        let mut out = Vec::new();
        let Some(pid) = self.target_pid else {
            return out;
        };
        let shard = &self.cluster.shards[0];
        let Some(slot_idx) = shard.local_index(pid) else {
            return out;
        };
        let Some(Some(actor)) = shard.slots.get(slot_idx as usize) else {
            return out;
        };
        for (i, &w) in actor.hot.x.iter().enumerate() {
            if !w.is_nil() {
                let val_s = if let Some(n) = w.as_small() {
                    n.to_string()
                } else if let Some(a) = w.as_atom() {
                    self.atoms.resolve(a).unwrap_or_else(|| format!("atom#{a}"))
                } else {
                    format!("{w:?}")
                };
                out.push(json!({
                    "name": format!("X{i}"),
                    "value": val_s,
                    "variablesReference": 0
                }));
            }
        }
        if let Some(cold) = actor.exec.cold_suspended.as_deref() {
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

/// Reads one DAP `Content-Length: N\r\n\r\n` JSON frame.
pub(crate) fn read_dap_frame(reader: &mut impl BufRead) -> std::io::Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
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
    let ins = engine.inspect_turn(None);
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
                "invariant_still_fails": out.invariant_still_fails,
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
        if let Err(e) = engine.goto_turn(initial_target) {
            eprintln!("dreamvm debug replay: {e}");
            return ExitCode::FAILURE;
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
                "invariant_still_fails": out.invariant_still_fails,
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
                "invariant_still_fails": out.invariant_still_fails,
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
                "invariant_still_fails": out.invariant_still_fails,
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

    for cmd_group in commands {
        for sub in cmd_group
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match execute_replay_script_cmd(&mut engine, sub, max_turns) {
                Ok(val) if !val.is_null() => events.push(val),
                Ok(_) => {}
                Err(e) => {
                    eprintln!("dreamvm debug replay: {e}");
                    return ExitCode::from(crate::EXIT_USAGE);
                }
            }
        }
    }

    if interactive {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if matches!(trimmed, "quit" | "exit" | "q") {
                break;
            }
            match execute_replay_script_cmd(&mut engine, trimmed, max_turns) {
                Ok(val) => {
                    println!("{}", serde_json::to_string_pretty(&val).unwrap_or_default());
                }
                Err(e) => {
                    eprintln!("error: {e}");
                }
            }
        }
    }

    let summary = json!({
        "scenario": art.scenario,
        "master_seed": format!("0x{:016x}", art.master_seed),
        "cursor_turn": engine.cursor_turn(),
        "inspection": format_inspection_json(&engine),
        "events": events,
        "counterfactual_branches": branch_outcomes,
    });
    if want_json {
        println!("{}", serde_json::to_string(&summary).unwrap_or_default());
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&summary).unwrap_or_default()
        );
    }
    ExitCode::from(crate::EXIT_SUCCESS)
}

fn run_debug_lineage(target: &str, incident: Option<u64>, want_json: bool) -> ExitCode {
    let path = Path::new(target);
    if path.is_file() {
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
        return ExitCode::from(crate::EXIT_SUCCESS);
    }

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
    fn request_without_command_is_rejected() {
        let resp = one_response(&mut session(), json!({ "seq": 4, "type": "request" }));
        assert_eq!(resp["success"], false);
        assert_eq!(resp["request_seq"], 4);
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
}
