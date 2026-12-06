//! `dreamvm top`: live VM process, scheduler, memory, and native `OriginAlloc` inspector.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, ValueEnum};
use dreamvm_host_runtime::dev::OwnedTerm;
use dreamvm_host_runtime::logging::crashdump::{CrashDump, read_crashdump};
use dreamvm_host_runtime::{Vm, VmConfig};
use erly_dist::rpc::{LocalCaller, Rpc, RpcEnvelope};
use erly_dist::tokio::rpc::{AsyncClient, DriveError};
use erly_dist::tokio::{ConnectOptions, DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName};
use serde::Serialize;

use crate::{EXIT_EXCEPTION, EXIT_SUCCESS, EXIT_USAGE};

/// Sort field for `dreamvm top`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum TopSortField {
    /// Sort descending by time the process has spent executing.
    #[default]
    Executing,
    /// Sort descending by combined VM + attributed Rust heap memory.
    Memory,
    /// Sort descending by unread mailbox queue length.
    Mailbox,
}

impl TopSortField {
    fn as_atom_str(self) -> &'static str {
        match self {
            Self::Executing => "executing",
            Self::Memory => "memory",
            Self::Mailbox => "mailbox",
        }
    }
}

/// CLI arguments for `dreamvm top`.
#[derive(Args, Debug)]
pub struct TopArgs {
    /// Show only native Rust processes.
    #[arg(long = "native")]
    pub native: bool,
    /// Include live virtual-actor (`dreamvm_grain`) residency, forwarder, reminder, and hot-grain telemetry.
    #[arg(long = "grains")]
    pub grains: bool,
    /// Sort rows descending by `executing` time, `memory`, or `mailbox`.
    #[arg(long = "sort", value_enum, default_value_t = TopSortField::Executing)]
    pub sort: TopSortField,
    /// Maximum number of process rows to display.
    #[arg(long = "limit", value_name = "N", default_value_t = 50)]
    pub limit: usize,
    /// Emit structured JSON instead of a human-readable table.
    #[arg(long = "json")]
    pub json: bool,
    /// Query a live peer node (`name@host`) over Erlang distribution RPC.
    #[arg(long = "node", value_name = "NODE", conflicts_with = "dump")]
    pub node: Option<String>,
    /// Transient hidden prober node name used with `--node`.
    #[arg(
        long = "name",
        value_name = "NODE",
        default_value = "dreamvm_top@127.0.0.1"
    )]
    pub name: String,
    /// Distribution cookie used with `--node`. Visible to other local users in the process
    /// list; prefer `--cookie-file`.
    #[arg(long = "cookie", value_name = "COOKIE", default_value = "")]
    pub cookie: String,
    /// File holding the distribution cookie used with `--node` (read with OTP
    /// `.erlang.cookie` rules: regular file, owner-only permissions on Unix).
    #[arg(long = "cookie-file", value_name = "FILE", conflicts_with = "cookie")]
    pub cookie_file: Option<PathBuf>,
    /// EPMD `host:port` used with `--node` (defaults to `127.0.0.1:4369`).
    #[arg(long = "epmd-address", value_name = "ADDR")]
    pub epmd_address: Option<String>,
    /// RPC timeout in milliseconds when querying `--node`.
    #[arg(long = "timeout-ms", value_name = "MS", default_value_t = 10_000)]
    pub timeout_ms: u64,
    /// Inspect an offline CBOR crashdump or `dreamvm:snapshot/1` file instead of a live VM.
    #[arg(long = "dump", value_name = "FILE", conflicts_with = "node")]
    pub dump: Option<PathBuf>,
    /// Load the `.beam` files in DIR into the local VM that `dreamvm top` starts
    /// when neither `--node` nor `--dump` is given.
    #[arg(long = "pa", value_name = "DIR")]
    pub beam_paths: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
struct TopReport {
    source: String,
    total_processes: u64,
    native_processes: u64,
    total_reductions: u64,
    run_queue: u64,
    memory: TopMemory,
    schedulers: Vec<TopScheduler>,
    processes: Vec<TopProcess>,
    #[serde(skip_serializing_if = "Option::is_none")]
    grains: Option<TopGrains>,
}

#[derive(Debug, Clone, Default, Serialize)]
struct TopGrains {
    registered_types: u64,
    active_grains: u64,
    forwarder_stubs: u64,
    total_activations: u64,
    total_passivations: u64,
    stale_epoch_kills: u64,
    active_reminders: u64,
    activations_in_flight: u64,
    fast_lane_restores: u64,
    etf_fallback_restores: u64,
    hot_grains: Vec<TopHotGrain>,
}

#[derive(Debug, Clone, Serialize)]
struct TopHotGrain {
    grain_type: String,
    kind: String,
    pid: String,
    epoch: u64,
    mailbox_len: u64,
    turns: u64,
    executing_us: u64,
    memory_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
struct TopMemory {
    processes_bytes: u64,
    native_rust_bytes: u64,
    code_bytes: u64,
    total_vm_bytes: u64,
    origin_alloc_stripes: Vec<TopStripe>,
}

#[derive(Debug, Clone, Serialize)]
struct TopStripe {
    slot: u64,
    bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
struct TopScheduler {
    id: u64,
    run_queue_len: u64,
    reductions: u64,
    turns: u64,
}

#[derive(Debug, Clone, Serialize)]
struct TopProcess {
    pid: String,
    registered_name: Option<String>,
    status: String,
    executing_us: u64,
    memory_bytes: u64,
    vm_heap_bytes: u64,
    rust_heap_bytes: u64,
    mailbox_len: u64,
    current_function: Option<String>,
    is_native: bool,
    home: Option<String>,
    native_type: Option<String>,
}

/// Executes `dreamvm top`.
pub fn run(args: TopArgs) -> ExitCode {
    let report = if let Some(ref dump_path) = args.dump {
        match report_from_dump(dump_path, &args) {
            Ok(r) => r,
            Err((code, msg)) => {
                eprintln!("dreamvm top: {msg}");
                return ExitCode::from(code);
            }
        }
    } else if let Some(ref peer) = args.node {
        match report_from_node(peer, &args) {
            Ok(r) => r,
            Err((code, msg)) => {
                eprintln!("dreamvm top: {msg}");
                return ExitCode::from(code);
            }
        }
    } else {
        match report_from_local_vm(&args) {
            Ok(r) => r,
            Err((code, msg)) => {
                eprintln!("dreamvm top: {msg}");
                return ExitCode::from(code);
            }
        }
    };

    if args.json {
        match serde_json::to_string_pretty(&report) {
            Ok(text) => println!("{text}"),
            Err(err) => {
                eprintln!("dreamvm top: JSON encode error: {err}");
                return ExitCode::from(crate::EXIT_INTERNAL);
            }
        }
    } else {
        print!("{}", render_human_table(&report));
    }

    ExitCode::from(EXIT_SUCCESS)
}

fn render_human_table(report: &TopReport) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "DREAM top ({})  procs={} (native={})  run_queue={}  reductions={}",
        report.source,
        report.total_processes,
        report.native_processes,
        report.run_queue,
        report.total_reductions,
    );
    let _ = writeln!(
        out,
        "memory: vm_procs={} B  rust_heap={} B  code={} B  total={} B",
        report.memory.processes_bytes,
        report.memory.native_rust_bytes,
        report.memory.code_bytes,
        report.memory.total_vm_bytes,
    );
    let _ = writeln!(
        out,
        "{:<14} {:<16} {:<8} {:<10} {:>10} {:>10} {:>10} {:>6} CURRENT",
        "PID", "NAME", "STATUS", "HOME", "EXEC_US", "VM_B", "RUST_B", "MBOX"
    );
    for p in &report.processes {
        let name = p.registered_name.as_deref().unwrap_or("-");
        let home = if p.is_native {
            p.home.as_deref().unwrap_or("native")
        } else {
            "beam"
        };
        let cur = p.current_function.as_deref().unwrap_or("-");
        let _ = writeln!(
            out,
            "{:<14} {:<16} {:<8} {:<10} {:>10} {:>10} {:>10} {:>6} {}",
            truncate(p.pid.as_str(), 14),
            truncate(name, 16),
            truncate(&p.status, 8),
            truncate(home, 10),
            p.executing_us,
            p.vm_heap_bytes,
            p.rust_heap_bytes,
            p.mailbox_len,
            cur,
        );
    }
    if let Some(ref g) = report.grains {
        let _ = writeln!(
            out,
            "grains: types={}  active={}  stubs={}  activations={}  passivations={}  stale_kills={}  reminders={}",
            g.registered_types,
            g.active_grains,
            g.forwarder_stubs,
            g.total_activations,
            g.total_passivations,
            g.stale_epoch_kills,
            g.active_reminders,
        );
        if !g.hot_grains.is_empty() {
            let _ = writeln!(
                out,
                "{:<22} {:<12} {:<14} {:>8} {:>6} {:>10} {:>10} {:>10}",
                "GRAIN_TYPE", "KIND", "PID", "EPOCH", "MBOX", "TURNS", "EXEC_US", "MEM_B"
            );
            for hg in &g.hot_grains {
                let _ = writeln!(
                    out,
                    "{:<22} {:<12} {:<14} {:>8} {:>6} {:>10} {:>10} {:>10}",
                    truncate(&hg.grain_type, 22),
                    truncate(&hg.kind, 12),
                    truncate(&hg.pid, 14),
                    hg.epoch,
                    hg.mailbox_len,
                    hg.turns,
                    hg.executing_us,
                    hg.memory_bytes,
                );
            }
        }
    }
    out
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut cut = max;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    &s[..cut]
}

fn build_top_opts_term(args: &TopArgs) -> Term {
    let pair = |k: &str, v: Term| {
        Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(k.as_bytes()).expect("ASCII key")),
            v,
        ])
    };
    let limit = i32::try_from(args.limit).unwrap_or(i32::MAX);
    Term::List {
        elements: vec![
            pair(
                "sort",
                Term::Atom(
                    Atom::from_utf8(args.sort.as_atom_str().as_bytes()).expect("ASCII sort atom"),
                ),
            ),
            pair("limit", Term::Integer(limit)),
            pair(
                "native_only",
                Term::Atom(
                    Atom::from_utf8(if args.native { b"true" } else { b"false" })
                        .expect("ASCII bool"),
                ),
            ),
            pair(
                "grains",
                Term::Atom(
                    Atom::from_utf8(if args.grains { b"true" } else { b"false" })
                        .expect("ASCII bool"),
                ),
            ),
        ],
        tail: Box::new(Term::Nil),
    }
}

fn report_from_local_vm(args: &TopArgs) -> Result<TopReport, (u8, String)> {
    let vm = Vm::start_blocking(VmConfig::new())
        .map_err(|e| (EXIT_EXCEPTION, format!("failed to start local VM: {e}")))?;
    let node = vm.node();
    let _ = node.load_beam_bytes(dreamvm_host_runtime::DREAMVM_MODULE_BEAM);
    for dir in &args.beam_paths {
        preload_dir_beams(node, dir);
    }
    let opts: Vec<(Atom, OwnedTerm)> = vec![
        (
            Atom::known("sort"),
            OwnedTerm::from_atom(Atom::known(args.sort.as_atom_str())),
        ),
        (
            Atom::known("limit"),
            OwnedTerm::from_i64(i64::try_from(args.limit).unwrap_or(i64::MAX)),
        ),
        (
            Atom::known("native_only"),
            OwnedTerm::from_atom(Atom::known(if args.native { "true" } else { "false" })),
        ),
        (
            Atom::known("grains"),
            OwnedTerm::from_atom(Atom::known(if args.grains { "true" } else { "false" })),
        ),
    ];
    let reply = node
        .eval_blocking::<Vec<(Atom, OwnedTerm)>, OwnedTerm>(
            "dreamvm",
            "top",
            &[opts],
            Duration::from_secs(10),
        )
        .map_err(|e| (EXIT_EXCEPTION, format!("local dreamvm:top/1 failed: {e}")))?;
    decode_top_owned_term("local", &reply).map_err(|e| (crate::EXIT_INTERNAL, e))
}

fn preload_dir_beams(node: &dreamvm_host_runtime::Node, path: &std::path::Path) {
    if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("beam") {
        if let Ok(bytes) = std::fs::read(path) {
            let _ = node.load_beam_bytes(&bytes);
        }
    } else if let Ok(rd) = std::fs::read_dir(path) {
        for entry in rd.flatten() {
            let ep = entry.path();
            if ep.extension().and_then(|s| s.to_str()) == Some("beam")
                && let Ok(bytes) = std::fs::read(&ep)
            {
                let _ = node.load_beam_bytes(&bytes);
            }
        }
    }
}

fn decode_top_owned_term(source: &str, term: &OwnedTerm) -> Result<TopReport, String> {
    let map: BTreeMap<Atom, OwnedTerm> = term
        .decode()
        .map_err(|e| format!("expected top map from {source}: {e}"))?;
    let get = |key: &str| map.get(&Atom::known(key));
    let get_u64 = |key: &str| {
        get(key)
            .and_then(OwnedTerm::as_i64)
            .and_then(|n| u64::try_from(n).ok())
    };

    let schedulers = get("schedulers")
        .and_then(|t| t.decode::<Vec<OwnedTerm>>().ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|item| {
            let sm: BTreeMap<Atom, OwnedTerm> = item.decode().ok()?;
            let su = |k: &str| {
                sm.get(&Atom::known(k))
                    .and_then(OwnedTerm::as_i64)
                    .and_then(|n| u64::try_from(n).ok())
            };
            Some(TopScheduler {
                id: su("id").unwrap_or(0),
                run_queue_len: su("run_queue_len").unwrap_or(0),
                reductions: su("reductions").unwrap_or(0),
                turns: su("turns").unwrap_or(0),
            })
        })
        .collect();

    let memory = get("memory")
        .and_then(|t| t.decode::<BTreeMap<Atom, OwnedTerm>>().ok())
        .map(|mm| {
            let mu = |k: &str| {
                mm.get(&Atom::known(k))
                    .and_then(OwnedTerm::as_i64)
                    .and_then(|n| u64::try_from(n).ok())
            };
            let stripes = mm
                .get(&Atom::known("origin_alloc_stripes"))
                .and_then(|t| t.decode::<Vec<OwnedTerm>>().ok())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|st| {
                    let sm: BTreeMap<Atom, OwnedTerm> = st.decode().ok()?;
                    let su = |k: &str| {
                        sm.get(&Atom::known(k))
                            .and_then(OwnedTerm::as_i64)
                            .and_then(|n| u64::try_from(n).ok())
                    };
                    Some(TopStripe {
                        slot: su("slot").unwrap_or(0),
                        bytes: su("bytes").unwrap_or(0),
                    })
                })
                .collect();
            TopMemory {
                processes_bytes: mu("processes_bytes").unwrap_or(0),
                native_rust_bytes: mu("native_rust_bytes").unwrap_or(0),
                code_bytes: mu("code_bytes").unwrap_or(0),
                total_vm_bytes: mu("total_vm_bytes").unwrap_or(0),
                origin_alloc_stripes: stripes,
            }
        })
        .unwrap_or_default();

    let processes = get("processes")
        .and_then(|t| t.decode::<Vec<OwnedTerm>>().ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|item| {
            let pm: BTreeMap<Atom, OwnedTerm> = item.decode().ok()?;
            let pu = |k: &str| {
                pm.get(&Atom::known(k))
                    .and_then(OwnedTerm::as_i64)
                    .and_then(|n| u64::try_from(n).ok())
            };
            let patom = |k: &str| {
                pm.get(&Atom::known(k))
                    .and_then(OwnedTerm::as_atom)
                    .map(|a| a.as_str().to_owned())
            };
            let popt_atom = |k: &str| patom(k).filter(|s| s != "undefined");
            let pid = pm
                .get(&Atom::known("pid_str"))
                .and_then(|t| t.decode::<String>().ok())
                .unwrap_or_else(|| "<unknown>".to_owned());
            let current_function = pm
                .get(&Atom::known("current_function"))
                .and_then(|t| t.decode::<(Atom, Atom, i64)>().ok())
                .map(|(m, f, a)| format!("{}:{}/{}", m.as_str(), f.as_str(), a));
            Some(TopProcess {
                pid,
                registered_name: popt_atom("registered_name"),
                status: patom("status").unwrap_or_else(|| "unknown".to_owned()),
                executing_us: pu("executing_us").unwrap_or(0),
                memory_bytes: pu("memory_bytes").unwrap_or(0),
                vm_heap_bytes: pu("vm_heap_bytes").unwrap_or(0),
                rust_heap_bytes: pu("rust_heap_bytes").unwrap_or(0),
                mailbox_len: pu("mailbox_len").unwrap_or(0),
                current_function,
                is_native: patom("is_native").is_some_and(|s| s == "true"),
                home: popt_atom("home"),
                native_type: popt_atom("native_type"),
            })
        })
        .collect();

    let grains = get("grains")
        .and_then(|t| t.decode::<BTreeMap<Atom, OwnedTerm>>().ok())
        .map(|gm| {
            let gu = |k: &str| {
                gm.get(&Atom::known(k))
                    .and_then(OwnedTerm::as_i64)
                    .and_then(|n| u64::try_from(n).ok())
                    .unwrap_or(0)
            };
            let hot_grains = gm
                .get(&Atom::known("hot_grains"))
                .and_then(|t| t.decode::<Vec<OwnedTerm>>().ok())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|item| {
                    let hm: BTreeMap<Atom, OwnedTerm> = item.decode().ok()?;
                    let hu = |k: &str| {
                        hm.get(&Atom::known(k))
                            .and_then(OwnedTerm::as_i64)
                            .and_then(|n| u64::try_from(n).ok())
                            .unwrap_or(0)
                    };
                    let hatom = |k: &str| {
                        hm.get(&Atom::known(k))
                            .and_then(OwnedTerm::as_atom)
                            .map(|a| a.as_str().to_owned())
                            .unwrap_or_default()
                    };
                    let pid = hm
                        .get(&Atom::known("pid_str"))
                        .and_then(|t| t.decode::<String>().ok())
                        .unwrap_or_else(|| "none".to_owned());
                    let executing_us = hm
                        .get(&Atom::known("executing_us"))
                        .or_else(|| hm.get(&Atom::known("reductions")))
                        .and_then(OwnedTerm::as_i64)
                        .and_then(|n| u64::try_from(n).ok())
                        .unwrap_or(0);
                    Some(TopHotGrain {
                        grain_type: hatom("grain_type"),
                        kind: hatom("kind"),
                        pid,
                        epoch: hu("epoch"),
                        mailbox_len: hu("mailbox_len"),
                        turns: hu("turns"),
                        executing_us,
                        memory_bytes: hu("memory_bytes"),
                    })
                })
                .collect();
            TopGrains {
                registered_types: gu("registered_types"),
                active_grains: gu("active_grains"),
                forwarder_stubs: gu("forwarder_stubs"),
                total_activations: gu("total_activations"),
                total_passivations: gu("total_passivations"),
                stale_epoch_kills: gu("stale_epoch_kills"),
                active_reminders: gu("active_reminders"),
                activations_in_flight: gu("activations_in_flight"),
                fast_lane_restores: gu("fast_lane_restores"),
                etf_fallback_restores: gu("etf_fallback_restores"),
                hot_grains,
            }
        });

    Ok(TopReport {
        source: source.to_owned(),
        total_processes: get_u64("total_processes").unwrap_or(0),
        native_processes: get_u64("native_processes").unwrap_or(0),
        total_reductions: get_u64("total_reductions").unwrap_or(0),
        run_queue: get_u64("run_queue").unwrap_or(0),
        memory,
        schedulers,
        processes,
        grains,
    })
}

#[derive(Debug, thiserror::Error)]
enum TopRpcError {
    #[error("rpc round-trip timed out for {call}")]
    Timeout { call: &'static str },
    #[error("dist channel went down before {call} completed")]
    NodeDown { call: &'static str },
    #[error("async driver task ended unexpectedly during {call}")]
    DriverGone { call: &'static str },
    #[error("adapter error: {0}")]
    Adapter(Box<dyn std::error::Error + Send + Sync>),
}

impl<E: std::error::Error + Send + Sync + 'static> From<DriveError<E>> for TopRpcError {
    fn from(e: DriveError<E>) -> Self {
        match e {
            DriveError::Timeout { label, .. } => Self::Timeout { call: label },
            DriveError::NodeDown { label, .. } => Self::NodeDown { call: label },
            DriveError::Adapter(err) => Self::Adapter(Box::new(err)),
            DriveError::DriverGone { label } | DriveError::SpawnNotNegotiated { label } => {
                Self::DriverGone { call: label }
            }
        }
    }
}

/// The distribution cookie from `--cookie-file`, or else `--cookie`.
///
/// Validates `--cookie-file` with OTP's `.erlang.cookie` rules via
/// `erly_epmd::cookie::read_from_path` (regular file, owner-only Unix
/// permissions, printable ASCII body, trailing `\r`/`\n`/space padding after
/// the first line ending stripped).
fn cookie_for(args: &TopArgs) -> Result<String, (u8, String)> {
    match &args.cookie_file {
        Some(path) => {
            let cookie = erly_epmd::cookie::read_from_path(path).map_err(|e| {
                (
                    EXIT_USAGE,
                    format!("can't read --cookie-file {}: {e}", path.display()),
                )
            })?;
            Ok(cookie.as_atom().as_str().to_owned())
        }
        None => Ok(args.cookie.clone()),
    }
}

fn report_from_node(peer: &str, args: &TopArgs) -> Result<TopReport, (u8, String)> {
    let epmd_addr: SocketAddr = match args.epmd_address.as_deref() {
        Some(raw) => raw.parse().map_err(|e| {
            (
                EXIT_USAGE,
                format!("--epmd-address must be host:port, got {raw:?}: {e}"),
            )
        })?,
        None => SocketAddr::from(([127, 0, 0, 1], 4369)),
    };
    let local_name = NodeName::parse(&args.name)
        .map_err(|e| (EXIT_USAGE, format!("invalid --name {:?}: {e}", args.name)))?;
    let peer_name =
        NodeName::parse(peer).map_err(|e| (EXIT_USAGE, format!("invalid --node {peer:?}: {e}")))?;
    let cookie = cookie_for(args)?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| (EXIT_USAGE, format!("failed to build tokio runtime: {e}")))?;

    let opts_term = build_top_opts_term(args);
    let timeout_ms = args.timeout_ms;

    let reply = rt.block_on(async move {
        let identity =
            HandshakeIdentity::new(local_name, 1, HandshakeRole::Initiator, DFlags::default());
        let opts = ConnectOptions {
            epmd_address: epmd_addr,
            ..Default::default()
        };
        let conn = erly_dist::tokio::connect(&identity, &peer_name, &cookie, &opts)
            .await
            .map_err(|e| (EXIT_EXCEPTION, format!("could not connect to {peer}: {e}")))?;
        let creation = conn.local_creation();
        let caller = LocalCaller::try_from_raw(conn.local_node_name().clone(), creation)
            .or_else(|| LocalCaller::try_from_raw(conn.local_node_name().clone(), 1))
            .expect("creation = 1 is non-zero");
        let spawn_neg = conn.negotiated_flags().contains(DFlag::Spawn);
        let mut client: AsyncClient<_, TopRpcError> =
            AsyncClient::spawn(conn, Rpc::new(caller, spawn_neg));
        client.set_rpc_timeout(std::time::Duration::from_millis(timeout_ms));

        let env = RpcEnvelope {
            module: Atom::from_utf8(b"dreamvm").expect("ASCII"),
            function: Atom::from_utf8(b"top").expect("ASCII"),
            args: Term::List {
                elements: vec![opts_term],
                tail: Box::new(Term::Nil),
            },
            label: "dreamvm:top/1",
        };
        let res = client.run_rpc(env).await;
        client.shutdown().await;
        res.map_err(|e| (EXIT_EXCEPTION, format!("rpc dreamvm:top/1 failed: {e}")))
    })?;

    decode_top_term(peer, &reply).map_err(|e| (crate::EXIT_INTERNAL, e))
}

fn report_from_dump(path: &std::path::Path, args: &TopArgs) -> Result<TopReport, (u8, String)> {
    let f = std::fs::File::open(path)
        .map_err(|e| (EXIT_USAGE, format!("cannot open {}: {e}", path.display())))?;
    let dump: CrashDump = read_crashdump(f).map_err(|e| {
        (
            crate::EXIT_LOAD_ERROR,
            format!("invalid CBOR snapshot {}: {e}", path.display()),
        )
    })?;

    // `native_actors` lists every native process even when a snapshot tier
    // bounds `processes`, so the native totals come from it.
    let mut native_by_pid = std::collections::HashMap::new();
    for na in &dump.native_actors {
        native_by_pid.insert(na.pid.as_str(), na);
    }
    let total_rust_bytes: u64 = dump.native_actors.iter().map(|n| n.rust_heap_bytes).sum();
    let executing_ns_by_pid: std::collections::HashMap<&str, u64> = dump
        .wait_profiles
        .iter()
        .map(|w| (w.pid.as_str(), w.executing_ns))
        .collect();

    let mut rows: Vec<TopProcess> = Vec::with_capacity(dump.processes.len());
    let mut total_vm_bytes: u64 = 0;

    for p in &dump.processes {
        let na = native_by_pid.get(p.pid.as_str()).copied();
        let is_native = na.is_some();
        let vm_b = na
            .map(|n| n.vm_heap_bytes)
            .unwrap_or_else(|| p.stack_heap_words.unwrap_or(0).saturating_mul(8));
        let rust_b = na.map_or(0, |n| n.rust_heap_bytes);
        total_vm_bytes = total_vm_bytes.saturating_add(vm_b);

        if args.native && !is_native {
            continue;
        }
        rows.push(TopProcess {
            pid: p.pid.clone(),
            registered_name: p.registered_name.clone(),
            status: p.state.clone(),
            executing_us: executing_ns_by_pid
                .get(p.pid.as_str())
                .map_or(0, |ns| ns / 1_000),
            memory_bytes: vm_b.saturating_add(rust_b),
            vm_heap_bytes: vm_b,
            rust_heap_bytes: rust_b,
            mailbox_len: p.message_queue_len.unwrap_or(0),
            current_function: p.current_function.clone(),
            is_native,
            home: na.map(|n| n.home.clone()),
            native_type: na.map(|n| n.type_name.clone()),
        });
    }

    rows.sort_by(|a, b| match args.sort {
        TopSortField::Executing => b
            .executing_us
            .cmp(&a.executing_us)
            .then_with(|| b.memory_bytes.cmp(&a.memory_bytes))
            .then_with(|| a.pid.cmp(&b.pid)),
        TopSortField::Memory => b
            .memory_bytes
            .cmp(&a.memory_bytes)
            .then_with(|| b.executing_us.cmp(&a.executing_us))
            .then_with(|| a.pid.cmp(&b.pid)),
        TopSortField::Mailbox => b
            .mailbox_len
            .cmp(&a.mailbox_len)
            .then_with(|| b.memory_bytes.cmp(&a.memory_bytes))
            .then_with(|| a.pid.cmp(&b.pid)),
    });
    rows.truncate(args.limit);

    let schedulers: Vec<TopScheduler> = dump
        .schedulers
        .iter()
        .map(|s| TopScheduler {
            id: u64::from(s.id),
            run_queue_len: s.run_queue_len.unwrap_or(0),
            reductions: s.reductions.unwrap_or(0),
            turns: s.turns.unwrap_or(0),
        })
        .collect();
    let run_queue: u64 = schedulers.iter().map(|s| s.run_queue_len).sum();
    let total_reductions: u64 = schedulers.iter().map(|s| s.reductions).sum();
    let mem_stats = dump.memory.as_ref();
    let code_bytes = mem_stats.and_then(|m| m.code).unwrap_or_else(|| {
        dump.modules
            .iter()
            .map(|m| {
                m.current_size_bytes
                    .unwrap_or(0)
                    .saturating_add(m.old_size_bytes.unwrap_or(0))
            })
            .sum()
    });
    let processes_bytes = mem_stats
        .and_then(|m| m.processes)
        .unwrap_or(total_vm_bytes);
    let total_all = mem_stats.and_then(|m| m.total).unwrap_or_else(|| {
        processes_bytes
            .saturating_add(total_rust_bytes)
            .saturating_add(code_bytes)
    });

    Ok(TopReport {
        source: format!("dump:{}", path.display()),
        total_processes: dump.process_count.unwrap_or(dump.processes.len() as u64),
        native_processes: dump.native_actors.len() as u64,
        total_reductions,
        run_queue,
        memory: TopMemory {
            processes_bytes,
            native_rust_bytes: total_rust_bytes,
            code_bytes,
            total_vm_bytes: total_all,
            origin_alloc_stripes: Vec::new(),
        },
        schedulers,
        processes: rows,
        // Crashdump snapshots do not carry live grain-host telemetry; never
        // fabricate an all-zero grain summary on `--dump --grains`.
        grains: None,
    })
}

fn decode_top_term(source: &str, term: &Term) -> Result<TopReport, String> {
    let entries =
        as_map(term).ok_or_else(|| format!("expected top map from {source}, got {term:?}"))?;
    let schedulers = map_get(entries, "schedulers")
        .and_then(as_proper_list)
        .unwrap_or(&[])
        .iter()
        .filter_map(decode_scheduler)
        .collect();
    let memory = map_get(entries, "memory")
        .map(decode_memory)
        .unwrap_or_default();
    let processes = map_get(entries, "processes")
        .and_then(as_proper_list)
        .unwrap_or(&[])
        .iter()
        .filter_map(decode_process)
        .collect();
    let grains = map_get(entries, "grains").and_then(decode_grains_term);

    Ok(TopReport {
        source: source.to_owned(),
        total_processes: map_get_u64(entries, "total_processes").unwrap_or(0),
        native_processes: map_get_u64(entries, "native_processes").unwrap_or(0),
        total_reductions: map_get_u64(entries, "total_reductions").unwrap_or(0),
        run_queue: map_get_u64(entries, "run_queue").unwrap_or(0),
        memory,
        schedulers,
        processes,
        grains,
    })
}

fn decode_grains_term(term: &Term) -> Option<TopGrains> {
    let gm = as_map(term)?;
    let gu = |k: &str| map_get_u64(gm, k).unwrap_or(0);
    let hot_grains = map_get(gm, "hot_grains")
        .and_then(as_proper_list)
        .unwrap_or(&[])
        .iter()
        .filter_map(|item| {
            let hm = as_map(item)?;
            let hu = |k: &str| map_get_u64(hm, k).unwrap_or(0);
            let executing_us = map_get_u64(hm, "executing_us")
                .or_else(|| map_get_u64(hm, "reductions"))
                .unwrap_or(0);
            Some(TopHotGrain {
                grain_type: map_get(hm, "grain_type")
                    .and_then(as_atom)
                    .unwrap_or_default(),
                kind: map_get(hm, "kind").and_then(as_atom).unwrap_or_default(),
                pid: map_get(hm, "pid_str")
                    .and_then(as_string)
                    .unwrap_or_else(|| "none".to_owned()),
                epoch: hu("epoch"),
                mailbox_len: hu("mailbox_len"),
                turns: hu("turns"),
                executing_us,
                memory_bytes: hu("memory_bytes"),
            })
        })
        .collect();
    Some(TopGrains {
        registered_types: gu("registered_types"),
        active_grains: gu("active_grains"),
        forwarder_stubs: gu("forwarder_stubs"),
        total_activations: gu("total_activations"),
        total_passivations: gu("total_passivations"),
        stale_epoch_kills: gu("stale_epoch_kills"),
        active_reminders: gu("active_reminders"),
        activations_in_flight: gu("activations_in_flight"),
        fast_lane_restores: gu("fast_lane_restores"),
        etf_fallback_restores: gu("etf_fallback_restores"),
        hot_grains,
    })
}

fn decode_scheduler(term: &Term) -> Option<TopScheduler> {
    let m = as_map(term)?;
    Some(TopScheduler {
        id: map_get_u64(m, "id").unwrap_or(0),
        run_queue_len: map_get_u64(m, "run_queue_len").unwrap_or(0),
        reductions: map_get_u64(m, "reductions").unwrap_or(0),
        turns: map_get_u64(m, "turns").unwrap_or(0),
    })
}

fn decode_memory(term: &Term) -> TopMemory {
    let Some(m) = as_map(term) else {
        return TopMemory::default();
    };
    let origin_alloc_stripes = map_get(m, "origin_alloc_stripes")
        .and_then(as_proper_list)
        .unwrap_or(&[])
        .iter()
        .filter_map(|t| {
            let sm = as_map(t)?;
            Some(TopStripe {
                slot: map_get_u64(sm, "slot").unwrap_or(0),
                bytes: map_get_u64(sm, "bytes").unwrap_or(0),
            })
        })
        .collect();
    TopMemory {
        processes_bytes: map_get_u64(m, "processes_bytes").unwrap_or(0),
        native_rust_bytes: map_get_u64(m, "native_rust_bytes").unwrap_or(0),
        code_bytes: map_get_u64(m, "code_bytes").unwrap_or(0),
        total_vm_bytes: map_get_u64(m, "total_vm_bytes").unwrap_or(0),
        origin_alloc_stripes,
    }
}

fn decode_process(term: &Term) -> Option<TopProcess> {
    let m = as_map(term)?;
    let pid = map_get(m, "pid_str")
        .and_then(as_string)
        .unwrap_or_else(|| "<unknown>".to_owned());
    let registered_name = map_get(m, "registered_name").and_then(as_opt_atom);
    let status = map_get(m, "status")
        .and_then(as_atom)
        .unwrap_or_else(|| "unknown".to_owned());
    let current_function = map_get(m, "current_function").and_then(|t| match t {
        Term::Tuple(elems) if elems.len() == 3 => {
            let mod_s = as_atom(&elems[0])?;
            let fun_s = as_atom(&elems[1])?;
            let arity = as_u64(&elems[2])?;
            Some(format!("{mod_s}:{fun_s}/{arity}"))
        }
        _ => None,
    });
    let is_native = map_get(m, "is_native")
        .and_then(as_atom)
        .is_some_and(|s| s == "true");

    Some(TopProcess {
        pid,
        registered_name,
        status,
        executing_us: map_get_u64(m, "executing_us").unwrap_or(0),
        memory_bytes: map_get_u64(m, "memory_bytes").unwrap_or(0),
        vm_heap_bytes: map_get_u64(m, "vm_heap_bytes").unwrap_or(0),
        rust_heap_bytes: map_get_u64(m, "rust_heap_bytes").unwrap_or(0),
        mailbox_len: map_get_u64(m, "mailbox_len").unwrap_or(0),
        current_function,
        is_native,
        home: map_get(m, "home").and_then(as_opt_atom),
        native_type: map_get(m, "native_type").and_then(as_opt_atom),
    })
}

fn as_map(term: &Term) -> Option<&[(Term, Term)]> {
    match term {
        Term::Map(pairs) => Some(pairs.as_slice()),
        _ => None,
    }
}

fn map_get<'a>(pairs: &'a [(Term, Term)], key: &str) -> Option<&'a Term> {
    pairs.iter().find_map(|(k, v)| match k {
        Term::Atom(a) if a.as_str() == key => Some(v),
        _ => None,
    })
}

fn map_get_u64(pairs: &[(Term, Term)], key: &str) -> Option<u64> {
    map_get(pairs, key).and_then(as_u64)
}

fn as_proper_list(term: &Term) -> Option<&[Term]> {
    match term {
        Term::Nil => Some(&[]),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => Some(elements),
        _ => None,
    }
}

fn as_atom(term: &Term) -> Option<String> {
    match term {
        Term::Atom(a) => Some(a.as_str().to_owned()),
        _ => None,
    }
}

fn as_opt_atom(term: &Term) -> Option<String> {
    match term {
        Term::Atom(a) if a.as_str() == "undefined" => None,
        Term::Atom(a) => Some(a.as_str().to_owned()),
        _ => None,
    }
}

fn as_string(term: &Term) -> Option<String> {
    match term {
        Term::Binary(bytes) => String::from_utf8(bytes.clone()).ok(),
        _ => None,
    }
}

fn as_u64(term: &Term) -> Option<u64> {
    match term {
        Term::SmallInteger(v) => Some(u64::from(*v)),
        Term::Integer(v) if *v >= 0 => Some(*v as u64),
        Term::BigInt(b) if b.sign == erly_etf::Sign::Positive => {
            b.digits.iter().rev().try_fold(0u64, |acc, &limb| {
                acc.checked_mul(256)?.checked_add(u64::from(limb))
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        top: TopArgs,
    }

    fn parse(args: &[&str]) -> Result<TopArgs, clap::Error> {
        Cli::try_parse_from(std::iter::once("top").chain(args.iter().copied())).map(|cli| cli.top)
    }

    #[test]
    fn cookie_file_uses_otp_cookie_rules_and_rejects_invalid_inputs() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("vm.cookie");
        let path_str = path.to_str().expect("utf-8 path");

        let write_private = |contents: &[u8]| {
            std::fs::write(&path, contents).expect("write cookie");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                    .expect("chmod 0600");
            }
        };

        write_private(b"secret-cookie\r\n");
        let args = parse(&["--cookie-file", path_str]).expect("parse");
        assert_eq!(cookie_for(&args).expect("cookie"), "secret-cookie");

        // OTP accepts spaces after the first line ending as trailing padding.
        write_private(b"secret-cookie\n   \r\n");
        assert_eq!(cookie_for(&args).expect("cookie"), "secret-cookie");

        write_private(b" leading-kept \n");
        assert_eq!(cookie_for(&args).expect("cookie"), " leading-kept ");

        for empty in [b"".as_slice(), b"\n", b"\r\n"] {
            write_private(empty);
            assert_eq!(
                cookie_for(&args).expect_err("empty cookie rejected").0,
                EXIT_USAGE
            );
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            write_private(b"secret-cookie\n");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
                .expect("chmod 0644");
            assert_eq!(
                cookie_for(&args)
                    .expect_err("group/other-readable cookie rejected")
                    .0,
                EXIT_USAGE
            );
        }

        // Non-regular targets (e.g. directories and FIFOs) are rejected without hanging.
        let dir_args =
            parse(&["--cookie-file", dir.path().to_str().expect("utf-8 dir")]).expect("parse");
        assert_eq!(
            cookie_for(&dir_args).expect_err("directory rejected").0,
            EXIT_USAGE
        );

        assert_eq!(
            cookie_for(&parse(&["--cookie", "c"]).expect("parse")).expect("cookie"),
            "c"
        );
        assert!(parse(&["--cookie", "c", "--cookie-file", "f"]).is_err());

        let missing = parse(&["--cookie-file", "/nonexistent/vm.cookie"]).expect("parse");
        assert_eq!(
            cookie_for(&missing).expect_err("missing file").0,
            EXIT_USAGE
        );
    }
}
