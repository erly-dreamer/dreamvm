//! `dreamvm-cli cluster`: operator surface to inspect / drive the cluster
//! (v0.5 Z1).
//!
//! ## Honest scope
//!
//! DREAM has no node-local control-plane socket yet, so `cluster` cannot attach
//! to a *separately running* `dreamvm daemon` and ask it for its peer list.
//! What it can do honestly is the `net_adm:ping` shape: bring up a transient
//! hidden node of its own, dial a named peer, and report whether the dist
//! handshake succeeded and which nodes that connection then sees. That is a
//! genuine cluster probe (it exercises EPMD lookup + the real dist handshake),
//! not a claim about a daemon's internal state.
//!
//! - `cluster ping <peer> --name <self> --cookie <c>` -- dial `<peer>` and
//!   report `pong` (connected) or `pang` (unreachable), mirroring
//!   `net_adm:ping/1`.
//! - `cluster nodes <peer> --name <self> --cookie <c>` -- dial `<peer>` and
//!   print the node names the connection enumerates (`nodes/0` semantics from
//!   the prober's vantage: the peer it just connected to).
//! - `cluster status <peer> --name <self> --cookie <c>` -- dial `<peer>` and
//!   query it via OTP `rpc:call` for connected nodes, hidden nodes, and uptime.
//!   Uses `erly-rpc-tokio`'s `AsyncClient` to drive the dist connection directly
//!   without a running DREAM scheduler, matching the `erly-code-tokio` pattern.
//!
//! Attaching to a live daemon to read its full pool (a control-plane RPC) is a
//! deferred follow-on; it needs an IPC surface the daemon does not expose yet.

use std::sync::Arc;

use clap::{Args, Subcommand};
use dreamvm_atom_table::AtomTable;
use dreamvm_node::DreamNode;
use dreamvm_process::ProcessTable;
use erly_erldist_tokio::{ConnectOptions, DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_etf::Term;
use erly_rpc::{LocalCaller, Rpc, RpcEnvelope};
use erly_rpc_tokio::{AsyncClient, DriveError};
use erly_symbols::{Atom, NodeName};

use crate::{EXIT_EXCEPTION, EXIT_SUCCESS, EXIT_USAGE};

/// Arguments for `dreamvm-cli cluster`.
#[derive(Args, Debug)]
pub struct ClusterArgs {
    #[command(subcommand)]
    pub what: ClusterWhat,
}

/// The `cluster` sub-subcommands.
#[derive(Subcommand, Debug)]
pub enum ClusterWhat {
    /// Dial a peer and report reachability (`net_adm:ping/1`: `pong`/`pang`).
    Ping(ProbeArgs),
    /// Dial a peer and list the nodes the connection enumerates.
    Nodes(ProbeArgs),
    /// Dial a peer and query it for status: connected nodes, hidden nodes,
    /// and uptime. Issues real OTP `rpc:call` requests over the dist
    /// connection (no local scheduler required).
    Status(ProbeArgs),
    /// Dial a peer and report whether an OTP application is `running` vs
    /// `loaded`/absent on it. Issues `application:which_applications/0` +
    /// `application:loaded_applications/0` over `rpc:call`. The R5b probe for
    /// distributed-application placement: `my_app` must be `running` on the
    /// primary node and `loaded` (or absent) on the standby.
    AppStatus(AppStatusArgs),
}

/// Arguments for `cluster app-status <app> <peer>`.
#[derive(Args, Debug)]
pub struct AppStatusArgs {
    /// The OTP application to query (e.g. `my_app`).
    pub app: String,
    /// The peer node name to dial (`name@host`).
    pub peer: String,
    /// This prober's own (transient, hidden) node name.
    #[arg(
        long = "name",
        value_name = "NODE",
        default_value = "dream_probe@127.0.0.1"
    )]
    pub name: String,
    /// The shared distribution cookie. Must match the peer's cookie.
    #[arg(long = "cookie", value_name = "COOKIE", default_value = "")]
    pub cookie: String,
    /// The EPMD address to resolve the peer's dist port through (`host:port`).
    /// Defaults to the standard `127.0.0.1:4369`. Set this when the daemon runs
    /// against a private / embedded EPMD on a non-standard port (CB-5).
    #[arg(long = "epmd-address", value_name = "ADDR")]
    pub epmd_address: Option<String>,
}

/// Shared arguments for the connect-and-report probes.
#[derive(Args, Debug)]
pub struct ProbeArgs {
    /// The peer node name to dial (`name@host`).
    pub peer: String,
    /// This prober's own (transient, hidden) node name. Defaults to
    /// `dream_probe@127.0.0.1`.
    #[arg(
        long = "name",
        value_name = "NODE",
        default_value = "dream_probe@127.0.0.1"
    )]
    pub name: String,
    /// The shared distribution cookie. Must match the peer's cookie.
    #[arg(long = "cookie", value_name = "COOKIE", default_value = "")]
    pub cookie: String,
}

/// Run `cluster`. Returns the process exit code.
pub fn run(args: ClusterArgs) -> std::process::ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: failed to build tokio runtime: {e}");
            return std::process::ExitCode::from(EXIT_USAGE);
        }
    };
    let code = runtime.block_on(async {
        match args.what {
            ClusterWhat::Ping(p) => probe_ping(p).await,
            ClusterWhat::Nodes(p) => probe_nodes(p).await,
            ClusterWhat::Status(p) => probe_status(p).await,
            ClusterWhat::AppStatus(p) => probe_app_status(p).await,
        }
    });
    std::process::ExitCode::from(code)
}

/// Build a transient hidden prober node and dial the peer. Returns the
/// connected `DreamNode` + its `ProcessTable` on success, or an exit code on a
/// usage / connect failure.
async fn dial(args: &ProbeArgs) -> Result<(DreamNode, ProcessTable), u8> {
    // RPC helper -- prober is a transient hidden node; atoms are ephemeral and
    // never shared with the daemon scheduler. No need to thread the canonical table.
    let atoms = Arc::new(AtomTable::default());
    let proc_table = ProcessTable::new(Arc::clone(&atoms));
    let mut node = match DreamNode::start(&args.name, &args.cookie, atoms) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("error: invalid prober node name {:?}: {e}", args.name);
            return Err(EXIT_USAGE);
        }
    };
    match node.connect(&args.peer).await {
        Ok(()) => Ok((node, proc_table)),
        Err(e) => {
            eprintln!("error: could not reach {}: {e}", args.peer);
            Err(EXIT_EXCEPTION)
        }
    }
}

/// `cluster ping`: `pong` if the handshake succeeded, `pang` otherwise.
async fn probe_ping(args: ProbeArgs) -> u8 {
    match dial(&args).await {
        Ok((mut node, _)) => {
            println!("pong");
            node.disconnect(&args.peer).await;
            EXIT_SUCCESS
        }
        // `pang` is the expected "unreachable" answer, not an internal fault;
        // print it on stdout (net_adm:ping returns `pang` as a value) and use
        // the runtime-exception exit class for "peer not reachable".
        Err(code) => {
            println!("pang");
            code
        }
    }
}

/// `cluster nodes`: list the node names the connection enumerates.
async fn probe_nodes(args: ProbeArgs) -> u8 {
    match dial(&args).await {
        Ok((mut node, _)) => {
            // From the prober's vantage the connected set is the peer it dialed
            // (plus any the handshake surfaced). Honest about what is wired: we
            // report the pool this connection produced, not a claim about the
            // peer's own full cluster view.
            for name in node.nodes_connected() {
                println!("{name}");
            }
            node.disconnect(&args.peer).await;
            EXIT_SUCCESS
        }
        Err(code) => code,
    }
}

// ---------------------------------------------------------------------------
// cluster status: RPC-based probe via erly-rpc-tokio
// ---------------------------------------------------------------------------

/// Error type for the status probe. Implements `From<DriveError<_>>` so it
/// works as the `E` parameter of `AsyncClient<_, StatusRpcError>`.
///
/// Pattern mirrors `erly-code-tokio::CodeTokioClientError`.
#[derive(Debug, thiserror::Error)]
enum StatusRpcError {
    #[error("rpc round-trip timed out for {call}")]
    Timeout { call: &'static str },
    #[error("dist channel went down before {call} completed")]
    NodeDown { call: &'static str },
    #[error("async driver task ended unexpectedly during {call}")]
    DriverGone { call: &'static str },
    #[error("adapter error: {0}")]
    Adapter(Box<dyn std::error::Error + Send + Sync>),
}

impl<E: std::error::Error + Send + Sync + 'static> From<DriveError<E>> for StatusRpcError {
    fn from(e: DriveError<E>) -> Self {
        match e {
            DriveError::Timeout { label, .. } => Self::Timeout { call: label },
            DriveError::NodeDown { label, .. } => Self::NodeDown { call: label },
            DriveError::Adapter(e) => Self::Adapter(Box::new(e)),
            DriveError::DriverGone { label } => Self::DriverGone { call: label },
        }
    }
}

/// Issue one `rpc:call` and return the raw ETF reply term.
async fn rpc_call(
    client: &AsyncClient<erly_erldist_tokio::DistConnection, StatusRpcError>,
    module: &str,
    function: &str,
    args: Term,
    label: &'static str,
) -> Result<Term, StatusRpcError> {
    let module = Atom::from_utf8(module.as_bytes()).expect("module atom is valid ASCII");
    let function = Atom::from_utf8(function.as_bytes()).expect("function atom is valid ASCII");
    let env = RpcEnvelope {
        module,
        function,
        args,
        label,
    };
    client.run_rpc(env).await
}

/// Build a proper Erlang list from a single atom argument.
fn atom_arg_list(atom_str: &str) -> Term {
    let a = Atom::from_utf8(atom_str.as_bytes()).expect("atom is valid ASCII");
    Term::List {
        elements: vec![Term::Atom(a)],
        tail: Box::new(Term::Nil),
    }
}

/// Decode an ETF term as a list of atom node names.
fn decode_node_list(term: &Term) -> Vec<String> {
    match term {
        Term::Nil => Vec::new(),
        Term::List { elements, .. } => elements
            .iter()
            .filter_map(|e| {
                if let Term::Atom(a) = e {
                    Some(a.as_str().to_owned())
                } else {
                    None
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Decode `erlang:statistics(uptime)` result: `{WallClock, Uptime}` tuple.
/// Returns uptime in milliseconds, or `None` if the reply shape is unexpected.
fn decode_uptime_ms(term: &Term) -> Option<u64> {
    // OTP returns `{TotalWallClockTime, TimeSinceLastCall}` as two integers.
    // The first element is the VM uptime in milliseconds since boot.
    if let Term::Tuple(elems) = term
        && let Some(first) = elems.first()
    {
        return match first {
            Term::SmallInteger(v) => Some(*v as u64),
            Term::Integer(v) if *v >= 0 => Some(*v as u64),
            Term::BigInt(b) => {
                use erly_etf::Sign;
                // Negative uptime doesn't happen; return None.
                if b.sign == Sign::Negative {
                    return None;
                }
                // digits is little-endian base-256; fold into u64.
                b.digits.iter().rev().try_fold(0u64, |acc, &limb| {
                    acc.checked_mul(256)?.checked_add(limb as u64)
                })
            }
            _ => None,
        };
    }
    None
}

/// Format milliseconds as `Xd Yh Zm Ws` for human display.
fn format_uptime(ms: u64) -> String {
    let secs = ms / 1000;
    let mins = secs / 60;
    let hours = mins / 60;
    let days = hours / 24;
    if days > 0 {
        format!("{}d {}h {}m {}s", days, hours % 24, mins % 60, secs % 60)
    } else if hours > 0 {
        format!("{}h {}m {}s", hours, mins % 60, secs % 60)
    } else if mins > 0 {
        format!("{}m {}s", mins, secs % 60)
    } else {
        format!("{}s", secs)
    }
}

/// `cluster status`: connect to a peer and query it via OTP `rpc:call` for
/// connected nodes, hidden nodes, and VM uptime.
///
/// Uses `erly-rpc-tokio`'s `AsyncClient` to drive the dist connection directly
/// (no local DREAM scheduler required). Pattern mirrors `erly-code-tokio`.
///
/// # OTP citations
///
/// - `erlang:nodes/1` with `connected` arg: `lib/kernel/src/net_kernel.erl`
///   `nodes/1` returns visible + hidden peers.
/// - `erlang:nodes/1` with `hidden` arg: returns only hidden peers.
/// - `erlang:statistics(uptime)`: `erts/emulator/beam/erl_bif_info.c`,
///   returns `{WallClockMs, TimeSinceLastCallMs}`.
async fn probe_status(args: ProbeArgs) -> u8 {
    // --- Phase 1: parse node names and build a HandshakeIdentity. ---
    let local_name = match NodeName::parse(&args.name) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("error: invalid prober node name {:?}: {e}", args.name);
            return EXIT_USAGE;
        }
    };
    let peer_name = match NodeName::parse(&args.peer) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("error: invalid peer node name {:?}: {e}", args.peer);
            return EXIT_USAGE;
        }
    };

    // The handshake identity: a hidden node (no Published flag) so the prober
    // does not pollute the peer's `nodes/0`. Creation 0 is fine for the
    // initiator -- the acceptor assigns a real creation; the LocalCaller will
    // be built from the post-handshake identity (which has the negotiated
    // creation). We set a non-zero creation here so `LocalCaller::try_from`
    // succeeds if the handshake preserves it.
    let dflags = DFlags::default();
    let identity = HandshakeIdentity::new(local_name, 1, HandshakeRole::Initiator, dflags);

    let opts = ConnectOptions::default();

    // --- Phase 2: connect via erly-erldist-tokio directly (bypassing DreamNode
    //     so we can drive the connection with the erly-rpc-tokio AsyncClient). ---
    let conn = match erly_erldist_tokio::connect(&identity, &peer_name, &args.cookie, &opts).await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: could not connect to {}: {e}", args.peer);
            return EXIT_EXCEPTION;
        }
    };

    // After the handshake the connection carries the negotiated creation;
    // build the LocalCaller from it.
    let creation = conn.local_creation();
    let local_for_rpc = match LocalCaller::try_from_raw(conn.local_node_name().clone(), creation) {
        Some(lc) => lc,
        None => {
            // creation == 0 means the peer did not assign one (hidden/local
            // mode). Fall back to creation = 1 (non-zero sentinel; the peer's
            // reply will arrive and be matched by alias/ref regardless).
            LocalCaller::try_from_raw(conn.local_node_name().clone(), 1)
                .expect("creation = 1 is non-zero")
        }
    };

    // `spawn_negotiated` reflects whether DFLAG_SPAWN was negotiated; required
    // for erpc_call. For the legacy rex path (rpc:call), it is irrelevant
    // but Rpc::new requires the flag for safety.
    let spawn_negotiated = conn.negotiated_flags().contains(DFlag::Spawn);
    let rpc = Rpc::new(local_for_rpc, spawn_negotiated);

    // Spawn the drive loop task and get an AsyncClient handle.
    let client: AsyncClient<erly_erldist_tokio::DistConnection, StatusRpcError> =
        AsyncClient::spawn(conn, rpc);

    // --- Phase 3: issue the RPC queries. ---

    // erlang:nodes(connected) -- visible + hidden peers
    let connected_nodes = match rpc_call(
        &client,
        "erlang",
        "nodes",
        atom_arg_list("connected"),
        "erlang:nodes(connected)",
    )
    .await
    {
        Ok(term) => decode_node_list(&term),
        Err(e) => {
            eprintln!("warning: erlang:nodes(connected) failed: {e}");
            vec![]
        }
    };

    // erlang:nodes(hidden)
    let hidden_nodes = match rpc_call(
        &client,
        "erlang",
        "nodes",
        atom_arg_list("hidden"),
        "erlang:nodes(hidden)",
    )
    .await
    {
        Ok(term) => decode_node_list(&term),
        Err(e) => {
            eprintln!("warning: erlang:nodes(hidden) failed: {e}");
            vec![]
        }
    };

    // erlang:statistics(uptime)
    let uptime_ms = match rpc_call(
        &client,
        "erlang",
        "statistics",
        atom_arg_list("uptime"),
        "erlang:statistics(uptime)",
    )
    .await
    {
        Ok(term) => decode_uptime_ms(&term),
        Err(e) => {
            eprintln!("warning: erlang:statistics(uptime) failed: {e}");
            None
        }
    };

    // Visible nodes = connected minus hidden.
    let hidden_set: std::collections::HashSet<_> = hidden_nodes.iter().collect();
    let visible_nodes: Vec<_> = connected_nodes
        .iter()
        .filter(|n| !hidden_set.contains(*n))
        .collect();

    // --- Phase 4: display the results. ---
    println!("node:    {}", args.peer);
    println!(
        "visible: {}",
        if visible_nodes.is_empty() {
            "(none)".to_owned()
        } else {
            visible_nodes
                .iter()
                .map(|n| n.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    println!(
        "hidden:  {}",
        if hidden_nodes.is_empty() {
            "(none)".to_owned()
        } else {
            hidden_nodes
                .iter()
                .map(|n| n.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    println!(
        "mesh:    {} visible, {} hidden, {} total",
        visible_nodes.len(),
        hidden_nodes.len(),
        connected_nodes.len()
    );
    match uptime_ms {
        Some(ms) => println!("uptime:  {}", format_uptime(ms)),
        None => println!("uptime:  (unavailable)"),
    }

    // Shut down the driver task cleanly.
    client.shutdown().await;

    EXIT_SUCCESS
}

// ---------------------------------------------------------------------------
// cluster app-status: distributed-application placement probe (R5b)
// ---------------------------------------------------------------------------

/// Whether `app_name` appears as the first element of any `{App, _, _}` tuple in
/// an `application:which_applications/0` / `loaded_applications/0` result list.
///
/// OTP returns `[{Application :: atom(), Description :: string(), Vsn ::
/// string()}]`; we only inspect the first element (the app atom).
fn app_in_list(term: &Term, app_name: &str) -> bool {
    let elements = match term {
        Term::List { elements, .. } => elements,
        _ => return false,
    };
    elements.iter().any(|entry| {
        matches!(entry, Term::Tuple(t)
            if matches!(t.first(), Some(Term::Atom(a)) if a.as_str() == app_name))
    })
}

/// `cluster app-status <app> <peer>`: report whether `<app>` is `running` vs
/// `loaded`/absent on `<peer>`.
///
/// Dials the peer as a transient hidden node and issues
/// `application:which_applications/0` (running apps) +
/// `application:loaded_applications/0` (loaded-but-maybe-not-running apps) over
/// `rpc:call`, then classifies:
///
///   * `running` -- the app is in `which_applications/0`.
///   * `loaded`  -- not running, but present in `loaded_applications/0`.
///   * `absent`  -- in neither list.
///
/// Prints exactly one of `running` / `loaded` / `absent` on stdout (so a test
/// harness can match it), plus a human note on stderr. This is the external
/// probe for the R5b distributed-application differential: a `{distributed,
/// App, [n1, n2]}` app must be `running` on n1 (primary) and `loaded` on n2
/// (standby) -- exactly C BEAM's behaviour.
///
/// OTP refs: `application.erl::which_applications/0` +
/// `application.erl::loaded_applications/0`.
async fn probe_app_status(args: AppStatusArgs) -> u8 {
    let local_name = match NodeName::parse(&args.name) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("error: invalid prober node name {:?}: {e}", args.name);
            return EXIT_USAGE;
        }
    };
    let peer_name = match NodeName::parse(&args.peer) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("error: invalid peer node name {:?}: {e}", args.peer);
            return EXIT_USAGE;
        }
    };

    let dflags = DFlags::default();
    let identity = HandshakeIdentity::new(local_name, 1, HandshakeRole::Initiator, dflags);
    let mut opts = ConnectOptions::default();
    if let Some(addr) = &args.epmd_address {
        match addr.parse() {
            Ok(sock) => opts.epmd_address = sock,
            Err(e) => {
                eprintln!("error: --epmd-address must be a host:port address, got {addr:?}: {e}");
                return EXIT_USAGE;
            }
        }
    }

    let conn = match erly_erldist_tokio::connect(&identity, &peer_name, &args.cookie, &opts).await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: could not connect to {}: {e}", args.peer);
            return EXIT_EXCEPTION;
        }
    };

    let creation = conn.local_creation();
    let local_for_rpc = LocalCaller::try_from_raw(conn.local_node_name().clone(), creation)
        .or_else(|| LocalCaller::try_from_raw(conn.local_node_name().clone(), 1))
        .expect("creation = 1 is non-zero");
    let spawn_negotiated = conn.negotiated_flags().contains(DFlag::Spawn);
    let rpc = Rpc::new(local_for_rpc, spawn_negotiated);
    let client: AsyncClient<erly_erldist_tokio::DistConnection, StatusRpcError> =
        AsyncClient::spawn(conn, rpc);

    // application:which_applications/0 -- the running apps.
    let running = match rpc_call(
        &client,
        "application",
        "which_applications",
        Term::Nil,
        "application:which_applications/0",
    )
    .await
    {
        Ok(term) => app_in_list(&term, &args.app),
        Err(e) => {
            eprintln!("error: application:which_applications/0 failed: {e}");
            client.shutdown().await;
            return EXIT_EXCEPTION;
        }
    };

    // application:loaded_applications/0 -- the loaded apps (running or not).
    let loaded = match rpc_call(
        &client,
        "application",
        "loaded_applications",
        Term::Nil,
        "application:loaded_applications/0",
    )
    .await
    {
        Ok(term) => app_in_list(&term, &args.app),
        Err(e) => {
            eprintln!("error: application:loaded_applications/0 failed: {e}");
            client.shutdown().await;
            return EXIT_EXCEPTION;
        }
    };

    let status = if running {
        "running"
    } else if loaded {
        "loaded"
    } else {
        "absent"
    };
    println!("{status}");
    eprintln!(
        "cluster app-status: {} on {} is {}",
        args.app, args.peer, status
    );

    client.shutdown().await;
    EXIT_SUCCESS
}
