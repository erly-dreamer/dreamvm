//! `dreamvm debug`: standard Debug Adapter Protocol (DAP) server (`stdio` and
//! `127.0.0.1` TCP) plus operator interrogation subcommands (`arm-shadow`,
//! `freeze`, `thaw`, `rings`).
//!
//! All verb implementations live in shared `pub(crate)` functions so `dreamvm mcp`
//! invokes the exact same Rust handlers without a parallel API.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args, Subcommand, ValueEnum};
use dreamvm_core_actor::{DEFAULT_FREEZE_LEASE_MS, DetachedTerm, FreezeScope, gate_bits};
use dreamvm_core_code::{CodeServer, beam_loader};
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_logging::crashdump::{SnapshotTier, query_crashdump_value, read_crashdump};
use serde_json::{Value, json};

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
            "dreamvm crashdump query <dump> --tier section --section shadow_stacks"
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
            "dreamvm crashdump query <path> --tier section --section incidents",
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
    }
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
    source_to_mod: HashMap<String, u32>,
    target_pid: Option<RawWord>,
    seq: u64,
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
        let mut source_to_mod = HashMap::new();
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
            seq: 1,
        }
    }

    fn preload_path(
        atoms: &AtomTable,
        cs: &mut CodeServer,
        source_to_mod: &mut HashMap<String, u32>,
        path: &Path,
    ) {
        if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("beam") {
            Self::load_one_beam(atoms, cs, source_to_mod, path);
        } else if let Ok(rd) = std::fs::read_dir(path) {
            for entry in rd.flatten() {
                let ep = entry.path();
                if ep.extension().and_then(|s| s.to_str()) == Some("beam") {
                    Self::load_one_beam(atoms, cs, source_to_mod, &ep);
                }
            }
        }
    }

    fn load_one_beam(
        atoms: &AtomTable,
        cs: &mut CodeServer,
        source_to_mod: &mut HashMap<String, u32>,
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
                source_to_mod.insert(s.to_string(), mod_atom);
                if let Some((_, base)) = s.rsplit_once(['/', '\\']) {
                    source_to_mod.insert(base.to_string(), mod_atom);
                }
            }
        }
        if let Some(stem) = beam_file.file_stem().and_then(|s| s.to_str()) {
            source_to_mod.insert(format!("{stem}.erl"), mod_atom);
            source_to_mod.insert(format!("{stem}.ex"), mod_atom);
            source_to_mod.insert(format!("{stem}.gleam"), mod_atom);
            source_to_mod.insert(stem.to_string(), mod_atom);
        }
        let _ = cs.register_module(module);
    }

    fn next_seq(&mut self) -> u64 {
        let s = self.seq;
        self.seq += 1;
        s
    }

    fn resolve_module_for_source(&self, source_path: &str) -> Option<u32> {
        if let Some(&m) = self.source_to_mod.get(source_path) {
            return Some(m);
        }
        if let Some((_, base)) = source_path.rsplit_once(['/', '\\']) {
            if let Some(&m) = self.source_to_mod.get(base) {
                return Some(m);
            }
            if let Some((stem, _)) = base.rsplit_once('.') {
                return self.atoms.lookup(stem);
            }
        }
        self.atoms.lookup(source_path)
    }

    /// Processes a single DAP request JSON object and returns `(responses_and_events, should_exit)`.
    pub(crate) fn handle_dap_request(&mut self, req: &Value) -> (Vec<Value>, bool) {
        let req_seq = req.get("seq").and_then(Value::as_u64).unwrap_or(0);
        let cmd = req.get("command").and_then(Value::as_str).unwrap_or("");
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
            "launch" | "attach" => {
                if let Some(beam_dir) = args.get("beamPath").and_then(Value::as_str) {
                    self.beam_paths.push(PathBuf::from(beam_dir));
                    let mut cs_mut = CodeServer::new();
                    if self.dev_mode {
                        cs_mut.debugger.enable();
                    }
                    self.source_to_mod.clear();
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
                }
                if let (Some(mod_s), Some(fun_s)) = (
                    args.get("module").and_then(Value::as_str),
                    args.get("function").and_then(Value::as_str),
                ) {
                    let call_args: Vec<DetachedTerm> = args
                        .get("args")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_i64)
                                .map(|v| DetachedTerm::immediate(RawWord::small(v)))
                                .collect()
                        })
                        .unwrap_or_default();
                    let pid = self.cluster.spawn_beam_mfa(mod_s, fun_s, &call_args);
                    // Arm per-actor `DEBUG_BREAK` + `SHADOW_STACK` on the debuggee!
                    let _ = self.cluster.dir.send_signal(
                        pid,
                        dreamvm_core_actor::SignalEnvelope::DebugControl(
                            dreamvm_core_actor::DebugControlOp::ArmBreak { on: true },
                        ),
                    );
                    let _ = self.cluster.dir.send_signal(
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
                    self.target_pid = Some(pid);
                }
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
            "setBreakpoints" => {
                let src_path = args
                    .get("source")
                    .and_then(|s| s.get("path").or_else(|| s.get("name")))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let requested: Vec<u32> = args
                    .get("breakpoints")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|bp| bp.get("line").and_then(Value::as_u64))
                            .map(|l| l as u32)
                            .collect()
                    })
                    .unwrap_or_default();
                let mut verified_bps = Vec::with_capacity(requested.len());
                if let Some(mod_atom) = self.resolve_module_for_source(src_path) {
                    self.code_server.clear_cow_module_breakpoints(mod_atom);
                    for req_line in requested {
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
                    for req_line in requested {
                        verified_bps.push(json!({
                            "verified": false,
                            "line": req_line,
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
                // Thaw active leases on the debugged actor and step!
                let leases: Vec<u64> = self
                    .cluster
                    .dir
                    .debug_freezes
                    .active_leases()
                    .into_iter()
                    .map(|l| l.lease_id)
                    .collect();
                for lid in leases {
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
                            { "name": "Registers & State", "variablesReference": 1, "expensive": false }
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

    fn step_and_emit_stop(&mut self, out: &mut Vec<Value>) {
        self.cluster.run_until_quiescent(1_000, 10_000);
        if self.cluster.dir.debug_freezes.has_active_leases() {
            let ev_seq = self.next_seq();
            out.push(json!({
                "seq": ev_seq,
                "type": "event",
                "event": "stopped",
                "body": {
                    "reason": "breakpoint",
                    "threadId": 1,
                    "allThreadsStopped": self.freeze_scope == FreezeScope::Node
                }
            }));
        } else {
            let ev_seq = self.next_seq();
            out.push(json!({
                "seq": ev_seq,
                "type": "event",
                "event": "terminated"
            }));
        }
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
        let _ = gate_bits::DEBUG_BREAK;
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
        let loc = self.cluster.shards[0]
            .code_server
            .get_active(sf.module_atom)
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
