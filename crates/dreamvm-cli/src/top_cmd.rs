//! `dreamvm top`: live VM process, scheduler, memory, and native `OriginAlloc` inspector.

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
    /// Maximum number of process rows to display (at least 1).
    #[arg(long = "limit", value_name = "N", default_value_t = 50, value_parser = parse_row_limit)]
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

/// `--limit` must name at least one row: a live node rejects zero, so every source does.
fn parse_row_limit(raw: &str) -> Result<usize, String> {
    match raw.parse::<usize>() {
        Ok(0) => Err("must be at least 1".to_owned()),
        Ok(n) => Ok(n),
        Err(e) => Err(format!("{e}; expected a whole number of rows")),
    }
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
    /// Offline snapshots only: native records with no row in the snapshot's process list. They
    /// count toward the native totals above but cannot be shown as rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    native_without_process_row: Option<u64>,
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
        eprintln!(
            "dreamvm top: no --node or --dump; starting an ephemeral local VM for self-inspection"
        );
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
    if let Some(n) = report.native_without_process_row.filter(|&n| n > 0) {
        let _ = writeln!(
            out,
            "note: {n} native record(s) have no process row in this snapshot; they are counted \
             in the totals but not listed"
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
    load_beam(
        node,
        "the built-in dreamvm module that provides dreamvm:top/1",
        dreamvm_host_runtime::DREAMVM_MODULE_BEAM,
    )?;
    for dir in &args.beam_paths {
        preload_dir_beams(node, dir)?;
    }
    report_from_loaded_node(node, args)
}

/// Asks a local VM that already has `dreamvm:top/1` loaded for its report.
fn report_from_loaded_node(
    node: &dreamvm_host_runtime::Node,
    args: &TopArgs,
) -> Result<TopReport, (u8, String)> {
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
    let reply: Term = reply.decode().map_err(|e| {
        (
            crate::EXIT_INTERNAL,
            format!("unreadable top reply from the local VM: {e}"),
        )
    })?;
    decode_top_term("local", &reply).map_err(|e| (crate::EXIT_INTERNAL, e))
}

/// Loads one BEAM module into the local VM; `what` names it in the failure.
fn load_beam(
    node: &dreamvm_host_runtime::Node,
    what: &str,
    bytes: &[u8],
) -> Result<(), (u8, String)> {
    node.load_beam_bytes_blocking(bytes)
        .map(drop)
        .map_err(|e| (EXIT_EXCEPTION, format!("cannot load {what}: {e}")))
}

/// Loads every `.beam` file at `path` (one file, or the files of a directory).
fn preload_dir_beams(
    node: &dreamvm_host_runtime::Node,
    path: &std::path::Path,
) -> Result<(), (u8, String)> {
    let usage = |e: std::io::Error| {
        (
            EXIT_USAGE,
            format!("cannot read --pa path {}: {e}", path.display()),
        )
    };
    let meta = std::fs::metadata(path).map_err(usage)?;
    let mut files = Vec::new();
    if meta.is_dir() {
        for entry in std::fs::read_dir(path).map_err(usage)? {
            files.push(entry.map_err(usage)?.path());
        }
        files.sort();
    } else if path.extension().and_then(|s| s.to_str()) == Some("beam") {
        files.push(path.to_path_buf());
    } else {
        return Err((
            EXIT_USAGE,
            format!(
                "--pa path {} is neither a directory nor a .beam file",
                path.display()
            ),
        ));
    }
    for file in files
        .iter()
        .filter(|f| f.extension().and_then(|s| s.to_str()) == Some("beam"))
    {
        let bytes = std::fs::read(file)
            .map_err(|e| (EXIT_USAGE, format!("cannot read {}: {e}", file.display())))?;
        load_beam(node, &format!("{}", file.display()), &bytes)?;
    }
    Ok(())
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

/// The distribution cookie from `--cookie-file`, `--cookie`, or `~/.erlang.cookie`.
///
/// Validates `--cookie-file` with OTP's `.erlang.cookie` rules via
/// `erly_epmd::cookie::read_from_path` (regular file, owner-only Unix
/// permissions, printable ASCII body, trailing `\r`/`\n`/space padding after
/// the first line ending stripped).
fn cookie_for(
    args: &TopArgs,
    home_cookie: Option<&std::path::Path>,
) -> Result<String, (u8, String)> {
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
        None if !args.cookie.is_empty() => Ok(args.cookie.clone()),
        None => {
            if let Some(path) = home_cookie {
                let cookie = erly_epmd::cookie::read_from_path(path).map_err(|e| {
                    (
                        EXIT_USAGE,
                        format!(
                            "can't read ~/.erlang.cookie: {e}\n\
                             hint: pass --cookie or --cookie-file explicitly"
                        ),
                    )
                })?;
                return Ok(cookie.as_atom().as_str().to_owned());
            }
            Err((
                EXIT_USAGE,
                "no distribution cookie: pass --cookie, --cookie-file, \
                 or create ~/.erlang.cookie"
                    .into(),
            ))
        }
    }
}

fn home_erlang_cookie() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let path = PathBuf::from(home).join(".erlang.cookie");
    path.is_file().then_some(path)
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
    let uses_home_cookie = args.cookie_file.is_none() && args.cookie.is_empty();
    let home_cookie = uses_home_cookie.then(home_erlang_cookie).flatten();
    let cookie = cookie_for(args, home_cookie.as_deref())?;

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
            .map_err(|error| {
                use erly_dist::tokio::DistTokioError;

                let mut message = format!("could not connect to {peer}: {error}");
                if uses_home_cookie
                    && (matches!(
                        error,
                        DistTokioError::AuthFailed { .. }
                            | DistTokioError::ClosedDuringHandshake { .. }
                            | DistTokioError::PeerStatusNotAllowed
                    ) || matches!(
                        error,
                        DistTokioError::Read(ref source) | DistTokioError::Write(ref source)
                            if matches!(
                                source.kind(),
                                std::io::ErrorKind::UnexpectedEof
                                    | std::io::ErrorKind::ConnectionReset
                                    | std::io::ErrorKind::BrokenPipe
                            )
                    ))
                {
                    message.push_str(
                        "\nhint: override ~/.erlang.cookie with --cookie or --cookie-file",
                    );
                }
                (EXIT_EXCEPTION, message)
            })?;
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
    let total_rust_bytes = dump
        .native_actors
        .iter()
        .fold(0u64, |sum, n| sum.saturating_add(n.rust_heap_bytes));
    // Native records are totalled from their own section; the join to process rows below only
    // decides which rows are native, and its misses are reported rather than dropped.
    let process_pids: std::collections::HashSet<&str> =
        dump.processes.iter().map(|p| p.pid.as_str()).collect();
    let native_without_process_row = dump
        .native_actors
        .iter()
        .filter(|na| !process_pids.contains(na.pid.as_str()))
        .count() as u64;
    let native_vm_bytes = dump
        .native_actors
        .iter()
        .fold(0u64, |sum, n| sum.saturating_add(n.vm_heap_bytes));
    let mut total_vm_bytes = native_vm_bytes;
    let executing_ns_by_pid: std::collections::HashMap<&str, u64> = dump
        .wait_profiles
        .iter()
        .map(|w| (w.pid.as_str(), w.executing_ns))
        .collect();

    let mut rows: Vec<TopProcess> = Vec::with_capacity(dump.processes.len());

    for p in &dump.processes {
        let na = native_by_pid.get(p.pid.as_str()).copied();
        let is_native = na.is_some();
        let vm_b = na
            .map(|n| n.vm_heap_bytes)
            .unwrap_or_else(|| p.stack_heap_words.unwrap_or(0).saturating_mul(8));
        let rust_b = na.map_or(0, |n| n.rust_heap_bytes);
        if na.is_none() {
            total_vm_bytes = total_vm_bytes.saturating_add(vm_b);
        }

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
    let run_queue = schedulers
        .iter()
        .fold(0u64, |sum, s| sum.saturating_add(s.run_queue_len));
    let total_reductions = schedulers
        .iter()
        .fold(0u64, |sum, s| sum.saturating_add(s.reductions));
    let mem_stats = dump.memory.as_ref();
    let code_bytes = mem_stats.and_then(|m| m.code).unwrap_or_else(|| {
        dump.modules.iter().fold(0u64, |sum, m| {
            sum.saturating_add(m.current_size_bytes.unwrap_or(0))
                .saturating_add(m.old_size_bytes.unwrap_or(0))
        })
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
        native_without_process_row: Some(native_without_process_row),
    })
}

/// Decodes the map `dreamvm:top/1` returns, locally or over distribution. Every field the BIF
/// always sends is required and typed: a reply that lacks one, or carries a value of the wrong
/// kind, is an error naming the field, never a zero or placeholder row. Only `grains`, which the
/// BIF sends when asked and compiled in, may be absent.
fn decode_top_term(source: &str, term: &Term) -> Result<TopReport, String> {
    let top = Fields::new(term, "top reply")?;
    let schedulers = top
        .list("schedulers")?
        .iter()
        .enumerate()
        .map(|(i, item)| decode_scheduler(item, &format!("schedulers[{i}]")))
        .collect::<Result<_, _>>()?;
    let memory = decode_memory(top.get("memory")?)?;
    let processes = top
        .list("processes")?
        .iter()
        .enumerate()
        .map(|(i, item)| decode_process(item, &format!("processes[{i}]")))
        .collect::<Result<_, _>>()?;
    let grains = top.find("grains").map(decode_grains_term).transpose()?;

    Ok(TopReport {
        source: source.to_owned(),
        total_processes: top.u64("total_processes")?,
        native_processes: top.u64("native_processes")?,
        total_reductions: top.u64("total_reductions")?,
        run_queue: top.u64("run_queue")?,
        memory,
        schedulers,
        processes,
        grains,
        native_without_process_row: None,
    })
}

fn decode_grains_term(term: &Term) -> Result<TopGrains, String> {
    let gm = Fields::new(term, "grains")?;
    let hot_grains = gm
        .list("hot_grains")?
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let hm = Fields::new(item, &format!("grains.hot_grains[{i}]"))?;
            Ok(TopHotGrain {
                grain_type: hm.atom("grain_type")?,
                kind: hm.atom("kind")?,
                pid: hm.string("pid_str")?,
                epoch: hm.u64("epoch")?,
                mailbox_len: hm.u64("mailbox_len")?,
                turns: hm.u64("turns")?,
                // The grain host reports reductions as its execution measure.
                executing_us: match hm.find("executing_us") {
                    Some(_) => hm.u64("executing_us")?,
                    None => hm.u64("reductions")?,
                },
                memory_bytes: hm.u64("memory_bytes")?,
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(TopGrains {
        registered_types: gm.u64("registered_types")?,
        active_grains: gm.u64("active_grains")?,
        forwarder_stubs: gm.u64("forwarder_stubs")?,
        total_activations: gm.u64("total_activations")?,
        total_passivations: gm.u64("total_passivations")?,
        stale_epoch_kills: gm.u64("stale_epoch_kills")?,
        active_reminders: gm.u64("active_reminders")?,
        activations_in_flight: gm.u64("activations_in_flight")?,
        fast_lane_restores: gm.u64("fast_lane_restores")?,
        etf_fallback_restores: gm.u64("etf_fallback_restores")?,
        hot_grains,
    })
}

fn decode_scheduler(term: &Term, path: &str) -> Result<TopScheduler, String> {
    let m = Fields::new(term, path)?;
    Ok(TopScheduler {
        id: m.u64("id")?,
        run_queue_len: m.u64("run_queue_len")?,
        reductions: m.u64("reductions")?,
        turns: m.u64("turns")?,
    })
}

fn decode_memory(term: &Term) -> Result<TopMemory, String> {
    let m = Fields::new(term, "memory")?;
    let origin_alloc_stripes = m
        .list("origin_alloc_stripes")?
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let sm = Fields::new(t, &format!("memory.origin_alloc_stripes[{i}]"))?;
            Ok(TopStripe {
                slot: sm.u64("slot")?,
                bytes: sm.u64("bytes")?,
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(TopMemory {
        processes_bytes: m.u64("processes_bytes")?,
        native_rust_bytes: m.u64("native_rust_bytes")?,
        code_bytes: m.u64("code_bytes")?,
        total_vm_bytes: m.u64("total_vm_bytes")?,
        origin_alloc_stripes,
    })
}

fn decode_process(term: &Term, path: &str) -> Result<TopProcess, String> {
    let m = Fields::new(term, path)?;
    let is_native = match m.atom("is_native")?.as_str() {
        "true" => true,
        "false" => false,
        _ => return Err(m.wrong("is_native", "true or false")),
    };
    let current_function = match m.get("current_function")? {
        Term::Tuple(elems) if elems.len() == 3 => {
            let (Some(module), Some(function)) = (as_atom(&elems[0]), as_atom(&elems[1])) else {
                return Err(m.wrong("current_function", "an {Module, Function, Arity} tuple"));
            };
            match (as_u64(&elems[2]), &elems[2]) {
                (Some(arity), _) => Some(format!("{module}:{function}/{arity}")),
                // Native processes have no BEAM arity; the VM publishes `-1` and the
                // function names the process kind, so the label carries no arity. An
                // ordinary BEAM row never has one.
                (None, Term::Integer(-1)) if is_native && module == "dreamvm_native" => {
                    Some(format!("{module}:{function}"))
                }
                _ => return Err(m.wrong("current_function", "an {Module, Function, Arity} tuple")),
            }
        }
        Term::Atom(a) if a.as_str() == "undefined" => None,
        _ => {
            return Err(m.wrong(
                "current_function",
                "an {Module, Function, Arity} tuple or undefined",
            ));
        }
    };
    Ok(TopProcess {
        pid: m.string("pid_str")?,
        registered_name: m.opt_atom("registered_name")?,
        status: m.atom("status")?,
        executing_us: m.u64("executing_us")?,
        memory_bytes: m.u64("memory_bytes")?,
        vm_heap_bytes: m.u64("vm_heap_bytes")?,
        rust_heap_bytes: m.u64("rust_heap_bytes")?,
        mailbox_len: m.u64("mailbox_len")?,
        current_function,
        is_native,
        home: m.opt_atom("home")?,
        native_type: m.opt_atom("native_type")?,
    })
}

/// The atom-keyed fields of one map in a top reply, with the path used in error messages.
struct Fields<'a> {
    pairs: &'a [(Term, Term)],
    path: String,
}

impl<'a> Fields<'a> {
    fn new(term: &'a Term, path: &str) -> Result<Self, String> {
        match term {
            Term::Map(pairs) => Ok(Self {
                pairs,
                path: path.to_owned(),
            }),
            other => Err(format!("{path} must be a map, got {other:?}")),
        }
    }

    fn find(&self, key: &str) -> Option<&'a Term> {
        self.pairs.iter().find_map(|(k, v)| match k {
            Term::Atom(a) if a.as_str() == key => Some(v),
            _ => None,
        })
    }

    fn wrong(&self, key: &str, expected: &str) -> String {
        format!("{}.{key} must be {expected}", self.path)
    }

    fn get(&self, key: &str) -> Result<&'a Term, String> {
        self.find(key)
            .ok_or_else(|| format!("{}.{key} is missing", self.path))
    }

    fn u64(&self, key: &str) -> Result<u64, String> {
        as_u64(self.get(key)?).ok_or_else(|| self.wrong(key, "a non-negative integer"))
    }

    fn atom(&self, key: &str) -> Result<String, String> {
        as_atom(self.get(key)?).ok_or_else(|| self.wrong(key, "an atom"))
    }

    /// An atom, or `undefined` for none.
    fn opt_atom(&self, key: &str) -> Result<Option<String>, String> {
        self.atom(key).map(|a| (a != "undefined").then_some(a))
    }

    fn string(&self, key: &str) -> Result<String, String> {
        match self.get(key)? {
            Term::Binary(bytes) => {
                String::from_utf8(bytes.clone()).map_err(|_| self.wrong(key, "a UTF-8 binary"))
            }
            _ => Err(self.wrong(key, "a binary")),
        }
    }

    fn list(&self, key: &str) -> Result<&'a [Term], String> {
        match self.get(key)? {
            Term::Nil => Ok(&[]),
            Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => Ok(elements),
            _ => Err(self.wrong(key, "a proper list")),
        }
    }
}

fn as_atom(term: &Term) -> Option<String> {
    match term {
        Term::Atom(a) => Some(a.as_str().to_owned()),
        _ => None,
    }
}

fn as_u64(term: &Term) -> Option<u64> {
    match term {
        Term::SmallInteger(v) => Some(u64::from(*v)),
        Term::Integer(v) => u64::try_from(*v).ok(),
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
        assert_eq!(cookie_for(&args, None).expect("cookie"), "secret-cookie");

        // OTP accepts spaces after the first line ending as trailing padding.
        write_private(b"secret-cookie\n   \r\n");
        assert_eq!(cookie_for(&args, None).expect("cookie"), "secret-cookie");

        write_private(b" leading-kept \n");
        assert_eq!(cookie_for(&args, None).expect("cookie"), " leading-kept ");

        for empty in [b"".as_slice(), b"\n", b"\r\n"] {
            write_private(empty);
            assert_eq!(
                cookie_for(&args, None)
                    .expect_err("empty cookie rejected")
                    .0,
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
                cookie_for(&args, None)
                    .expect_err("group/other-readable cookie rejected")
                    .0,
                EXIT_USAGE
            );
        }

        // Non-regular targets (e.g. directories and FIFOs) are rejected without hanging.
        let dir_args =
            parse(&["--cookie-file", dir.path().to_str().expect("utf-8 dir")]).expect("parse");
        assert_eq!(
            cookie_for(&dir_args, None)
                .expect_err("directory rejected")
                .0,
            EXIT_USAGE
        );

        assert_eq!(
            cookie_for(&parse(&["--cookie", "c"]).expect("parse"), Some(&path)).expect("cookie"),
            "c"
        );
        assert!(parse(&["--cookie", "c", "--cookie-file", "f"]).is_err());

        let missing = parse(&["--cookie-file", "/nonexistent/vm.cookie"]).expect("parse");
        assert_eq!(
            cookie_for(&missing, Some(&path))
                .expect_err("missing file")
                .0,
            EXIT_USAGE
        );
    }

    #[test]
    fn home_cookie_is_used_only_as_a_fallback() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(".erlang.cookie");
        std::fs::write(&path, "home-cookie\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let args = parse(&[]).unwrap();
        assert_eq!(cookie_for(&args, Some(&path)).unwrap(), "home-cookie");
        assert_eq!(cookie_for(&args, None).unwrap_err().0, EXIT_USAGE);

        std::fs::write(&path, "").unwrap();
        let (code, message) = cookie_for(&args, Some(&path)).unwrap_err();
        assert_eq!(code, EXIT_USAGE);
        assert!(message.contains("--cookie or --cookie-file"), "{message}");
    }

    fn atom(name: &str) -> Term {
        Term::Atom(Atom::from_utf8(name.as_bytes()).expect("ASCII atom"))
    }

    fn map(pairs: Vec<(&str, Term)>) -> Term {
        Term::Map(pairs.into_iter().map(|(k, v)| (atom(k), v)).collect())
    }

    fn int(n: u32) -> Term {
        Term::SmallInteger(u8::try_from(n).expect("small test value"))
    }

    fn list(items: Vec<Term>) -> Term {
        Term::List {
            elements: items,
            tail: Box::new(Term::Nil),
        }
    }

    fn process_row() -> Vec<(&'static str, Term)> {
        vec![
            ("pid_str", Term::Binary(b"<0.42.0>".to_vec())),
            ("registered_name", atom("undefined")),
            ("status", atom("waiting")),
            ("executing_us", int(1)),
            ("memory_bytes", int(2)),
            ("vm_heap_bytes", int(3)),
            ("rust_heap_bytes", int(4)),
            ("mailbox_len", int(0)),
            ("current_function", atom("undefined")),
            ("is_native", atom("false")),
            ("home", atom("undefined")),
            ("native_type", atom("undefined")),
        ]
    }

    fn top_reply(processes: Vec<Term>) -> Vec<(&'static str, Term)> {
        let memory = map(vec![
            ("processes_bytes", int(1)),
            ("native_rust_bytes", int(2)),
            ("code_bytes", int(3)),
            ("total_vm_bytes", int(6)),
            (
                "origin_alloc_stripes",
                list(vec![map(vec![("slot", int(0)), ("bytes", int(9))])]),
            ),
        ]);
        let sched = map(vec![
            ("id", int(1)),
            ("run_queue_len", int(0)),
            ("reductions", int(7)),
            ("turns", int(8)),
        ]);
        vec![
            ("schedulers", list(vec![sched])),
            ("memory", memory),
            ("processes", list(processes)),
            ("total_processes", int(1)),
            ("native_processes", int(0)),
            ("total_reductions", int(7)),
            ("run_queue", int(0)),
        ]
    }

    #[test]
    fn zero_row_limit_is_a_usage_error_for_every_source() {
        for source in [&[][..], &["--node", "a@b"], &["--dump", "f"]] {
            let mut args = vec!["--limit", "0"];
            args.extend_from_slice(source);
            let err = parse(&args).expect_err("limit 0 rejected before any source runs");
            assert!(err.to_string().contains("at least 1"), "{err}");
        }
        assert_eq!(parse(&["--limit", "1"]).unwrap().limit, 1);
        assert!(parse(&["--limit", "-3"]).is_err());
    }

    #[test]
    fn top_reply_fields_are_required_and_typed_not_defaulted() {
        let ok = map(top_reply(vec![map(process_row())]));
        let report = decode_top_term("local", &ok).expect("complete reply decodes");
        assert_eq!(report.processes[0].pid, "<0.42.0>");
        assert_eq!(report.processes[0].status, "waiting");
        assert_eq!(report.memory.origin_alloc_stripes[0].bytes, 9);
        assert!(
            report.grains.is_none(),
            "an absent grains section stays absent"
        );

        // A row without its pid is an error, not an `<unknown>` row.
        let mut row = process_row();
        row.retain(|(k, _)| *k != "pid_str");
        let err = decode_top_term("local", &map(top_reply(vec![map(row)]))).unwrap_err();
        assert!(err.contains("processes[0].pid_str is missing"), "{err}");

        // A metric of the wrong kind is an error, not zero.
        let mut row = process_row();
        row[3] = ("executing_us", atom("lots"));
        let err = decode_top_term("n@h", &map(top_reply(vec![map(row)]))).unwrap_err();
        assert!(
            err.contains("processes[0].executing_us must be a non-negative integer"),
            "{err}"
        );

        // A malformed memory field fails the whole report.
        let mut reply = top_reply(vec![]);
        reply[1] = (
            "memory",
            map(vec![
                ("processes_bytes", int(1)),
                ("origin_alloc_stripes", Term::Nil),
            ]),
        );
        let err = decode_top_term("local", &map(reply)).unwrap_err();
        assert!(err.contains("memory.native_rust_bytes is missing"), "{err}");

        // Present-but-invalid grains differ from an omitted section.
        let mut reply = top_reply(vec![]);
        reply.push(("grains", Term::Nil));
        let err = decode_top_term("local", &map(reply)).unwrap_err();
        assert!(err.contains("grains must be a map"), "{err}");
    }

    #[test]
    fn local_vm_load_failures_name_what_could_not_load() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start local VM");
        let err = load_beam(vm.node(), "the built-in test module", b"not a beam").unwrap_err();
        assert_eq!(err.0, EXIT_EXCEPTION);
        assert!(
            err.1.contains("cannot load the built-in test module"),
            "{}",
            err.1
        );
        load_beam(
            vm.node(),
            "the built-in dreamvm module",
            dreamvm_host_runtime::DREAMVM_MODULE_BEAM,
        )
        .expect("the monitor module loads");

        let tmp = tempfile::tempdir().unwrap();
        let err = preload_dir_beams(vm.node(), &tmp.path().join("missing")).unwrap_err();
        assert_eq!(err.0, EXIT_USAGE);
        assert!(err.1.contains("cannot read --pa path"), "{}", err.1);
        let note = tmp.path().join("notes.txt");
        std::fs::write(&note, b"x").unwrap();
        assert!(
            preload_dir_beams(vm.node(), &note)
                .unwrap_err()
                .1
                .contains("neither a directory")
        );
        std::fs::write(tmp.path().join("bad.beam"), b"junk").unwrap();
        let err = preload_dir_beams(vm.node(), tmp.path()).unwrap_err();
        assert!(err.1.contains("bad.beam"), "{}", err.1);
    }

    #[test]
    fn offline_native_totals_come_from_the_native_section() {
        use dreamvm_host_runtime::logging::crashdump::{
            CrashDump, NativeActorEntry, ProcessInfo, write_crashdump,
        };
        let mut dump = CrashDump::new("top", "2026-12-07T00:00:00Z", "DREAM test");
        dump.processes = vec![
            ProcessInfo {
                pid: "<0.1.0>".into(),
                registered_name: None,
                state: "waiting".into(),
                spawned_as: None,
                current_function: None,
                reductions: None,
                stack_heap_words: Some(10),
                message_queue_len: None,
            },
            ProcessInfo {
                pid: "<0.2.0>".into(),
                registered_name: None,
                state: "waiting".into(),
                spawned_as: None,
                current_function: None,
                reductions: None,
                stack_heap_words: Some(1),
                message_queue_len: None,
            },
        ];
        let native = |pid: &str, vm: u64, rust: u64| NativeActorEntry {
            pid: pid.into(),
            type_name: "svc".into(),
            home: "async".into(),
            vm_heap_bytes: vm,
            rust_heap_bytes: rust,
            suspend_point: "none".into(),
            held_resources: Vec::new(),
            inspected_state: None,
            panic_backtrace: None,
        };
        // `<0.2.0>` joins its process row; `<0.9.0>` has none.
        dump.native_actors = vec![native("<0.2.0>", 100, 7), native("<0.9.0>", 1000, 30)];
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("top.dump");
        let mut bytes = Vec::new();
        write_crashdump(&dump, &mut bytes).unwrap();
        std::fs::write(&path, bytes).unwrap();

        let args = parse(&["--dump", path.to_str().unwrap()]).unwrap();
        let report = report_from_dump(&path, &args).unwrap();
        assert_eq!(report.native_processes, 2);
        assert_eq!(report.memory.native_rust_bytes, 37);
        // `<0.1.0>` heap words, plus both native records' VM heaps, once each.
        assert_eq!(report.memory.processes_bytes, 80 + 100 + 1000);
        assert_eq!(report.native_without_process_row, Some(1));
        assert_eq!(report.processes.len(), 2);
        assert!(render_human_table(&report).contains("1 native record(s) have no process row"));
    }

    /// A process the VM runs natively in Rust.
    struct Vault;

    impl dreamvm_host_runtime::TypedGenServer for Vault {
        type Calls = dreamvm_host_runtime::NoMessage;
        type Cast = dreamvm_host_runtime::NoMessage;
        type Info = dreamvm_host_runtime::NoMessage;
    }

    #[test]
    fn live_native_process_row_decodes_with_its_native_function_label() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start local VM");
        load_beam(
            vm.node(),
            "the built-in dreamvm module",
            dreamvm_host_runtime::DREAMVM_MODULE_BEAM,
        )
        .expect("the monitor module loads");
        let vault = vm
            .node()
            .spawn_service_once_blocking(Vault)
            .expect("native service spawns");

        let args = parse(&["--native"]).unwrap();
        let report = report_from_loaded_node(vm.node(), &args).expect("native rows decode");
        let row = report
            .processes
            .iter()
            .find(|p| p.is_native)
            .expect("the native service has a row");
        let label = row.current_function.as_deref().expect("native label kept");
        assert!(label.starts_with("dreamvm_native:"), "{label}");
        assert!(!label.contains('/'), "native rows carry no arity: {label}");
        drop(vault);
    }

    #[test]
    fn native_arity_sentinel_decodes_only_on_native_rows() {
        let row_with = |native: bool, module: &str, arity: Term| {
            let mut row = process_row();
            row[8] = (
                "current_function",
                Term::Tuple(vec![atom(module), atom("worker"), arity]),
            );
            row[9] = ("is_native", atom(if native { "true" } else { "false" }));
            decode_top_term("local", &map(top_reply(vec![map(row)])))
        };
        let mfa = |arity: Term| row_with(true, "dreamvm_native", arity);
        assert_eq!(
            mfa(Term::Integer(-1)).unwrap().processes[0]
                .current_function
                .as_deref(),
            Some("dreamvm_native:worker")
        );
        assert_eq!(
            mfa(int(2)).unwrap().processes[0]
                .current_function
                .as_deref(),
            Some("dreamvm_native:worker/2")
        );
        assert!(mfa(Term::Integer(-2)).is_err());
        // An ordinary BEAM row, or another module, never carries the sentinel.
        assert!(row_with(false, "dreamvm_native", Term::Integer(-1)).is_err());
        assert!(row_with(false, "lists", Term::Integer(-1)).is_err());
        assert!(row_with(true, "lists", Term::Integer(-1)).is_err());
        assert_eq!(
            row_with(false, "lists", int(2)).unwrap().processes[0]
                .current_function
                .as_deref(),
            Some("lists:worker/2")
        );
    }

    #[test]
    fn offline_totals_saturate_at_the_u64_boundary() {
        use dreamvm_host_runtime::logging::crashdump::{
            CrashDump, ModuleInfo, NativeActorEntry, SchedulerInfo, write_crashdump,
        };
        let mut dump = CrashDump::new("top", "2026-12-07T00:00:00Z", "DREAM test");
        dump.schedulers = (1..=2)
            .map(|id| SchedulerInfo {
                id,
                current_process: None,
                run_queue_len: Some(u64::MAX),
                reductions: Some(u64::MAX),
                turns: None,
            })
            .collect();
        dump.modules = ["a", "b"]
            .into_iter()
            .map(|name| ModuleInfo {
                name: name.to_owned(),
                current_size_bytes: Some(u64::MAX),
                old_size_bytes: Some(u64::MAX),
            })
            .collect();
        dump.native_actors = ["<0.2.0>", "<0.3.0>"]
            .into_iter()
            .map(|pid| NativeActorEntry {
                pid: pid.into(),
                type_name: "svc".into(),
                home: "async".into(),
                vm_heap_bytes: u64::MAX,
                rust_heap_bytes: u64::MAX,
                suspend_point: "none".into(),
                held_resources: Vec::new(),
                inspected_state: None,
                panic_backtrace: None,
            })
            .collect();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("top.dump");
        let mut bytes = Vec::new();
        write_crashdump(&dump, &mut bytes).unwrap();
        std::fs::write(&path, bytes).unwrap();

        let args = parse(&["--dump", path.to_str().unwrap()]).unwrap();
        let report = report_from_dump(&path, &args).expect("sums saturate rather than panic");
        assert_eq!(report.total_reductions, u64::MAX);
        assert_eq!(report.run_queue, u64::MAX);
        assert_eq!(report.memory.native_rust_bytes, u64::MAX);
        assert_eq!(report.memory.code_bytes, u64::MAX);
        assert_eq!(report.memory.total_vm_bytes, u64::MAX);
    }
}
