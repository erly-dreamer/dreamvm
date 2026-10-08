//! `dreamvm cluster`: operator surface to inspect and drive the cluster.
//!
//! ## Scope
//!
//! DREAM has no node-local control-plane socket yet, so `cluster` cannot attach
//! to a *separately running* `dreamvm daemon` and ask it for its peer list.
//! What it does instead is the `net_adm:ping` shape: bring up a transient
//! hidden node of its own, dial a named peer, and report whether the dist
//! handshake succeeded and which nodes that connection then sees. That is a
//! genuine cluster probe (it exercises EPMD lookup + the real dist handshake),
//! not a claim about a daemon's internal state.
//!
//! - `cluster ping <peer> --name <self> --cookie <c> [--epmd-address A]`
//!   dials `<peer>` and reports `pong` (connected) or `pang` (unreachable),
//!   mirroring `net_adm:ping/1`.
//! - `cluster nodes <peer> --name <self> --cookie <c> [--epmd-address A]`
//!   dials `<peer>` and prints the node names the connection enumerates
//!   (`nodes/0` semantics from the prober's vantage: the peer it just
//!   connected to).
//! - `cluster status <peer> --name <self> --cookie <c> [--epmd-address A]`
//!   dials `<peer>` and queries it via OTP `rpc:call` for connected nodes, hidden
//!   nodes, and uptime.
//!   Uses `erly-rpc-tokio`'s `AsyncClient` to drive the dist connection directly
//!   without a running DREAM scheduler, matching the `erly-code-tokio` pattern.
//!
//! Attaching to a live daemon to read its full pool (a control-plane RPC) is a
//! deferred follow-on; it needs an IPC surface the daemon does not expose yet.

use std::net::SocketAddr;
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

/// Arguments for `dreamvm cluster`.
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
    /// Dial a peer and report whether an OTP application is running, loaded,
    /// or absent.
    AppStatus(AppStatusArgs),
    /// Register a global name on one node, synchronize two nodes, and report
    /// whether both resolve the same pid. Prints `converged` on success.
    GlobalConverge(GlobalConvergeArgs),
    /// Dial a peer and issue a generic OTP `rpc:call(Mod, Fun, Args)` over the
    /// distribution, printing the reply term. Arguments supplied through
    /// repeated `--arg` options may be atoms, integers, or quoted strings.
    Rpc(RpcArgs),
}

/// Arguments for `cluster rpc <node> <Mod> <Fun> [--arg <term> ...]`.
#[derive(Args, Debug)]
pub struct RpcArgs {
    /// The peer node name to dial (`name@host`).
    pub node: String,
    /// The module to call (an atom, e.g. `erlang`).
    pub module: String,
    /// The function to call (an atom, e.g. `node`).
    pub function: String,
    /// A call argument, repeatable (`--arg foo --arg 42 --arg "a string"`).
    /// Each is parsed as a SIMPLE term: a base-10 integer if it parses as one,
    /// a string if wrapped in double quotes, otherwise an atom. Complex terms
    /// (tuples / lists / maps) are a deliberate follow-up.
    #[arg(long = "arg", value_name = "TERM")]
    pub args: Vec<String>,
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
    /// Defaults to `127.0.0.1:4369`. Set this when the peer uses a private or
    /// embedded EPMD on another port.
    #[arg(long = "epmd-address", value_name = "ADDR")]
    pub epmd_address: Option<String>,
    /// Per-RPC timeout in milliseconds.
    #[arg(long = "timeout-ms", value_name = "MS", default_value_t = 30_000)]
    pub timeout_ms: u64,
}

/// Arguments for `cluster global-converge <n1> <n2>`.
#[derive(Args, Debug)]
pub struct GlobalConvergeArgs {
    /// The first (registering) node name to dial (`name@host`).
    pub n1: String,
    /// The second (resolving) node name to dial (`name@host`).
    pub n2: String,
    /// The global name to register / resolve. Default `myglobal`.
    #[arg(long = "global-name", value_name = "NAME", default_value = "myglobal")]
    pub global_name: String,
    /// This prober's own (transient, hidden) node name.
    #[arg(
        long = "name",
        value_name = "NODE",
        default_value = "dream_gprobe@127.0.0.1"
    )]
    pub name: String,
    /// The shared distribution cookie. Must match the peers' cookie.
    #[arg(long = "cookie", value_name = "COOKIE", default_value = "")]
    pub cookie: String,
    /// The EPMD address used to resolve the peers' distribution ports. Set this
    /// when the peers use a private or embedded EPMD on another port.
    #[arg(long = "epmd-address", value_name = "ADDR")]
    pub epmd_address: Option<String>,
    /// Per-RPC timeout in milliseconds. `global:register_name/2` runs a
    /// cluster-wide `global:trans` lock may need more time than a simple RPC.
    #[arg(long = "timeout-ms", value_name = "MS", default_value_t = 30_000)]
    pub timeout_ms: u64,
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
    /// Defaults to `127.0.0.1:4369`. Set this when the peer uses a private or
    /// embedded EPMD on another port.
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
    /// The EPMD address used to resolve the peer's distribution port. Defaults
    /// to `127.0.0.1:4369`; set it when the peer uses another port.
    #[arg(long = "epmd-address", value_name = "ADDR")]
    pub epmd_address: Option<String>,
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
            ClusterWhat::GlobalConverge(p) => probe_global_converge(p).await,
            ClusterWhat::Rpc(p) => probe_rpc(p).await,
        }
    });
    std::process::ExitCode::from(code)
}

fn parse_epmd_address(epmd_address: Option<&str>) -> Result<SocketAddr, u8> {
    match epmd_address {
        Some(addr) => addr.parse().map_err(|e| {
            eprintln!("error: --epmd-address must be a host:port address, got {addr:?}: {e}");
            EXIT_USAGE
        }),
        None => Ok(SocketAddr::from(([127, 0, 0, 1], 4369))),
    }
}

fn connect_options(epmd_address: Option<&str>) -> Result<ConnectOptions, u8> {
    Ok(ConnectOptions {
        epmd_address: parse_epmd_address(epmd_address)?,
        ..Default::default()
    })
}

/// Build a transient hidden prober node and dial the peer. Returns the
/// connected `DreamNode` + its `ProcessTable` on success, or an exit code on a
/// usage / connect failure.
async fn dial(args: &ProbeArgs) -> Result<(DreamNode, ProcessTable), u8> {
    // RPC helper -- prober is a transient hidden node; atoms are ephemeral and
    // never shared with the daemon scheduler. No need to thread the canonical table.
    let atoms = Arc::new(AtomTable::default());
    let proc_table = ProcessTable::new(Arc::clone(&atoms));
    let epmd_addr = parse_epmd_address(args.epmd_address.as_deref())?;
    let local_name = match NodeName::parse(&args.name) {
        Ok(name) => name,
        Err(e) => {
            eprintln!("error: invalid prober node name {:?}: {e}", args.name);
            return Err(EXIT_USAGE);
        }
    };
    let peer_name = match NodeName::parse(&args.peer) {
        Ok(name) => name,
        Err(e) => {
            eprintln!("error: invalid peer node name {:?}: {e}", args.peer);
            return Err(EXIT_USAGE);
        }
    };
    let mut node = match DreamNode::with_epmd(local_name, &args.cookie, atoms, epmd_addr) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("error: invalid prober node name {:?}: {e}", args.name);
            return Err(EXIT_USAGE);
        }
    };
    match node.connect(&peer_name).await {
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
            node.disconnect(&NodeName::parse(&args.peer).expect("dial validated peer name"))
                .await;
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
            node.disconnect(&NodeName::parse(&args.peer).expect("dial validated peer name"))
                .await;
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
    #[error("invalid RPC {role} {value:?}: {source}")]
    InvalidAtom {
        role: &'static str,
        value: String,
        #[source]
        source: erly_symbols::AtomError,
    },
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
            // Unreachable: the status probe only issues run_rpc, never erpc.
            // Same mapping erly-code-tokio (the mirrored pattern) uses.
            DriveError::SpawnNotNegotiated { label } => Self::DriverGone { call: label },
        }
    }
}

fn rpc_atom(value: &str, role: &'static str) -> Result<Atom, StatusRpcError> {
    Atom::from_utf8(value.as_bytes()).map_err(|source| StatusRpcError::InvalidAtom {
        role,
        value: value.to_owned(),
        source,
    })
}

/// Issue one `rpc:call` and return the raw ETF reply term.
async fn rpc_call(
    client: &AsyncClient<erly_erldist_tokio::DistConnection, StatusRpcError>,
    module: &str,
    function: &str,
    args: Term,
    label: &'static str,
) -> Result<Term, StatusRpcError> {
    let module = rpc_atom(module, "module")?;
    let function = rpc_atom(function, "function")?;
    rpc_call_atoms(client, module, function, args, label).await
}

async fn rpc_call_atoms(
    client: &AsyncClient<erly_erldist_tokio::DistConnection, StatusRpcError>,
    module: Atom,
    function: Atom,
    args: Term,
    label: &'static str,
) -> Result<Term, StatusRpcError> {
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

/// Build a proper Erlang argument list from a vector of terms (`[A, B, ...]`).
fn arg_list(elements: Vec<Term>) -> Term {
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

/// Parse one `--arg` token into a SIMPLE term: a base-10 integer if it parses
/// as one, a string (Erlang charlist) when wrapped in double quotes, otherwise
/// an atom. Complex term shapes (tuples / lists / maps) are a follow-up; this
/// covers the atoms / ints / strings increment 1 needs.
fn parse_simple_term(token: &str) -> Result<Term, String> {
    // A double-quoted token is an Erlang string (a list of character codes).
    if token.len() >= 2 && token.starts_with('"') && token.ends_with('"') {
        let inner = &token[1..token.len() - 1];
        let elements = inner.chars().map(|c| int_term(c as i64)).collect();
        return Ok(Term::List {
            elements,
            tail: Box::new(Term::Nil),
        });
    }
    // A base-10 integer (allowing a leading sign). Out-of-i32-range integers
    // would need a BigInt; the simple-term contract covers atoms / ints /
    // strings, and i32 spans the values the harness needs -- reject anything
    // wider with a clear message rather than silently truncating.
    if let Ok(n) = token.parse::<i64>() {
        if i32::try_from(n).is_err() {
            return Err(format!(
                "integer arg {token} out of i32 range (big integers are a follow-up)"
            ));
        }
        return Ok(int_term(n));
    }
    // Everything else is an atom.
    Atom::from_utf8(token.as_bytes())
        .map(Term::Atom)
        .map_err(|e| format!("invalid atom arg {token:?}: {e}"))
}

/// Encode a small non-negative integer as `SmallInteger` (OTP's
/// `SMALL_INTEGER_EXT` for 0..=255), else as `Integer` (`INTEGER_EXT`, i32).
/// Callers guarantee the value fits i32.
fn int_term(n: i64) -> Term {
    if (0..=255).contains(&n) {
        Term::SmallInteger(n as u8)
    } else {
        Term::Integer(n as i32)
    }
}

/// `cluster rpc <node> <Mod> <Fun> [--arg ...]`: dial `<node>` as a transient
/// hidden node and issue a single generic `rpc:call(Mod, Fun, Args)` over the
/// real dist wire, printing the reply term on stdout in the same `{term:?}`
/// render the other RPC verbs use for their diagnostics. The reusable building
/// block the fixed verbs specialise; the ClusterLab harness shells out to it.
async fn probe_rpc(args: RpcArgs) -> u8 {
    let module = match rpc_atom(&args.module, "module") {
        Ok(module) => module,
        Err(error) => {
            eprintln!("error: {error}");
            return EXIT_USAGE;
        }
    };
    let function = match rpc_atom(&args.function, "function") {
        Ok(function) => function,
        Err(error) => {
            eprintln!("error: {error}");
            return EXIT_USAGE;
        }
    };

    let mut call_args = Vec::with_capacity(args.args.len());
    for token in &args.args {
        match parse_simple_term(token) {
            Ok(term) => call_args.push(term),
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_USAGE;
            }
        }
    }

    let mut client = match connect_rpc_client(
        &args.name,
        &args.node,
        &args.cookie,
        args.epmd_address.as_deref(),
    )
    .await
    {
        Ok(c) => c,
        Err(code) => return code,
    };
    client.set_rpc_timeout(std::time::Duration::from_millis(args.timeout_ms));

    // `label` wants a `&'static str`; the call is fully described by the printed
    // term + stderr, so a fixed label is fine here.
    let outcome = rpc_call_atoms(
        &client,
        module,
        function,
        arg_list(call_args),
        "cluster rpc",
    )
    .await;
    client.shutdown().await;

    match outcome {
        Ok(term) => {
            // Parseable single-line render: the same `{term:?}` form the other
            // verbs print for pids / diagnostics. Stable enough for a harness to
            // match against; richer rendering is a follow-up if needed.
            println!("{term:?}");
            EXIT_SUCCESS
        }
        Err(e) => {
            eprintln!(
                "error: rpc:call({}, {}, _) on {} failed: {e}",
                args.module, args.function, args.node
            );
            EXIT_EXCEPTION
        }
    }
}

fn global_registered_names_match_spec() -> Term {
    let var = |name: &str| Term::Atom(Atom::from_utf8(name.as_bytes()).expect("ASCII var atom"));
    Term::List {
        elements: vec![Term::Tuple(vec![
            Term::Tuple(vec![var("$1"), var("$2"), var("$3"), var("$4")]),
            Term::Nil,
            Term::List {
                elements: vec![var("$1")],
                tail: Box::new(Term::Nil),
            },
        ])],
        tail: Box::new(Term::Nil),
    }
}

/// Connect to `peer` as a transient hidden node and spawn an `AsyncClient` that
/// drives `rpc:call` over the dist connection (no local DREAM scheduler). The
/// shared phase-1/2 path used by `status`, `app-status`, and `global-converge`.
async fn connect_rpc_client(
    self_name: &str,
    peer: &str,
    cookie: &str,
    epmd_address: Option<&str>,
) -> Result<AsyncClient<erly_erldist_tokio::DistConnection, StatusRpcError>, u8> {
    let local_name = NodeName::parse(self_name).map_err(|e| {
        eprintln!("error: invalid prober node name {self_name:?}: {e}");
        EXIT_USAGE
    })?;
    let peer_name = NodeName::parse(peer).map_err(|e| {
        eprintln!("error: invalid peer node name {peer:?}: {e}");
        EXIT_USAGE
    })?;

    let dflags = DFlags::default();
    let identity = HandshakeIdentity::new(local_name, 1, HandshakeRole::Initiator, dflags);
    let opts = connect_options(epmd_address)?;

    let conn = erly_erldist_tokio::connect(&identity, &peer_name, cookie, &opts)
        .await
        .map_err(|e| {
            eprintln!("error: could not connect to {peer}: {e}");
            EXIT_EXCEPTION
        })?;

    let creation = conn.local_creation();
    let local_for_rpc = LocalCaller::try_from_raw(conn.local_node_name().clone(), creation)
        .or_else(|| LocalCaller::try_from_raw(conn.local_node_name().clone(), 1))
        .expect("creation = 1 is non-zero");
    let spawn_negotiated = conn.negotiated_flags().contains(DFlag::Spawn);
    let rpc = Rpc::new(local_for_rpc, spawn_negotiated);
    Ok(AsyncClient::spawn(conn, rpc))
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

    let opts = match connect_options(args.epmd_address.as_deref()) {
        Ok(opts) => opts,
        Err(code) => return code,
    };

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
    let mut remaining = term;
    let mut found = false;
    loop {
        match remaining {
            Term::Nil => return found,
            Term::List { elements, tail } => {
                found |= elements.iter().any(|entry| {
                    matches!(entry, Term::Tuple(t)
                        if matches!(t.first(), Some(Term::Atom(a)) if a.as_str() == app_name))
                });
                remaining = tail;
            }
            _ => return false,
        }
    }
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
    let opts = match connect_options(args.epmd_address.as_deref()) {
        Ok(opts) => opts,
        Err(code) => return code,
    };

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

// ---------------------------------------------------------------------------
// cluster global-converge: OTP `global` cross-node registry convergence probe
// ---------------------------------------------------------------------------

/// `cluster global-converge <n1> <n2>`: drive OTP `global` registered-name
/// convergence across a 2-node cluster and report whether the registry
/// converges -- the cross-node `global` proof.
///
/// Sequence (all over real `rpc:call` from a transient hidden prober):
///
///   1. `Pid1 = rpc(n1, erlang, whereis, [global_name_server])` -- a real,
///      always-present daemon-resident pid to register (no fixture needed).
///   2. `rpc(n1, global, register_name, [Name, Pid1])` -> must be `yes`.
///   3. `rpc(n1, global, sync, [])` and `rpc(n2, global, sync, [])` -- force
///      the registries to exchange and settle.
///   4. `rpc(n2, global, whereis_name, [Name])` -> must equal `Pid1` (the n1
///      pid, resolved cross-node).
///   5. `rpc(n1|n2, global, registered_names, [])` -> must contain `Name` on
///      both nodes.
///   6. `rpc(n1, global, unregister_name, [Name])` + sync both nodes so
///      repeated probes do not leave `Pid1` registered under several names.
///
/// Prints `converged` on success. On a reachable-but-divergent result prints a
/// `divergent: ...` diagnostic and exits non-zero. This is the live differential
/// against an OTP 29 2-node cluster (which converges).
///
/// OTP refs: `global:register_name/2`, `global:sync/0`, `global:whereis_name/1`,
/// `global:registered_names/0` (`lib/kernel/src/global.erl`).
async fn probe_global_converge(args: GlobalConvergeArgs) -> u8 {
    let epmd = args.epmd_address.as_deref();
    let name_atom = match Atom::from_utf8(args.global_name.as_bytes()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: invalid --global-name {:?}: {e}", args.global_name);
            return EXIT_USAGE;
        }
    };

    // Two RPC clients: one per node. `register_name` runs `global:trans`
    // (cluster-wide locking) which needs more headroom than the 5s default.
    let call_timeout = std::time::Duration::from_millis(args.timeout_ms);
    let mut c1 = match connect_rpc_client(&args.name, &args.n1, &args.cookie, epmd).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    c1.set_rpc_timeout(call_timeout);
    let mut c2 = match connect_rpc_client(&args.name, &args.n2, &args.cookie, epmd).await {
        Ok(c) => c,
        Err(code) => {
            c1.shutdown().await;
            return code;
        }
    };
    c2.set_rpc_timeout(call_timeout);

    // Run the convergence sequence; on any RPC error bail with a diagnostic.
    let outcome = global_converge_seq(&c1, &c2, &args, name_atom).await;
    c1.shutdown().await;
    c2.shutdown().await;

    match outcome {
        Ok(pid_repr) => {
            println!("converged");
            eprintln!(
                "global converged: {} on {} resolved on {} to {pid_repr}",
                args.global_name, args.n1, args.n2
            );
            EXIT_SUCCESS
        }
        Err(diag) => {
            println!("divergent");
            eprintln!("global divergent: {diag}");
            EXIT_EXCEPTION
        }
    }
}

/// The convergence sequence. Returns `Ok(pid_repr)` (a printable form of the
/// resolved pid) when the registry converges, or `Err(diagnostic)` otherwise.
async fn global_converge_seq(
    c1: &AsyncClient<erly_erldist_tokio::DistConnection, StatusRpcError>,
    c2: &AsyncClient<erly_erldist_tokio::DistConnection, StatusRpcError>,
    args: &GlobalConvergeArgs,
    name_atom: Atom,
) -> Result<String, String> {
    // 1. Resolve a real daemon-resident pid on n1 to register.
    let pid1 = rpc_call(
        c1,
        "erlang",
        "whereis",
        atom_arg_list("global_name_server"),
        "erlang:whereis(global_name_server)",
    )
    .await
    .map_err(|e| format!("erlang:whereis on {} failed: {e}", args.n1))?;
    let Term::Pid(_) = &pid1 else {
        return Err(format!(
            "global_name_server is not a live pid on {} (got {pid1:?}); is the kernel app booted?",
            args.n1
        ));
    };

    // 2. global:register_name(Name, Pid1) on n1 -> yes.
    let reg = rpc_call(
        c1,
        "global",
        "register_name",
        arg_list(vec![Term::Atom(name_atom.clone()), pid1.clone()]),
        "global:register_name/2",
    )
    .await
    .map_err(|e| format!("global:register_name on {} failed: {e}", args.n1))?;
    if !matches!(&reg, Term::Atom(a) if a.as_str() == "yes") {
        return Err(format!(
            "global:register_name({}, _) on {} returned {reg:?}, expected `yes`",
            args.global_name, args.n1
        ));
    }

    // 3. global:sync() on both nodes to force the registries to settle.
    for (c, node) in [(c1, &args.n1), (c2, &args.n2)] {
        let sync = rpc_call(c, "global", "sync", Term::Nil, "global:sync/0")
            .await
            .map_err(|e| format!("global:sync on {node} failed: {e}"))?;
        // sync returns `ok` (or `{error, _}` on a timeout).
        if !matches!(&sync, Term::Atom(a) if a.as_str() == "ok") {
            return Err(format!(
                "global:sync on {node} returned {sync:?}, expected `ok`"
            ));
        }
    }

    // 4. global:whereis_name(Name) on n2 -> must equal pid1 (resolved cross-node).
    let resolved = rpc_call(
        c2,
        "global",
        "whereis_name",
        arg_list(vec![Term::Atom(name_atom.clone())]),
        "global:whereis_name/1",
    )
    .await
    .map_err(|e| format!("global:whereis_name on {} failed: {e}", args.n2))?;
    if resolved == Term::Atom(Atom::from_utf8(b"undefined").expect("undefined is ASCII")) {
        return Err(format!(
            "global:whereis_name({}) on {} returned `undefined` -- name did not \
             replicate cross-node",
            args.global_name, args.n2
        ));
    }
    if resolved != pid1 {
        return Err(format!(
            "global:whereis_name({}) on {} resolved to {resolved:?}, expected the n1 \
             pid {pid1:?} -- registry resolved to the WRONG pid",
            args.global_name, args.n2
        ));
    }

    // 5. global:registered_names() must contain Name on both nodes.
    for (c, node) in [(c1, &args.n1), (c2, &args.n2)] {
        let names = rpc_call(
            c,
            "global",
            "registered_names",
            Term::Nil,
            "global:registered_names/0",
        )
        .await
        .map_err(|e| format!("global:registered_names on {node} failed: {e}"))?;
        let has = match &names {
            Term::List { elements, .. } => elements
                .iter()
                .any(|t| matches!(t, Term::Atom(a) if *a == name_atom)),
            _ => false,
        };
        if !has {
            let diag1 = global_names_diagnostic(c1, &name_atom).await;
            let diag2 = global_names_diagnostic(c2, &name_atom).await;
            return Err(format!(
                "global:registered_names() on {node} = {names:?} does not contain {}; \
                 {}: {diag1}; {}: {diag2}",
                args.global_name, args.n1, args.n2
            ));
        }
    }

    let pid_repr = format!("{resolved:?}");

    // 6. Leave the daemon cluster reusable for repeated churn rounds. OTP
    // `global` rejects registering the same pid under several global names.
    let unregister = rpc_call(
        c1,
        "global",
        "unregister_name",
        arg_list(vec![Term::Atom(name_atom.clone())]),
        "global:unregister_name/1",
    )
    .await
    .map_err(|e| format!("global:unregister_name on {} failed: {e}", args.n1))?;
    if !matches!(&unregister, Term::Atom(a) if a.as_str() == "ok") {
        return Err(format!(
            "global:unregister_name({}) on {} returned {unregister:?}, expected `ok`",
            args.global_name, args.n1
        ));
    }
    for (c, node) in [(c1, &args.n1), (c2, &args.n2)] {
        let sync = rpc_call(c, "global", "sync", Term::Nil, "global:sync/0")
            .await
            .map_err(|e| format!("global:sync after unregister on {node} failed: {e}"))?;
        if !matches!(&sync, Term::Atom(a) if a.as_str() == "ok") {
            return Err(format!(
                "global:sync after unregister on {node} returned {sync:?}, expected `ok`"
            ));
        }
    }

    Ok(pid_repr)
}

async fn global_names_diagnostic(
    c: &AsyncClient<erly_erldist_tokio::DistConnection, StatusRpcError>,
    name_atom: &Atom,
) -> String {
    let table = Term::Atom(Atom::from_utf8(b"global_names").expect("global_names is ASCII"));
    let name = Term::Atom(name_atom.clone());
    let lookup = rpc_call(
        c,
        "ets",
        "lookup",
        arg_list(vec![table.clone(), name]),
        "ets:lookup(global_names, Name)",
    )
    .await;
    let tab2list = rpc_call(
        c,
        "ets",
        "tab2list",
        arg_list(vec![table.clone()]),
        "ets:tab2list(global_names)",
    )
    .await;
    let select = rpc_call(
        c,
        "ets",
        "select",
        arg_list(vec![table.clone(), global_registered_names_match_spec()]),
        "ets:select(global_names, registered_names_ms)",
    )
    .await;
    let size = rpc_call(
        c,
        "ets",
        "info",
        arg_list(vec![
            table,
            Term::Atom(Atom::from_utf8(b"size").expect("size is ASCII")),
        ]),
        "ets:info(global_names, size)",
    )
    .await;
    let global_locks = rpc_call(
        c,
        "ets",
        "tab2list",
        arg_list(vec![Term::Atom(
            Atom::from_utf8(b"global_locks").expect("global_locks is ASCII"),
        )]),
        "ets:tab2list(global_locks)",
    )
    .await;
    let global_pid_names = rpc_call(
        c,
        "ets",
        "tab2list",
        arg_list(vec![Term::Atom(
            Atom::from_utf8(b"global_pid_names").expect("global_pid_names is ASCII"),
        )]),
        "ets:tab2list(global_pid_names)",
    )
    .await;
    let global_pid_ids = rpc_call(
        c,
        "ets",
        "tab2list",
        arg_list(vec![Term::Atom(
            Atom::from_utf8(b"global_pid_ids").expect("global_pid_ids is ASCII"),
        )]),
        "ets:tab2list(global_pid_ids)",
    )
    .await;

    format!(
        "ets diagnostics: lookup={lookup:?}, tab2list={tab2list:?}, \
         select={select:?}, size={size:?}, global_locks={global_locks:?}, \
         global_pid_names={global_pid_names:?}, global_pid_ids={global_pid_ids:?}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_in_list_follows_segments_and_requires_a_proper_tail() {
        let application = |name: &[u8]| {
            Term::Tuple(vec![
                Term::Atom(Atom::from_utf8(name).unwrap()),
                Term::Nil,
                Term::Nil,
            ])
        };
        let segmented = Term::List {
            elements: vec![application(b"kernel")],
            tail: Box::new(Term::List {
                elements: vec![application(b"placement_app")],
                tail: Box::new(Term::Nil),
            }),
        };
        assert!(app_in_list(&segmented, "placement_app"));
        assert!(app_in_list(&segmented, "kernel"));
        assert!(!app_in_list(&segmented, "absent_app"));

        let improper = Term::List {
            elements: vec![application(b"placement_app")],
            tail: Box::new(Term::SmallInteger(1)),
        };
        assert!(!app_in_list(&improper, "placement_app"));
    }

    #[test]
    fn parse_simple_term_atom() {
        assert_eq!(
            parse_simple_term("kernel").unwrap(),
            Term::Atom(Atom::from_utf8(b"kernel").unwrap())
        );
    }

    #[test]
    fn parse_simple_term_small_integer() {
        // 0..=255 -> SMALL_INTEGER_EXT.
        assert_eq!(parse_simple_term("42").unwrap(), Term::SmallInteger(42));
    }

    #[test]
    fn parse_simple_term_integer() {
        // > 255 (and negatives) -> INTEGER_EXT.
        assert_eq!(parse_simple_term("1000").unwrap(), Term::Integer(1000));
        assert_eq!(parse_simple_term("-7").unwrap(), Term::Integer(-7));
    }

    #[test]
    fn parse_simple_term_string_is_charlist() {
        // "ab" -> [97, 98] as small integers (an Erlang string/charlist).
        let want = Term::List {
            elements: vec![Term::SmallInteger(b'a'), Term::SmallInteger(b'b')],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(parse_simple_term("\"ab\"").unwrap(), want);
    }

    #[test]
    fn parse_simple_term_big_integer_rejected() {
        // Out-of-i32-range is a clear error (big integers are a follow-up), not
        // a silent truncation.
        assert!(parse_simple_term("9999999999999").is_err());
    }

    #[tokio::test]
    async fn probe_rpc_rejects_overlong_module_before_dial() {
        let args = RpcArgs {
            node: "unreachable@127.0.0.1".to_owned(),
            module: "m".repeat(256),
            function: "run".to_owned(),
            args: Vec::new(),
            name: "dream_probe@127.0.0.1".to_owned(),
            cookie: "cookie".to_owned(),
            epmd_address: None,
            timeout_ms: 1,
        };

        assert_eq!(probe_rpc(args).await, EXIT_USAGE);
    }
}
