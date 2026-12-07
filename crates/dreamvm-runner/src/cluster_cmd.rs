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
//!   Uses `erly_dist::tokio::rpc::AsyncClient` to drive the dist connection directly
//!   without a running DREAM scheduler, matching the
//!   `erly_inspect::code::tokio` client pattern.
//!
//! Attaching to a live daemon to read its full pool (a control-plane RPC) is a
//! deferred follow-on; it needs an IPC surface the daemon does not expose yet.

use std::net::SocketAddr;
use std::sync::Arc;

use clap::{Args, Subcommand};
use dreamvm_cluster::core_node::{CoreDreamNode, NodeVisibility};
use dreamvm_core_actor::PidSlotDirectory;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use erly_dist::AsyncAdapter;
use erly_dist::rpc::{LocalCaller, Rpc, RpcEnvelope};
use erly_dist::tokio::rpc::{AsyncClient, ClosedReason, DriveError};
use erly_dist::tokio::{ConnectOptions, DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName};

use crate::{EXIT_EXCEPTION, EXIT_SUCCESS, EXIT_USAGE};

/// Arguments for `dreamvm cluster`.
#[derive(Args, Debug)]
pub struct ClusterArgs {
    /// Selected cluster subcommand.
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
    /// Register a reserved global probe name on one node, synchronize two nodes,
    /// and report whether both resolve the same pid. Prints `converged` on
    /// success, `divergent` on completed observation mismatch, or prints nothing
    /// to stdout and exits `1` when the probe is unavailable.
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
    /// A call argument, repeatable (`--arg foo --arg 42 --arg '"a string"'`).
    /// Each is parsed as a SIMPLE term: a base-10 integer if it parses as one,
    /// a string if wrapped in double quotes (characters are taken literally;
    /// no escape notation), otherwise an atom. Complex terms (tuples / lists /
    /// maps) are a deliberate follow-up.
    #[arg(long = "arg", value_name = "TERM")]
    pub args: Vec<String>,
    /// This prober's own (transient, hidden) node name.
    #[arg(
        long = "name",
        value_name = "NODE",
        default_value = "dreamvm_probe@127.0.0.1"
    )]
    pub name: String,
    /// Shared distribution cookie and EPMD address options.
    #[command(flatten)]
    pub dial: DialArgs,
    /// Per-RPC timeout in milliseconds.
    #[arg(long = "timeout-ms", value_name = "MS", default_value_t = 30_000)]
    pub timeout_ms: u64,
}

/// Distribution credentials and EPMD location shared by every probe.
#[derive(Args)]
pub struct DialArgs {
    /// The shared distribution cookie. Must match the peer's cookie.
    #[arg(long = "cookie", value_name = "COOKIE", default_value = "")]
    pub cookie: String,
    /// The EPMD address to resolve the peer's distribution port through
    /// (`ip:port`; no hostname resolution). Defaults to `127.0.0.1:4369`. Set
    /// this when the peer uses a private or embedded EPMD on another port.
    #[arg(long = "epmd-address", value_name = "ADDR")]
    pub epmd_address: Option<String>,
}

impl std::fmt::Debug for DialArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            cookie,
            epmd_address,
        } = self;
        let redacted = if cookie.is_empty() { "" } else { "<redacted>" };
        f.debug_struct("DialArgs")
            .field("cookie", &redacted)
            .field("epmd_address", epmd_address)
            .finish()
    }
}

/// Arguments for `cluster global-converge <n1> <n2>`.
#[derive(Args, Debug)]
pub struct GlobalConvergeArgs {
    /// The first (registering) node name to dial (`name@host`).
    pub n1: String,
    /// The second (resolving) node name to dial (`name@host`).
    pub n2: String,
    /// The global probe name reserved for the duration of `global-converge`.
    /// Default `myglobal`.
    #[arg(long = "global-name", value_name = "NAME", default_value = "myglobal")]
    pub global_name: String,
    /// This prober's own (transient, hidden) node name.
    #[arg(
        long = "name",
        value_name = "NODE",
        default_value = "dreamvm_gprobe@127.0.0.1"
    )]
    pub name: String,
    /// Shared distribution cookie and EPMD address options.
    #[command(flatten)]
    pub dial: DialArgs,
    /// Per-RPC timeout in milliseconds. `global:register_name/2` runs a
    /// cluster-wide `global:trans` lock, so it may need more time than a
    /// simple RPC; the timeout still applies per RPC call.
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
        default_value = "dreamvm_probe@127.0.0.1"
    )]
    pub name: String,
    /// Shared distribution cookie and EPMD address options.
    #[command(flatten)]
    pub dial: DialArgs,
}

/// Shared arguments for the connect-and-report probes.
#[derive(Args, Debug)]
pub struct ProbeArgs {
    /// The peer node name to dial (`name@host`).
    pub peer: String,
    /// This prober's own (transient, hidden) node name. Defaults to
    /// `dreamvm_probe@127.0.0.1`.
    #[arg(
        long = "name",
        value_name = "NODE",
        default_value = "dreamvm_probe@127.0.0.1"
    )]
    pub name: String,
    /// Shared distribution cookie and EPMD address options.
    #[command(flatten)]
    pub dial: DialArgs,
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
            eprintln!(
                "error: --epmd-address must be a numeric ip:port socket address (no hostname \
                 resolution), got {addr:?}: {e}"
            );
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
/// connected `CoreDreamNode` on success, or an exit code on a usage / connect
/// failure.
async fn dial(args: &ProbeArgs) -> Result<CoreDreamNode, u8> {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let nodes = Arc::new(NodeIdentityTable::new());
    let dir = PidSlotDirectory::new(
        1,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let epmd_addr = parse_epmd_address(args.dial.epmd_address.as_deref())?;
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
    let node = match CoreDreamNode::start(local_name, &args.dial.cookie, atoms, nodes, dir) {
        Ok(n) => n.with_epmd(epmd_addr).with_visibility(false),
        Err(e) => {
            eprintln!(
                "error: could not start the prober node {:?}: {e}",
                args.name
            );
            return Err(EXIT_USAGE);
        }
    };
    match node.connect_node(&peer_name).await {
        Ok(true) => Ok(node),
        Ok(false) => {
            eprintln!("error: could not reach {}", args.peer);
            Err(EXIT_EXCEPTION)
        }
        Err(e) => {
            eprintln!("error: could not reach {}: {e}", args.peer);
            Err(EXIT_EXCEPTION)
        }
    }
}

/// `cluster ping`: `pong` if the handshake succeeded, `pang` otherwise.
async fn probe_ping(args: ProbeArgs) -> u8 {
    match dial(&args).await {
        Ok(node) => {
            println!("pong");
            let _ = node
                .disconnect_node(&NodeName::parse(&args.peer).expect("dial validated peer name"))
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
        Ok(node) => {
            for name in node.nodes_list(&[NodeVisibility::Connected]) {
                println!("{name}");
            }
            let _ = node
                .disconnect_node(&NodeName::parse(&args.peer).expect("dial validated peer name"))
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
/// Pattern mirrors `erly_inspect::code::tokio::CodeTokioClientError`.
#[derive(Debug, thiserror::Error)]
enum StatusRpcError {
    #[error("invalid RPC {role} {value:?}: {source}")]
    InvalidAtom {
        role: &'static str,
        value: String,
        #[source]
        source: erly_symbols::AtomError,
    },
    #[error("rpc round-trip timed out for {call} after {timeout:?}")]
    Timeout {
        call: &'static str,
        timeout: std::time::Duration,
    },
    #[error("dist channel went down before {call} completed: {reason:?}")]
    NodeDown {
        call: &'static str,
        reason: ClosedReason,
    },
    #[error("async driver task ended unexpectedly during {call}")]
    DriverGone { call: &'static str },
    #[error("remote RPC failed for {call}: {reason:?}")]
    BadRpc {
        call: &'static str,
        reason: Box<Term>,
    },
    #[error("adapter error: {0}")]
    Adapter(Box<dyn std::error::Error + Send + Sync>),
}

impl<E: std::error::Error + Send + Sync + 'static> From<DriveError<E>> for StatusRpcError {
    fn from(e: DriveError<E>) -> Self {
        match e {
            DriveError::Timeout { label, timeout } => Self::Timeout {
                call: label,
                timeout,
            },
            DriveError::NodeDown { label, reason } => Self::NodeDown {
                call: label,
                reason,
            },
            DriveError::Adapter(e) => Self::Adapter(Box::new(e)),
            DriveError::DriverGone { label } => Self::DriverGone { call: label },
            // Unreachable: the status probe only issues run_rpc, never erpc.
            // Same mapping erly-inspect's code client (the mirrored pattern) uses.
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

fn reject_badrpc(mut reply: Term, label: &'static str) -> Result<Term, StatusRpcError> {
    if let Some(reason) = erly_dist::rpc::take_badrpc_reason(&mut reply) {
        return Err(StatusRpcError::BadRpc {
            call: label,
            reason: Box::new(reason),
        });
    }
    Ok(reply)
}

#[derive(Debug, PartialEq, Eq)]
struct CommandOutput {
    stdout: Vec<String>,
    stderr: Vec<String>,
    exit_code: u8,
}

impl CommandOutput {
    fn emit(self) -> u8 {
        for line in self.stdout {
            println!("{line}");
        }
        for line in self.stderr {
            eprintln!("{line}");
        }
        self.exit_code
    }
}

/// Issue one `rpc:call` and return the ETF reply term, surfacing an OTP
/// `{badrpc, Reason}` remote-failure envelope as [`StatusRpcError::BadRpc`].
async fn rpc_call<A>(
    client: &AsyncClient<A, StatusRpcError>,
    module: &str,
    function: &str,
    args: Term,
    label: &'static str,
) -> Result<Term, StatusRpcError>
where
    A: AsyncAdapter + Send + 'static,
{
    let module = rpc_atom(module, "module")?;
    let function = rpc_atom(function, "function")?;
    let reply = rpc_call_atoms(client, module, function, args, label).await?;
    reject_badrpc(reply, label)
}

async fn rpc_call_atoms<A>(
    client: &AsyncClient<A, StatusRpcError>,
    module: Atom,
    function: Atom,
    args: Term,
    label: &'static str,
) -> Result<Term, StatusRpcError>
where
    A: AsyncAdapter + Send + 'static,
{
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
/// as one, a string (Erlang charlist) when wrapped in double quotes (the inner
/// characters are taken literally; escape notation is not interpreted),
/// otherwise an atom. Complex term shapes (tuples / lists / maps) are a
/// follow-up; this covers the atoms / ints / strings increment 1 needs.
fn parse_simple_term(token: &str) -> Result<Term, String> {
    // A double-quoted token is an Erlang string (a list of character codes).
    if token.len() >= 2 && token.starts_with('"') && token.ends_with('"') {
        let inner = &token[1..token.len() - 1];
        let elements = inner.chars().map(|c| int_term(c as i32)).collect();
        return Ok(Term::List {
            elements,
            tail: Box::new(Term::Nil),
        });
    }
    // A base-10 integer (allowing a leading sign). Out-of-i32-range integers
    // would need a BigInt; the simple-term contract covers atoms / ints /
    // strings, and i32 spans the values the harness needs -- reject anything
    // wider with a clear message rather than silently truncating. Decimal
    // syntax decides this, not whether the digits fit a machine integer, so a
    // token too long for `i64` is refused as well instead of becoming an atom.
    let digits = token.strip_prefix(['+', '-']).unwrap_or(token);
    if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
        let n = token.parse::<i32>().map_err(|_| {
            format!("integer arg {token} out of i32 range (big integers are a follow-up)")
        })?;
        return Ok(int_term(n));
    }
    // Everything else is an atom.
    Atom::from_utf8(token.as_bytes())
        .map(Term::Atom)
        .map_err(|e| format!("invalid atom arg {token:?}: {e}"))
}

/// Encode a small non-negative integer as `SmallInteger` (OTP's
/// `SMALL_INTEGER_EXT` for 0..=255), else as `Integer` (`INTEGER_EXT`, i32).
fn int_term(n: i32) -> Term {
    if (0..=255).contains(&n) {
        Term::SmallInteger(n as u8)
    } else {
        Term::Integer(n)
    }
}

/// `cluster rpc <node> <Mod> <Fun> [--arg ...]`: dial `<node>` as a transient
/// hidden node and issue a single generic `rpc:call(Mod, Fun, Args)` over the
/// real dist wire, printing the whole reply term on stdout as `~tw` does
/// (`io_lib:write/1` in the unicode encoding). The ClusterLab harness shells
/// out to it.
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
        &args.dial.cookie,
        args.dial.epmd_address.as_deref(),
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
            println!("{}", erly_etf::io_lib::write_unicode(&term));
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
) -> Result<AsyncClient<erly_dist::tokio::DistConnection, StatusRpcError>, u8> {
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

    let conn = erly_dist::tokio::connect(&identity, &peer_name, cookie, &opts)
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

/// `erlang:statistics/1` key queried by `cluster status` for VM uptime.
///
/// OTP's `erlang:statistics(wall_clock)` returns `{TotalWallClockTime,
/// TimeSinceLastCall}` in milliseconds, where `TotalWallClockTime` is the
/// elapsed wall-clock time since VM boot.
const STATUS_UPTIME_STAT_KEY: &str = "wall_clock";

/// Decode an ETF term as a proper list of atom node names.
///
/// Returns `None` for any non-list term, improper list tail, or non-atom entry.
fn decode_node_list(term: &Term) -> Option<Vec<String>> {
    let mut nodes = Vec::new();
    let mut remaining = term;
    loop {
        match remaining {
            Term::Nil => return Some(nodes),
            Term::List { elements, tail } => {
                for elem in elements {
                    let Term::Atom(atom) = elem else {
                        return None;
                    };
                    nodes.push(atom.as_str().to_owned());
                }
                remaining = tail;
            }
            _ => return None,
        }
    }
}

fn decode_nonneg_u64(term: &Term) -> Option<u64> {
    match term {
        Term::SmallInteger(v) => Some(u64::from(*v)),
        Term::Integer(v) if *v >= 0 => Some(*v as u64),
        Term::BigInt(b) if b.sign != erly_etf::Sign::Negative => {
            // digits is little-endian base-256; fold into u64.
            b.digits.iter().rev().try_fold(0u64, |acc, &limb| {
                acc.checked_mul(256)?.checked_add(u64::from(limb))
            })
        }
        _ => None,
    }
}

fn is_etf_integer(term: &Term) -> bool {
    matches!(
        term,
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_)
    )
}

/// Decode an `erlang:statistics(wall_clock)` reply into node-uptime
/// milliseconds: the total-elapsed first element of
/// `{TotalWallClockTime, TimeSinceLastCall}`, counted from VM boot.
/// Returns `None` unless the reply is a 2-tuple where `TotalWallClockTime` is
/// a non-negative integer and `TimeSinceLastCall` is any ETF integer
/// (concurrent samplers on OTP can observe a negative delta such as
/// `{193, -1}`).
fn decode_uptime_ms(term: &Term) -> Option<u64> {
    let Term::Tuple(elems) = term else {
        return None;
    };
    let [total, since_last] = elems.as_slice() else {
        return None;
    };
    let total_ms = decode_nonneg_u64(total)?;
    if !is_etf_integer(since_last) {
        return None;
    }
    Some(total_ms)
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

fn format_node_list(nodes: &[&str]) -> String {
    if nodes.is_empty() {
        "(none)".to_owned()
    } else {
        nodes.join(", ")
    }
}

/// Format the `cluster status` lines and choose its exit code without
/// substituting empty sets for failed or malformed queries.
fn render_status_report(
    peer: &str,
    connected_nodes: Option<&[String]>,
    hidden_nodes: Option<&[String]>,
    uptime_ms: Option<u64>,
) -> (Vec<String>, u8) {
    let (visible_line, mesh_line) = match (connected_nodes, hidden_nodes) {
        (Some(connected), Some(hidden)) => {
            let hidden_set: std::collections::HashSet<&str> =
                hidden.iter().map(String::as_str).collect();
            let visible: Vec<&str> = connected
                .iter()
                .map(String::as_str)
                .filter(|n| !hidden_set.contains(*n))
                .collect();
            (
                format!("visible: {}", format_node_list(&visible)),
                format!(
                    "mesh:    {} visible, {} hidden, {} total",
                    visible.len(),
                    hidden.len(),
                    connected.len()
                ),
            )
        }
        _ => (
            "visible: (unavailable)".to_owned(),
            "mesh:    (unavailable)".to_owned(),
        ),
    };
    let hidden_line = match hidden_nodes {
        Some(hidden) => {
            let names: Vec<&str> = hidden.iter().map(String::as_str).collect();
            format!("hidden:  {}", format_node_list(&names))
        }
        None => "hidden:  (unavailable)".to_owned(),
    };
    let uptime_line = match uptime_ms {
        Some(ms) => format!("uptime:  {}", format_uptime(ms)),
        None => "uptime:  (unavailable)".to_owned(),
    };
    let lines = vec![
        format!("node:    {peer}"),
        visible_line,
        hidden_line,
        mesh_line,
        uptime_line,
    ];
    let exit_code = if connected_nodes.is_some() && hidden_nodes.is_some() && uptime_ms.is_some() {
        EXIT_SUCCESS
    } else {
        EXIT_EXCEPTION
    };
    (lines, exit_code)
}

async fn run_status_probe<A>(peer: &str, client: &AsyncClient<A, StatusRpcError>) -> CommandOutput
where
    A: AsyncAdapter + Send + 'static,
{
    let mut stderr = Vec::new();

    // erlang:nodes(connected) -- visible + hidden peers
    let connected_nodes = match rpc_call(
        client,
        "erlang",
        "nodes",
        atom_arg_list("connected"),
        "erlang:nodes(connected)",
    )
    .await
    {
        Ok(term) => match decode_node_list(&term) {
            Some(nodes) => Some(nodes),
            None => {
                stderr.push(format!(
                    "warning: unexpected erlang:nodes(connected) reply: {term:?}"
                ));
                None
            }
        },
        Err(e) => {
            stderr.push(format!("warning: erlang:nodes(connected) failed: {e}"));
            None
        }
    };

    // erlang:nodes(hidden)
    let hidden_nodes = match rpc_call(
        client,
        "erlang",
        "nodes",
        atom_arg_list("hidden"),
        "erlang:nodes(hidden)",
    )
    .await
    {
        Ok(term) => match decode_node_list(&term) {
            Some(nodes) => Some(nodes),
            None => {
                stderr.push(format!(
                    "warning: unexpected erlang:nodes(hidden) reply: {term:?}"
                ));
                None
            }
        },
        Err(e) => {
            stderr.push(format!("warning: erlang:nodes(hidden) failed: {e}"));
            None
        }
    };

    // erlang:statistics(wall_clock)
    let uptime_ms = match rpc_call(
        client,
        "erlang",
        "statistics",
        atom_arg_list(STATUS_UPTIME_STAT_KEY),
        "erlang:statistics(wall_clock)",
    )
    .await
    {
        Ok(term) => match decode_uptime_ms(&term) {
            Some(ms) => Some(ms),
            None => {
                stderr.push(format!(
                    "warning: unexpected erlang:statistics(wall_clock) reply: {term:?}"
                ));
                None
            }
        },
        Err(e) => {
            stderr.push(format!(
                "warning: erlang:statistics(wall_clock) failed: {e}"
            ));
            None
        }
    };

    let (stdout, exit_code) = render_status_report(
        peer,
        connected_nodes.as_deref(),
        hidden_nodes.as_deref(),
        uptime_ms,
    );
    CommandOutput {
        stdout,
        stderr,
        exit_code,
    }
}

/// `cluster status`: connect to a peer and query it via OTP `rpc:call` for
/// connected nodes, hidden nodes, and VM uptime.
///
/// Uses `erly_dist::tokio::rpc::AsyncClient` to drive the dist connection directly
/// (no local DREAM scheduler required). Pattern mirrors
/// `erly_inspect::code::tokio`.
///
/// # OTP citations
///
/// - `erlang:nodes/1` with `connected` arg: `lib/kernel/src/net_kernel.erl`
///   `nodes/1` returns visible + hidden peers.
/// - `erlang:nodes/1` with `hidden` arg: returns only hidden peers.
/// - `erlang:statistics(wall_clock)`: returns `{TotalWallClockTime,
///   TimeSinceLastCall}` in milliseconds (pinned OTP 29.1.2 `statistics/1`),
///   whose total is the elapsed time since VM boot.
async fn probe_status(args: ProbeArgs) -> u8 {
    // Connect as a hidden transient node (no Published flag, so the prober
    // does not pollute the peer's `nodes/0`) and drive the connection with the
    // erly_dist::tokio::rpc::AsyncClient, bypassing DreamNode.
    let client = match connect_rpc_client(
        &args.name,
        &args.peer,
        &args.dial.cookie,
        args.dial.epmd_address.as_deref(),
    )
    .await
    {
        Ok(client) => client,
        Err(code) => return code,
    };

    let output = run_status_probe(&args.peer, &client).await;

    // Shut down the driver task cleanly.
    client.shutdown().await;

    output.emit()
}

// ---------------------------------------------------------------------------
// cluster app-status: distributed-application placement probe
// ---------------------------------------------------------------------------

/// Whether `app_name` appears as the first element of any `{App, Description,
/// Vsn}` tuple in a valid `application:which_applications/0` or
/// `application:loaded_applications/0` reply.
///
/// Validates the entire proper list and every `{Atom, _, _}` 3-tuple shape
/// while leaving the description and version metadata fields opaque (OTP
/// accepts arbitrary terms in `.app` `description` and `vsn` metadata).
fn app_in_list(term: &Term, app_name: &str) -> Result<bool, String> {
    let mut remaining = term;
    let mut found = false;
    loop {
        match remaining {
            Term::Nil => return Ok(found),
            Term::List { elements, tail } => {
                for entry in elements {
                    let Term::Tuple(fields) = entry else {
                        return Err(format!(
                            "expected {{App, Description, Vsn}} tuple, got {entry:?}"
                        ));
                    };
                    let [Term::Atom(app), _, _] = fields.as_slice() else {
                        return Err(format!(
                            "expected {{App, Description, Vsn}} tuple, got {entry:?}"
                        ));
                    };
                    if app.as_str() == app_name {
                        found = true;
                    }
                }
                remaining = tail;
            }
            other => {
                return Err(format!("expected proper application list, got {other:?}"));
            }
        }
    }
}

async fn run_app_status_probe<A>(
    app: &str,
    peer: &str,
    client: &AsyncClient<A, StatusRpcError>,
) -> CommandOutput
where
    A: AsyncAdapter + Send + 'static,
{
    let outcome: Result<&'static str, String> = async {
        let which_term = rpc_call(
            client,
            "application",
            "which_applications",
            Term::Nil,
            "application:which_applications/0",
        )
        .await
        .map_err(|e| format!("application:which_applications/0 failed: {e}"))?;
        let running = app_in_list(&which_term, app)
            .map_err(|e| format!("invalid application:which_applications/0 reply: {e}"))?;
        if running {
            return Ok("running");
        }

        let loaded_term = rpc_call(
            client,
            "application",
            "loaded_applications",
            Term::Nil,
            "application:loaded_applications/0",
        )
        .await
        .map_err(|e| format!("application:loaded_applications/0 failed: {e}"))?;
        let loaded = app_in_list(&loaded_term, app)
            .map_err(|e| format!("invalid application:loaded_applications/0 reply: {e}"))?;
        Ok(if loaded { "loaded" } else { "absent" })
    }
    .await;

    match outcome {
        Ok(status) => CommandOutput {
            stdout: vec![status.to_owned()],
            stderr: vec![format!("cluster app-status: {app} on {peer} is {status}")],
            exit_code: EXIT_SUCCESS,
        },
        Err(err) => CommandOutput {
            stdout: Vec::new(),
            stderr: vec![format!("error: {err}")],
            exit_code: EXIT_EXCEPTION,
        },
    }
}

/// `cluster app-status <app> <peer>`: report whether `<app>` is `running`,
/// `loaded`, or `absent` on `<peer>`.
///
/// Dials the peer as a transient hidden node and issues
/// `application:which_applications/0` (running apps). When `<app>` is already
/// running, that observation is decisive and `loaded_applications/0` is not
/// queried; otherwise `application:loaded_applications/0` distinguishes
/// `loaded` from `absent`.
///
/// Prints exactly one of `running` / `loaded` / `absent` on stdout (so a test
/// harness can match it), plus a human note on stderr. Remote RPC errors and
/// malformed replies exit non-zero without printing a status line.
///
/// OTP refs: `application.erl::which_applications/0` +
/// `application.erl::loaded_applications/0`.
async fn probe_app_status(args: AppStatusArgs) -> u8 {
    let client = match connect_rpc_client(
        &args.name,
        &args.peer,
        &args.dial.cookie,
        args.dial.epmd_address.as_deref(),
    )
    .await
    {
        Ok(client) => client,
        Err(code) => return code,
    };

    let output = run_app_status_probe(&args.app, &args.peer, &client).await;

    client.shutdown().await;

    output.emit()
}

// ---------------------------------------------------------------------------
// cluster global-converge: OTP `global` cross-node registry convergence probe
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
enum GlobalConvergeError {
    /// Completed registry observations established divergence.
    Divergent(String),
    /// An RPC/transport/remote error, name collision (`register_name -> no`),
    /// unexpected reply shape, or cleanup failure prevented a complete valid
    /// observation.
    Unavailable(String),
}

fn proper_list_contains(term: &Term, target: &Term) -> Option<bool> {
    let mut remaining = term;
    let mut found = false;
    loop {
        match remaining {
            Term::Nil => return Some(found),
            Term::List { elements, tail } => {
                if elements.iter().any(|elem| elem == target) {
                    found = true;
                }
                remaining = tail;
            }
            _ => return None,
        }
    }
}

/// `cluster global-converge <n1> <n2>`: drive OTP `global` registered-name
/// convergence across a 2-node cluster and report whether the registry
/// converges -- the cross-node `global` proof.
///
/// The `--global-name` probe name is reserved for the duration of this command.
///
/// Sequence (all over real `rpc:call` from a transient hidden prober):
///
///   1. `Pid1 = rpc(n1, erlang, whereis, [global_name_server])` -- a real,
///      always-present daemon-resident pid to register (no fixture needed).
///   2. `rpc(n1, global, register_name, [Name, Pid1])` -> must be `yes` (`no`
///      reports the probe as unavailable without unregistering).
///   3. `rpc(n1, global, sync, [])` and `rpc(n2, global, sync, [])` -- force
///      the registries to exchange and settle.
///   4. `rpc(n2, global, whereis_name, [Name])` -> must equal `Pid1` (the n1
///      pid, resolved cross-node).
///   5. `rpc(n1|n2, global, registered_names, [])` -> must contain `Name` on
///      both nodes.
///   6. Whenever step 2 acknowledged registration, recheck
///      `rpc(n1, global, whereis_name, [Name]) =:= Pid1` before calling
///      `rpc(n1, global, unregister_name, [Name])` + syncing both nodes so
///      failed checks do not leak `Pid1` and a concurrent replacement via
///      `global:re_register_name/2` is not deleted.
///
/// Prints `converged` on stdout and exits `0` on success. Prints `divergent` on
/// stdout and exits `1` only when completed registry observations establish
/// divergence. When the probe is unavailable (name already held, RPC/transport
/// failure, unexpected reply shape, or cleanup failure), prints nothing on
/// stdout, reports the diagnostic on stderr, and exits `1`.
///
/// OTP refs: `global:register_name/2`, `global:sync/0`, `global:whereis_name/1`,
/// `global:registered_names/0` (`lib/kernel/src/global.erl`).
async fn probe_global_converge(args: GlobalConvergeArgs) -> u8 {
    let epmd = args.dial.epmd_address.as_deref();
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
    let mut c1 = match connect_rpc_client(&args.name, &args.n1, &args.dial.cookie, epmd).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    c1.set_rpc_timeout(call_timeout);
    let mut c2 = match connect_rpc_client(&args.name, &args.n2, &args.dial.cookie, epmd).await {
        Ok(c) => c,
        Err(code) => {
            c1.shutdown().await;
            return code;
        }
    };
    c2.set_rpc_timeout(call_timeout);

    let output =
        run_global_converge_probe(&args.n1, &args.n2, &args.global_name, name_atom, &c1, &c2).await;
    c1.shutdown().await;
    c2.shutdown().await;

    output.emit()
}

async fn run_global_converge_probe<A>(
    n1: &str,
    n2: &str,
    global_name: &str,
    name_atom: Atom,
    c1: &AsyncClient<A, StatusRpcError>,
    c2: &AsyncClient<A, StatusRpcError>,
) -> CommandOutput
where
    A: AsyncAdapter + Send + 'static,
{
    match global_converge_seq(n1, n2, global_name, name_atom, c1, c2).await {
        Ok(pid_repr) => CommandOutput {
            stdout: vec!["converged".to_owned()],
            stderr: vec![format!(
                "global converged: {global_name} on {n1} resolved on {n2} to {pid_repr}"
            )],
            exit_code: EXIT_SUCCESS,
        },
        Err(GlobalConvergeError::Divergent(diag)) => CommandOutput {
            stdout: vec!["divergent".to_owned()],
            stderr: vec![format!("global divergent: {diag}")],
            exit_code: EXIT_EXCEPTION,
        },
        Err(GlobalConvergeError::Unavailable(diag)) => CommandOutput {
            stdout: Vec::new(),
            stderr: vec![format!(
                "error: global convergence probe unavailable: {diag}"
            )],
            exit_code: EXIT_EXCEPTION,
        },
    }
}

/// The convergence sequence. Returns `Ok(pid_repr)` (a printable form of the
/// resolved pid) when the registry converges, [`GlobalConvergeError::Divergent`]
/// when completed observations disagree, or [`GlobalConvergeError::Unavailable`]
/// when registration was refused, RPC failed, or cleanup failed.
async fn global_converge_seq<A>(
    n1: &str,
    n2: &str,
    global_name: &str,
    name_atom: Atom,
    c1: &AsyncClient<A, StatusRpcError>,
    c2: &AsyncClient<A, StatusRpcError>,
) -> Result<String, GlobalConvergeError>
where
    A: AsyncAdapter + Send + 'static,
{
    // 1. Resolve a real daemon-resident pid on n1 to register.
    let pid1 = rpc_call(
        c1,
        "erlang",
        "whereis",
        atom_arg_list("global_name_server"),
        "erlang:whereis(global_name_server)",
    )
    .await
    .map_err(|e| GlobalConvergeError::Unavailable(format!("erlang:whereis on {n1} failed: {e}")))?;
    let Term::Pid(_) = &pid1 else {
        return Err(GlobalConvergeError::Unavailable(format!(
            "global_name_server is not a live pid on {n1} (got {pid1:?}); is the kernel app booted?"
        )));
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
    .map_err(|e| {
        GlobalConvergeError::Unavailable(format!("global:register_name on {n1} failed: {e}"))
    })?;
    match &reg {
        Term::Atom(a) if a.as_str() == "yes" => {}
        Term::Atom(a) if a.as_str() == "no" => {
            return Err(GlobalConvergeError::Unavailable(format!(
                "global:register_name({global_name}, _) on {n1} returned `no`"
            )));
        }
        _ => {
            return Err(GlobalConvergeError::Unavailable(format!(
                "global:register_name({global_name}, _) on {n1} returned unexpected reply {reg:?}"
            )));
        }
    }

    // Registration is now acknowledged on n1. Run verification steps and always
    // run cleanup afterward so failed checks do not leak the probe registration
    // onto `global_name_server`, rechecking `global:whereis_name/1` first to
    // avoid removing a replacement already visible at lookup.
    let verify_outcome =
        verify_global_registration(n1, n2, global_name, &name_atom, &pid1, c1, c2).await;

    let cleanup_outcome =
        cleanup_global_registration(n1, n2, global_name, &name_atom, &pid1, c1, c2).await;

    match (verify_outcome, cleanup_outcome) {
        (Ok(pid_repr), Ok(())) => Ok(pid_repr),
        (Ok(_), Err(cleanup_err)) => Err(GlobalConvergeError::Unavailable(cleanup_err)),
        (Err(err), Ok(())) => Err(err),
        (Err(GlobalConvergeError::Divergent(diag)), Err(cleanup_err)) => Err(
            GlobalConvergeError::Divergent(format!("{diag}; cleanup failed: {cleanup_err}")),
        ),
        (Err(GlobalConvergeError::Unavailable(diag)), Err(cleanup_err)) => Err(
            GlobalConvergeError::Unavailable(format!("{diag}; cleanup failed: {cleanup_err}")),
        ),
    }
}

async fn verify_global_registration<A>(
    n1: &str,
    n2: &str,
    global_name: &str,
    name_atom: &Atom,
    pid1: &Term,
    c1: &AsyncClient<A, StatusRpcError>,
    c2: &AsyncClient<A, StatusRpcError>,
) -> Result<String, GlobalConvergeError>
where
    A: AsyncAdapter + Send + 'static,
{
    // 3. global:sync() on both nodes to force the registries to settle.
    for (client, node) in [(c1, n1), (c2, n2)] {
        let sync = rpc_call(client, "global", "sync", Term::Nil, "global:sync/0")
            .await
            .map_err(|e| {
                GlobalConvergeError::Unavailable(format!("global:sync on {node} failed: {e}"))
            })?;
        // `global:sync/0` returns `ok`; its only documented error return is the
        // global-groups definition error (`lib/kernel/src/global.erl`). An RPC
        // deadline surfaces above as a transport error, not through this reply.
        if !matches!(&sync, Term::Atom(a) if a.as_str() == "ok") {
            return Err(GlobalConvergeError::Unavailable(format!(
                "global:sync on {node} returned {sync:?}, expected `ok`"
            )));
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
    .map_err(|e| {
        GlobalConvergeError::Unavailable(format!("global:whereis_name on {n2} failed: {e}"))
    })?;
    if resolved == Term::Atom(Atom::from_utf8(b"undefined").expect("undefined is ASCII")) {
        return Err(GlobalConvergeError::Divergent(format!(
            "global:whereis_name({global_name}) on {n2} returned `undefined` -- name did not \
             replicate cross-node"
        )));
    }
    let Term::Pid(_) = &resolved else {
        return Err(GlobalConvergeError::Unavailable(format!(
            "global:whereis_name({global_name}) on {n2} returned unexpected reply {resolved:?}"
        )));
    };
    if &resolved != pid1 {
        return Err(GlobalConvergeError::Divergent(format!(
            "global:whereis_name({global_name}) on {n2} resolved to {resolved:?}, expected the n1 \
             pid {pid1:?} -- registry resolved to the WRONG pid"
        )));
    }

    // 5. global:registered_names() must contain Name on both nodes.
    let target = Term::Atom(name_atom.clone());
    for (client, node) in [(c1, n1), (c2, n2)] {
        let names = rpc_call(
            client,
            "global",
            "registered_names",
            Term::Nil,
            "global:registered_names/0",
        )
        .await
        .map_err(|e| {
            GlobalConvergeError::Unavailable(format!(
                "global:registered_names on {node} failed: {e}"
            ))
        })?;
        let Some(has) = proper_list_contains(&names, &target) else {
            return Err(GlobalConvergeError::Unavailable(format!(
                "global:registered_names() on {node} returned non-list {names:?}"
            )));
        };
        if !has {
            let diag1 = global_names_diagnostic(c1, name_atom).await;
            let diag2 = global_names_diagnostic(c2, name_atom).await;
            return Err(GlobalConvergeError::Divergent(format!(
                "global:registered_names() on {node} = {names:?} does not contain {global_name}; \
                 {n1}: {diag1}; {n2}: {diag2}"
            )));
        }
    }

    Ok(format!("{resolved:?}"))
}

async fn cleanup_global_registration<A>(
    n1: &str,
    n2: &str,
    global_name: &str,
    name_atom: &Atom,
    pid1: &Term,
    c1: &AsyncClient<A, StatusRpcError>,
    c2: &AsyncClient<A, StatusRpcError>,
) -> Result<(), String>
where
    A: AsyncAdapter + Send + 'static,
{
    // Recheck ownership on the registering peer before calling `unregister_name/1`
    // so a replacement already visible at lookup is left intact (callers should
    // reserve `--global-name` exclusively; OTP `global` has no compare-and-delete).
    let current = rpc_call(
        c1,
        "global",
        "whereis_name",
        arg_list(vec![Term::Atom(name_atom.clone())]),
        "global:whereis_name/1",
    )
    .await
    .map_err(|e| format!("global:whereis_name before unregister on {n1} failed: {e}"))?;
    match &current {
        term if term == pid1 => {}
        Term::Atom(a) if a.as_str() == "undefined" => return Ok(()),
        Term::Pid(_) => return Ok(()),
        other => {
            return Err(format!(
                "global:whereis_name({global_name}) before unregister on {n1} returned unexpected \
                 reply {other:?}"
            ));
        }
    }

    // Leave the daemon cluster reusable for repeated churn rounds. OTP
    // `global` rejects registering the same pid under several global names.
    let unregister = rpc_call(
        c1,
        "global",
        "unregister_name",
        arg_list(vec![Term::Atom(name_atom.clone())]),
        "global:unregister_name/1",
    )
    .await
    .map_err(|e| format!("global:unregister_name on {n1} failed: {e}"))?;
    if !matches!(&unregister, Term::Atom(a) if a.as_str() == "ok") {
        return Err(format!(
            "global:unregister_name({global_name}) on {n1} returned {unregister:?}, expected `ok`"
        ));
    }
    for (client, node) in [(c1, n1), (c2, n2)] {
        let sync = rpc_call(client, "global", "sync", Term::Nil, "global:sync/0")
            .await
            .map_err(|e| format!("global:sync after unregister on {node} failed: {e}"))?;
        if !matches!(&sync, Term::Atom(a) if a.as_str() == "ok") {
            return Err(format!(
                "global:sync after unregister on {node} returned {sync:?}, expected `ok`"
            ));
        }
    }
    Ok(())
}

async fn global_names_diagnostic<A>(
    client: &AsyncClient<A, StatusRpcError>,
    name_atom: &Atom,
) -> String
where
    A: AsyncAdapter + Send + 'static,
{
    let table = Term::Atom(Atom::from_utf8(b"global_names").expect("global_names is ASCII"));
    let name = Term::Atom(name_atom.clone());
    let lookup = rpc_call(
        client,
        "ets",
        "lookup",
        arg_list(vec![table.clone(), name]),
        "ets:lookup(global_names, Name)",
    )
    .await;
    let tab2list = rpc_call(
        client,
        "ets",
        "tab2list",
        arg_list(vec![table.clone()]),
        "ets:tab2list(global_names)",
    )
    .await;
    let select = rpc_call(
        client,
        "ets",
        "select",
        arg_list(vec![table.clone(), global_registered_names_match_spec()]),
        "ets:select(global_names, registered_names_ms)",
    )
    .await;
    let size = rpc_call(
        client,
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
        client,
        "ets",
        "tab2list",
        arg_list(vec![Term::Atom(
            Atom::from_utf8(b"global_locks").expect("global_locks is ASCII"),
        )]),
        "ets:tab2list(global_locks)",
    )
    .await;
    let global_pid_names = rpc_call(
        client,
        "ets",
        "tab2list",
        arg_list(vec![Term::Atom(
            Atom::from_utf8(b"global_pid_names").expect("global_pid_names is ASCII"),
        )]),
        "ets:tab2list(global_pid_names)",
    )
    .await;
    let global_pid_ids = rpc_call(
        client,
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
    use std::sync::Mutex;
    use std::time::Duration;

    use erly_dist::{DistEvent, DistMessage, EnqueueError, NodeDownReason};
    use tokio::sync::mpsc;

    use super::*;

    #[test]
    fn registered_name_search_covers_every_list_segment() {
        let atom = |name: &str| Term::Atom(Atom::from_utf8(name.as_bytes()).unwrap());
        let segmented = Term::List {
            elements: vec![atom("first")],
            tail: Box::new(Term::List {
                elements: vec![atom("second")],
                tail: Box::new(Term::Nil),
            }),
        };
        assert_eq!(
            proper_list_contains(&segmented, &atom("second")),
            Some(true)
        );
        assert_eq!(
            proper_list_contains(&segmented, &atom("absent")),
            Some(false)
        );
        assert_eq!(
            proper_list_contains(&Term::Nil, &atom("first")),
            Some(false)
        );

        let improper = Term::List {
            elements: vec![atom("first")],
            tail: Box::new(atom("tail")),
        };
        assert_eq!(proper_list_contains(&improper, &atom("first")), None);
    }

    type RecordedRpcCalls = Arc<Mutex<Vec<(String, String, Term)>>>;

    #[derive(Debug, thiserror::Error)]
    #[error("fake adapter error")]
    struct FakeAdapterError;

    enum FakeRpcReply {
        Term(Term),
        Close,
        Hang,
    }

    type FakeRpcHandler = Box<dyn FnMut(&str, &str, &Term) -> FakeRpcReply + Send>;

    struct FakeRpcAdapter {
        handler: FakeRpcHandler,
        calls: RecordedRpcCalls,
        tx: mpsc::UnboundedSender<DistEvent>,
        rx: mpsc::UnboundedReceiver<DistEvent>,
        closed: bool,
    }

    impl FakeRpcAdapter {
        fn spawn_client(
            handler: impl FnMut(&str, &str, &Term) -> FakeRpcReply + Send + 'static,
        ) -> (AsyncClient<Self, StatusRpcError>, RecordedRpcCalls) {
            let (tx, rx) = mpsc::unbounded_channel();
            let calls = Arc::new(Mutex::new(Vec::new()));
            let adapter = Self {
                handler: Box::new(handler),
                calls: Arc::clone(&calls),
                tx,
                rx,
                closed: false,
            };
            let local_name = NodeName::parse("probe@127.0.0.1").expect("valid node name");
            let caller = LocalCaller::try_from_raw(local_name, 1).expect("non-zero creation");
            let client = AsyncClient::spawn(adapter, Rpc::new(caller, false));
            (client, calls)
        }

        fn handle_outbound(&mut self, msg: DistMessage) {
            let DistMessage::RegSend {
                to_name, message, ..
            } = msg
            else {
                panic!("expected RegSend rpc request, got {msg:?}");
            };
            assert_eq!(to_name.as_str(), "rex");
            let Term::Tuple(ref outer) = message else {
                panic!("expected $gen_call tuple, got {message:?}");
            };
            let [
                Term::Atom(gen_call),
                Term::Tuple(from),
                Term::Tuple(call_req),
            ] = outer.as_slice()
            else {
                panic!("unexpected rpc payload: {outer:?}");
            };
            assert_eq!(gen_call.as_str(), "$gen_call");
            let [Term::Pid(caller_pid), tag] = from.as_slice() else {
                panic!("unexpected rpc caller tuple: {from:?}");
            };
            let [
                Term::Atom(call_tag),
                Term::Atom(module),
                Term::Atom(function),
                args,
                _gleader,
            ] = call_req.as_slice()
            else {
                panic!("unexpected rpc call tuple: {call_req:?}");
            };
            assert_eq!(call_tag.as_str(), "call");

            self.calls.lock().unwrap().push((
                module.as_str().to_owned(),
                function.as_str().to_owned(),
                args.clone(),
            ));

            match (self.handler)(module.as_str(), function.as_str(), args) {
                FakeRpcReply::Term(reply) => {
                    let _ = self.tx.send(DistEvent::Message(Box::new(DistMessage::Send {
                        to: caller_pid.clone(),
                        message: Term::Tuple(vec![tag.clone(), reply]),
                        trace_token: None,
                    })));
                }
                FakeRpcReply::Close => {
                    if !self.closed {
                        self.closed = true;
                        let _ = self.tx.send(DistEvent::Closed {
                            reason: NodeDownReason::ConnectionClosed,
                        });
                    }
                }
                FakeRpcReply::Hang => {}
            }
        }
    }

    impl AsyncAdapter for FakeRpcAdapter {
        type Error = FakeAdapterError;

        async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
            self.handle_outbound(msg);
            Ok(())
        }

        fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
            self.handle_outbound(msg);
            Ok(())
        }

        fn try_flush(&mut self) -> Result<usize, Self::Error> {
            Ok(0)
        }

        fn pending_write_bytes(&self) -> usize {
            0
        }

        async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
            match self.rx.recv().await {
                Some(ev) => Ok(vec![ev]),
                None => std::future::pending().await,
            }
        }

        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    fn test_pid(id: u32) -> Term {
        let node = Atom::from_utf8(b"n1@127.0.0.1").unwrap();
        Term::Pid(erly_symbols::Pid::new(node, id, 0, 1))
    }

    fn atom(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn proper_list(elements: Vec<Term>) -> Term {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }

    #[tokio::test]
    async fn rpc_call_maps_badrpc_envelope_to_error_at_rpc_boundary() {
        let (client, _) = FakeRpcAdapter::spawn_client(|_m, f, _args| match f {
            "fail" => FakeRpcReply::Term(Term::Tuple(vec![atom("badrpc"), atom("nodedown")])),
            "ok" => FakeRpcReply::Term(Term::Tuple(vec![atom("ok"), Term::Nil])),
            other => panic!("unexpected rpc function {other}"),
        });

        let err = rpc_call(&client, "test", "fail", Term::Nil, "test:fail/0")
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            StatusRpcError::BadRpc {
                call: "test:fail/0",
                ..
            }
        ));

        let ok = rpc_call(&client, "test", "ok", Term::Nil, "test:ok/0")
            .await
            .unwrap();
        assert_eq!(ok, Term::Tuple(vec![atom("ok"), Term::Nil]));

        client.shutdown().await;
    }

    #[test]
    fn status_rpc_error_keeps_timeout_and_node_down_details() {
        let timeout: StatusRpcError = DriveError::<FakeAdapterError>::Timeout {
            label: "global:sync/0",
            timeout: Duration::from_millis(40),
        }
        .into();
        let text = timeout.to_string();
        assert!(text.contains("global:sync/0"), "{text}");
        assert!(text.contains("40ms"), "timeout detail missing: {text}");

        let down: StatusRpcError = DriveError::<FakeAdapterError>::NodeDown {
            label: "global:sync/0",
            reason: ClosedReason::NetTickTimeout,
        }
        .into();
        let text = down.to_string();
        assert!(text.contains("global:sync/0"), "{text}");
        assert!(
            text.contains("NetTickTimeout"),
            "reason detail missing: {text}"
        );
    }

    #[test]
    fn decode_node_list_requires_proper_atom_list() {
        assert_eq!(decode_node_list(&Term::Nil), Some(Vec::new()));

        let segmented = Term::List {
            elements: vec![atom("a@127.0.0.1")],
            tail: Box::new(proper_list(vec![atom("b@127.0.0.1")])),
        };
        assert_eq!(
            decode_node_list(&segmented),
            Some(vec!["a@127.0.0.1".to_owned(), "b@127.0.0.1".to_owned()])
        );

        let mixed = proper_list(vec![atom("a@127.0.0.1"), Term::SmallInteger(7)]);
        assert_eq!(decode_node_list(&mixed), None);

        let improper = Term::List {
            elements: vec![atom("a@127.0.0.1")],
            tail: Box::new(atom("tail@127.0.0.1")),
        };
        assert_eq!(decode_node_list(&improper), None);

        let badrpc = Term::Tuple(vec![atom("badrpc"), atom("nodedown")]);
        assert_eq!(decode_node_list(&badrpc), None);
    }

    #[test]
    fn status_uptime_uses_wall_clock_accepts_negative_delta_and_rejects_bad_shapes() {
        assert_eq!(STATUS_UPTIME_STAT_KEY, "wall_clock");

        assert_eq!(
            decode_uptime_ms(&Term::Tuple(vec![
                Term::SmallInteger(200),
                Term::SmallInteger(15),
            ])),
            Some(200)
        );
        // Concurrent OTP statistics(wall_clock) samplers can emit `{TotalMs, -1}`.
        assert_eq!(
            decode_uptime_ms(&Term::Tuple(vec![
                Term::SmallInteger(193),
                Term::Integer(-1),
            ])),
            Some(193)
        );
        assert_eq!(
            decode_uptime_ms(&Term::Tuple(vec![
                Term::Integer(90_000),
                Term::BigInt(erly_etf::BigInt {
                    sign: erly_etf::Sign::Negative,
                    digits: vec![1],
                }),
            ])),
            Some(90_000)
        );
        assert_eq!(
            decode_uptime_ms(&Term::Tuple(vec![
                Term::BigInt(erly_etf::BigInt {
                    sign: erly_etf::Sign::Positive,
                    digits: vec![0x00, 0x10],
                }),
                Term::SmallInteger(0),
            ])),
            Some(0x1000)
        );

        // Wrong arity, negative total, or non-integer delta must be rejected.
        assert_eq!(
            decode_uptime_ms(&Term::Tuple(vec![Term::SmallInteger(200)])),
            None
        );
        assert_eq!(
            decode_uptime_ms(&Term::Tuple(vec![
                Term::SmallInteger(200),
                Term::SmallInteger(1),
                Term::SmallInteger(2),
            ])),
            None
        );
        assert_eq!(
            decode_uptime_ms(&Term::Tuple(vec![
                Term::SmallInteger(200),
                atom("not_an_int"),
            ])),
            None
        );
        assert_eq!(
            decode_uptime_ms(&Term::Tuple(vec![Term::Integer(-1), Term::SmallInteger(0)])),
            None
        );
    }

    #[tokio::test]
    async fn status_probe_queries_wall_clock_and_keeps_failed_queries_unavailable() {
        // 1. Happy path: peer only supports `wall_clock` (rejecting `uptime` with
        //    OTP's badarg badrpc envelope) and emits a `{193, -1}` negative delta.
        let (client, calls) = FakeRpcAdapter::spawn_client(|m, f, args| match (m, f) {
            ("erlang", "nodes") if *args == atom_arg_list("connected") => {
                FakeRpcReply::Term(proper_list(vec![
                    atom("vis@127.0.0.1"),
                    atom("hid@127.0.0.1"),
                ]))
            }
            ("erlang", "nodes") if *args == atom_arg_list("hidden") => {
                FakeRpcReply::Term(proper_list(vec![atom("hid@127.0.0.1")]))
            }
            ("erlang", "statistics") if *args == atom_arg_list("wall_clock") => {
                FakeRpcReply::Term(Term::Tuple(vec![Term::Integer(5_193), Term::Integer(-1)]))
            }
            ("erlang", "statistics") => FakeRpcReply::Term(Term::Tuple(vec![
                atom("badrpc"),
                Term::Tuple(vec![
                    atom("EXIT"),
                    Term::Tuple(vec![atom("badarg"), Term::Nil]),
                ]),
            ])),
            other => panic!("unexpected rpc {other:?} args={args:?}"),
        });
        let output = run_status_probe("peer@127.0.0.1", &client).await;
        client.shutdown().await;
        assert_eq!(output.exit_code, EXIT_SUCCESS);
        assert!(
            output.stderr.is_empty(),
            "unexpected warnings: {:?}",
            output.stderr
        );
        assert_eq!(
            output.stdout,
            vec![
                "node:    peer@127.0.0.1",
                "visible: vis@127.0.0.1",
                "hidden:  hid@127.0.0.1",
                "mesh:    1 visible, 1 hidden, 2 total",
                "uptime:  5s",
            ]
        );
        assert!(
            calls.lock().unwrap().contains(&(
                "erlang".to_owned(),
                "statistics".to_owned(),
                atom_arg_list("wall_clock"),
            )),
            "status probe must query erlang:statistics(wall_clock)"
        );

        // 2. When erlang:nodes(hidden) returns `{badrpc, nodedown}`, hidden nodes
        //    must NOT fall back to empty (which would leak `hid@127.0.0.1` into
        //    visible), exit code must be 1, and stderr must surface the RPC badrpc
        //    conversion from the typed RPC boundary.
        let (client, _) = FakeRpcAdapter::spawn_client(|m, f, args| match (m, f) {
            ("erlang", "nodes") if *args == atom_arg_list("connected") => {
                FakeRpcReply::Term(proper_list(vec![
                    atom("vis@127.0.0.1"),
                    atom("hid@127.0.0.1"),
                ]))
            }
            ("erlang", "nodes") if *args == atom_arg_list("hidden") => {
                FakeRpcReply::Term(Term::Tuple(vec![atom("badrpc"), atom("nodedown")]))
            }
            ("erlang", "statistics") if *args == atom_arg_list("wall_clock") => {
                FakeRpcReply::Term(Term::Tuple(vec![
                    Term::Integer(5_000),
                    Term::SmallInteger(0),
                ]))
            }
            other => panic!("unexpected rpc {other:?}"),
        });
        let output = run_status_probe("peer@127.0.0.1", &client).await;
        client.shutdown().await;
        assert_eq!(output.exit_code, EXIT_EXCEPTION);
        assert_eq!(output.stdout[1], "visible: (unavailable)");
        assert_eq!(output.stdout[2], "hidden:  (unavailable)");
        assert_eq!(output.stdout[3], "mesh:    (unavailable)");
        assert_eq!(output.stdout[4], "uptime:  5s");
        assert!(
            output
                .stderr
                .iter()
                .any(|line| line.contains("remote RPC failed for erlang:nodes(hidden)")),
            "badrpc must be converted at the RPC boundary: {:?}",
            output.stderr
        );

        // 3. When erlang:nodes(connected) fails, preserve known hidden nodes but
        //    keep visible/mesh unavailable and exit 1.
        let (client, _) = FakeRpcAdapter::spawn_client(|m, f, args| match (m, f) {
            ("erlang", "nodes") if *args == atom_arg_list("connected") => {
                FakeRpcReply::Term(atom("malformed"))
            }
            ("erlang", "nodes") if *args == atom_arg_list("hidden") => {
                FakeRpcReply::Term(proper_list(vec![atom("hid@127.0.0.1")]))
            }
            ("erlang", "statistics") if *args == atom_arg_list("wall_clock") => {
                FakeRpcReply::Term(Term::Tuple(vec![
                    Term::Integer(5_000),
                    Term::SmallInteger(0),
                ]))
            }
            other => panic!("unexpected rpc {other:?}"),
        });
        let output = run_status_probe("peer@127.0.0.1", &client).await;
        client.shutdown().await;
        assert_eq!(output.exit_code, EXIT_EXCEPTION);
        assert_eq!(output.stdout[1], "visible: (unavailable)");
        assert_eq!(output.stdout[2], "hidden:  hid@127.0.0.1");
        assert_eq!(output.stdout[3], "mesh:    (unavailable)");

        // 4. Malformed uptime exits 1 and prints uptime: (unavailable).
        let (client, _) = FakeRpcAdapter::spawn_client(|m, f, args| match (m, f) {
            ("erlang", "nodes") => FakeRpcReply::Term(Term::Nil),
            ("erlang", "statistics") if *args == atom_arg_list("wall_clock") => {
                FakeRpcReply::Term(Term::Tuple(vec![Term::SmallInteger(10)]))
            }
            other => panic!("unexpected rpc {other:?}"),
        });
        let output = run_status_probe("peer@127.0.0.1", &client).await;
        client.shutdown().await;
        assert_eq!(output.exit_code, EXIT_EXCEPTION);
        assert_eq!(output.stdout[4], "uptime:  (unavailable)");
    }

    #[test]
    fn app_in_list_accepts_opaque_metadata_and_validates_tuple_shape() {
        let application =
            |name: &str, desc: Term, vsn: Term| Term::Tuple(vec![atom(name), desc, vsn]);
        let charlist = |s: &str| proper_list(s.bytes().map(Term::SmallInteger).collect());

        // OTP accepts arbitrary terms for description and vsn (e.g. `{probe, metadata, 17}`).
        let opaque_record = application("probe", atom("metadata"), Term::SmallInteger(17));
        let segmented = Term::List {
            elements: vec![
                application("kernel", charlist("ERTS"), charlist("11.0")),
                opaque_record,
            ],
            tail: Box::new(Term::List {
                elements: vec![application("placement_app", Term::Nil, Term::Nil)],
                tail: Box::new(Term::Nil),
            }),
        };
        assert_eq!(app_in_list(&segmented, "probe"), Ok(true));
        assert_eq!(app_in_list(&segmented, "placement_app"), Ok(true));
        assert_eq!(app_in_list(&segmented, "kernel"), Ok(true));
        assert_eq!(app_in_list(&segmented, "absent_app"), Ok(false));

        let improper = Term::List {
            elements: vec![application("placement_app", Term::Nil, Term::Nil)],
            tail: Box::new(Term::SmallInteger(1)),
        };
        assert!(app_in_list(&improper, "placement_app").is_err());

        // Malformed unrelated record after match must still fail validation.
        let malformed_tail_entry = proper_list(vec![
            application("placement_app", Term::Nil, Term::Nil),
            Term::Tuple(vec![atom("broken"), Term::Nil]),
        ]);
        assert!(app_in_list(&malformed_tail_entry, "placement_app").is_err());

        // Non-atom application name must fail validation.
        let non_atom_app = proper_list(vec![Term::Tuple(vec![
            Term::SmallInteger(9),
            Term::Nil,
            Term::Nil,
        ])]);
        assert!(app_in_list(&non_atom_app, "placement_app").is_err());
    }

    #[tokio::test]
    async fn app_status_probe_short_circuits_running_accepts_opaque_metadata_and_surfaces_badrpc() {
        let app_entry =
            |name: &str, desc: Term, vsn: Term| Term::Tuple(vec![atom(name), desc, vsn]);

        // 1. Running app short-circuits without querying loaded_applications/0.
        let (client, calls) = FakeRpcAdapter::spawn_client(move |m, f, _args| match (m, f) {
            ("application", "which_applications") => {
                FakeRpcReply::Term(proper_list(vec![app_entry("my_app", Term::Nil, Term::Nil)]))
            }
            ("application", "loaded_applications") => {
                panic!("loaded_applications/0 must not run when already running")
            }
            other => panic!("unexpected rpc {other:?}"),
        });
        let output = run_app_status_probe("my_app", "peer@127.0.0.1", &client).await;
        client.shutdown().await;
        assert_eq!(output.exit_code, EXIT_SUCCESS);
        assert_eq!(output.stdout, vec!["running"]);
        assert_eq!(calls.lock().unwrap().len(), 1);

        // 2. Loaded app with opaque `{probe, metadata, 17}` record -> "loaded".
        let (client, _) = FakeRpcAdapter::spawn_client(move |m, f, _args| match (m, f) {
            ("application", "which_applications") => FakeRpcReply::Term(Term::Nil),
            ("application", "loaded_applications") => {
                FakeRpcReply::Term(proper_list(vec![app_entry(
                    "probe",
                    atom("metadata"),
                    Term::SmallInteger(17),
                )]))
            }
            other => panic!("unexpected rpc {other:?}"),
        });
        let output = run_app_status_probe("probe", "peer@127.0.0.1", &client).await;
        client.shutdown().await;
        assert_eq!(output.exit_code, EXIT_SUCCESS);
        assert_eq!(output.stdout, vec!["loaded"]);

        // 3. Absent app -> "absent".
        let (client, _) = FakeRpcAdapter::spawn_client(|m, f, _args| match (m, f) {
            ("application", "which_applications") | ("application", "loaded_applications") => {
                FakeRpcReply::Term(Term::Nil)
            }
            other => panic!("unexpected rpc {other:?}"),
        });
        let output = run_app_status_probe("missing_app", "peer@127.0.0.1", &client).await;
        client.shutdown().await;
        assert_eq!(output.exit_code, EXIT_SUCCESS);
        assert_eq!(output.stdout, vec!["absent"]);

        // 4. Remote `{badrpc, terminating}` fails at the typed RPC boundary with
        //    no stdout line and exit 1.
        let (client, _) = FakeRpcAdapter::spawn_client(|m, f, _args| match (m, f) {
            ("application", "which_applications") => {
                FakeRpcReply::Term(Term::Tuple(vec![atom("badrpc"), atom("terminating")]))
            }
            other => panic!("unexpected rpc {other:?}"),
        });
        let output = run_app_status_probe("my_app", "peer@127.0.0.1", &client).await;
        client.shutdown().await;
        assert_eq!(output.exit_code, EXIT_EXCEPTION);
        assert!(
            output.stdout.is_empty(),
            "badrpc must not print a status line: {:?}",
            output.stdout
        );
        assert!(
            output.stderr.iter().any(|line| line.contains(
                "application:which_applications/0 failed: remote RPC failed for application:which_applications/0"
            )),
            "badrpc must be converted at the RPC boundary: {:?}",
            output.stderr
        );
    }

    #[tokio::test]
    async fn global_converge_probe_handles_collision_unavailable_divergence_and_replacement_guard()
    {
        let pid1 = test_pid(42);
        let replacement_pid = test_pid(99);
        let name = Atom::from_utf8(b"probe_name").unwrap();

        // 1. Name collision (`register_name -> no`) -> Unavailable (no stdout
        //    `divergent`, exit 1, and NO unregister_name).
        let pid1_c = pid1.clone();
        let (c1, calls1) = FakeRpcAdapter::spawn_client(move |_m, f, _args| match f {
            "whereis" => FakeRpcReply::Term(pid1_c.clone()),
            "register_name" => FakeRpcReply::Term(atom("no")),
            other => panic!("unexpected n1 call {other}"),
        });
        let (c2, calls2) =
            FakeRpcAdapter::spawn_client(|_m, f, _args| panic!("unexpected n2 call {f}"));
        let output = run_global_converge_probe(
            "n1@127.0.0.1",
            "n2@127.0.0.1",
            "probe_name",
            name.clone(),
            &c1,
            &c2,
        )
        .await;
        c1.shutdown().await;
        c2.shutdown().await;
        assert_eq!(output.exit_code, EXIT_EXCEPTION);
        assert!(
            output.stdout.is_empty(),
            "register_name=no must not print `divergent` on stdout: {:?}",
            output.stdout
        );
        assert!(
            output
                .stderr
                .iter()
                .any(|l| l.contains("probe unavailable") && l.contains("returned `no`")),
            "expected unavailable diagnostic on stderr: {:?}",
            output.stderr
        );
        assert!(
            !calls1
                .lock()
                .unwrap()
                .iter()
                .any(|(_, f, _)| f == "unregister_name")
        );
        assert!(calls2.lock().unwrap().is_empty());

        // 2. RPC `{badrpc, nodedown}` after acknowledged registration ->
        //    Unavailable (empty stdout, exit 1) AND ownership-checked cleanup runs.
        let pid1_c = pid1.clone();
        let mut sync_count = 0usize;
        let (c1, calls1) = FakeRpcAdapter::spawn_client(move |_m, f, _args| match f {
            "whereis" => FakeRpcReply::Term(pid1_c.clone()),
            "register_name" => FakeRpcReply::Term(atom("yes")),
            "sync" if sync_count == 0 => {
                sync_count += 1;
                FakeRpcReply::Term(Term::Tuple(vec![atom("badrpc"), atom("nodedown")]))
            }
            "whereis_name" => FakeRpcReply::Term(pid1_c.clone()),
            "unregister_name" | "sync" => FakeRpcReply::Term(atom("ok")),
            other => panic!("unexpected n1 call {other}"),
        });
        let (c2, calls2) = FakeRpcAdapter::spawn_client(|_m, f, _args| match f {
            "sync" => FakeRpcReply::Term(atom("ok")),
            other => panic!("unexpected n2 call {other}"),
        });
        let output = run_global_converge_probe(
            "n1@127.0.0.1",
            "n2@127.0.0.1",
            "probe_name",
            name.clone(),
            &c1,
            &c2,
        )
        .await;
        c1.shutdown().await;
        c2.shutdown().await;
        assert_eq!(output.exit_code, EXIT_EXCEPTION);
        assert!(
            output.stdout.is_empty(),
            "unavailable probe must not print `divergent`: {:?}",
            output.stdout
        );
        assert!(
            output
                .stderr
                .iter()
                .any(|l| l.contains("probe unavailable") && l.contains("remote RPC failed")),
            "expected unavailable + badrpc diagnostic: {:?}",
            output.stderr
        );
        let n1_funs: Vec<String> = calls1
            .lock()
            .unwrap()
            .iter()
            .map(|(_, f, _)| f.clone())
            .collect();
        assert!(
            n1_funs.contains(&"whereis_name".to_owned())
                && n1_funs.contains(&"unregister_name".to_owned()),
            "cleanup must recheck ownership and unregister after RPC failure: {n1_funs:?}"
        );
        assert!(
            calls2.lock().unwrap().iter().any(|(_, f, _)| f == "sync"),
            "cleanup must sync n2 after unregister"
        );

        // 3. Concurrent `global:re_register_name/2` replaced the probe pid with
        //    `replacement_pid` before verification -> Divergent on stdout, AND
        //    cleanup rechecks ownership on n1 and MUST NOT call unregister_name!
        let pid1_c = pid1.clone();
        let rep_n1 = replacement_pid.clone();
        let (c1, calls1) = FakeRpcAdapter::spawn_client(move |_m, f, _args| match f {
            "whereis" => FakeRpcReply::Term(pid1_c.clone()),
            "register_name" => FakeRpcReply::Term(atom("yes")),
            "sync" => FakeRpcReply::Term(atom("ok")),
            "whereis_name" => FakeRpcReply::Term(rep_n1.clone()),
            "unregister_name" => {
                panic!("cleanup must not unregister a name replaced by another pid")
            }
            other => panic!("unexpected n1 call {other}"),
        });
        let rep_n2 = replacement_pid.clone();
        let (c2, _) = FakeRpcAdapter::spawn_client(move |_m, f, _args| match f {
            "sync" => FakeRpcReply::Term(atom("ok")),
            "whereis_name" => FakeRpcReply::Term(rep_n2.clone()),
            other => panic!("unexpected n2 call {other}"),
        });
        let output = run_global_converge_probe(
            "n1@127.0.0.1",
            "n2@127.0.0.1",
            "probe_name",
            name.clone(),
            &c1,
            &c2,
        )
        .await;
        c1.shutdown().await;
        c2.shutdown().await;
        assert_eq!(output.exit_code, EXIT_EXCEPTION);
        assert_eq!(output.stdout, vec!["divergent"]);
        assert!(
            calls1
                .lock()
                .unwrap()
                .iter()
                .any(|(_, f, _)| f == "whereis_name"),
            "cleanup must recheck whereis_name on n1 before unregistering"
        );
        assert!(
            !calls1
                .lock()
                .unwrap()
                .iter()
                .any(|(_, f, _)| f == "unregister_name"),
            "cleanup must not unregister replacement registration"
        );

        // 4. Observed divergence (`whereis_name -> undefined`) + cleanup failure ->
        //    prints `divergent` and preserves both diagnostics.
        let pid1_c = pid1.clone();
        let (c1, _) = FakeRpcAdapter::spawn_client(move |_m, f, _args| match f {
            "whereis" => FakeRpcReply::Term(pid1_c.clone()),
            "register_name" => FakeRpcReply::Term(atom("yes")),
            "sync" => FakeRpcReply::Term(atom("ok")),
            "whereis_name" => FakeRpcReply::Term(pid1_c.clone()),
            "unregister_name" => FakeRpcReply::Close,
            other => panic!("unexpected n1 call {other}"),
        });
        let (c2, _) = FakeRpcAdapter::spawn_client(|_m, f, _args| match f {
            "sync" => FakeRpcReply::Term(atom("ok")),
            "whereis_name" => FakeRpcReply::Term(atom("undefined")),
            other => panic!("unexpected n2 call {other}"),
        });
        let output = run_global_converge_probe(
            "n1@127.0.0.1",
            "n2@127.0.0.1",
            "probe_name",
            name.clone(),
            &c1,
            &c2,
        )
        .await;
        c1.shutdown().await;
        c2.shutdown().await;
        assert_eq!(output.exit_code, EXIT_EXCEPTION);
        assert_eq!(output.stdout, vec!["divergent"]);
        assert!(
            output
                .stderr
                .iter()
                .any(|l| l.contains("undefined") && l.contains("cleanup failed:")),
            "expected divergence + cleanup diagnostic: {:?}",
            output.stderr
        );

        // 5. Happy convergence -> prints `converged`, exits 0, unregisters own pid.
        let pid1_c = pid1.clone();
        let name_c = name.clone();
        let (mut c1, calls1) = FakeRpcAdapter::spawn_client(move |_m, f, _args| match f {
            "whereis" => FakeRpcReply::Term(pid1_c.clone()),
            "register_name" => FakeRpcReply::Term(atom("yes")),
            "sync" | "unregister_name" => FakeRpcReply::Term(atom("ok")),
            "whereis_name" => FakeRpcReply::Term(pid1_c.clone()),
            "registered_names" => FakeRpcReply::Term(proper_list(vec![Term::Atom(name_c.clone())])),
            other => panic!("unexpected n1 call {other}"),
        });
        let pid1_c2 = pid1.clone();
        let name_c2 = name.clone();
        let (mut c2, _) = FakeRpcAdapter::spawn_client(move |_m, f, _args| match f {
            "sync" => FakeRpcReply::Term(atom("ok")),
            "whereis_name" => FakeRpcReply::Term(pid1_c2.clone()),
            "registered_names" => {
                FakeRpcReply::Term(proper_list(vec![Term::Atom(name_c2.clone())]))
            }
            other => panic!("unexpected n2 call {other}"),
        });
        c1.set_rpc_timeout(Duration::from_secs(2));
        c2.set_rpc_timeout(Duration::from_secs(2));
        let output =
            run_global_converge_probe("n1@127.0.0.1", "n2@127.0.0.1", "probe_name", name, &c1, &c2)
                .await;
        c1.shutdown().await;
        c2.shutdown().await;
        assert_eq!(output.exit_code, EXIT_SUCCESS);
        assert_eq!(output.stdout, vec!["converged"]);
        assert!(
            calls1
                .lock()
                .unwrap()
                .iter()
                .any(|(_, f, _)| f == "unregister_name")
        );

        // 6. Timeout on RPC after registration -> Unavailable (empty stdout, exit 1).
        let pid1_c = pid1;
        let (mut c1, _) = FakeRpcAdapter::spawn_client(move |_m, f, _args| match f {
            "whereis" => FakeRpcReply::Term(pid1_c.clone()),
            "register_name" => FakeRpcReply::Term(atom("yes")),
            "sync" => FakeRpcReply::Hang,
            "whereis_name" => FakeRpcReply::Term(atom("undefined")),
            other => panic!("unexpected n1 call {other}"),
        });
        let (mut c2, _) = FakeRpcAdapter::spawn_client(|_m, f, _args| panic!("unexpected n2 {f}"));
        c1.set_rpc_timeout(Duration::from_millis(40));
        c2.set_rpc_timeout(Duration::from_millis(40));
        let output = run_global_converge_probe(
            "n1@127.0.0.1",
            "n2@127.0.0.1",
            "probe_name",
            Atom::from_utf8(b"probe_name").unwrap(),
            &c1,
            &c2,
        )
        .await;
        c1.shutdown().await;
        c2.shutdown().await;
        assert_eq!(output.exit_code, EXIT_EXCEPTION);
        assert!(output.stdout.is_empty());
        assert!(
            output
                .stderr
                .iter()
                .any(|l| l.contains("probe unavailable") && l.contains("timed out")),
            "expected timeout unavailable diagnostic: {:?}",
            output.stderr
        );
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
        // a silent truncation -- and never an atom named after the digits, even
        // when the token is too long for i64.
        for token in [
            "9999999999999",
            "2147483648",
            "-2147483649",
            "99999999999999999999999",
            "-99999999999999999999999",
            "+99999999999999999999999",
        ] {
            let error = parse_simple_term(token).expect_err(token);
            assert!(error.contains("out of i32 range"), "{token}: {error}");
        }
        assert_eq!(parse_simple_term("2147483647"), Ok(Term::Integer(i32::MAX)));
        assert_eq!(
            parse_simple_term("-2147483648"),
            Ok(Term::Integer(i32::MIN))
        );
        // Digits mixed with letters are still just an atom.
        assert!(matches!(parse_simple_term("12ab"), Ok(Term::Atom(_))));
    }

    #[tokio::test]
    async fn probe_rpc_rejects_overlong_module_before_dial() {
        let args = RpcArgs {
            node: "unreachable@127.0.0.1".to_owned(),
            module: "m".repeat(256),
            function: "run".to_owned(),
            args: Vec::new(),
            name: "dreamvm_probe@127.0.0.1".to_owned(),
            dial: DialArgs {
                cookie: "cookie".to_owned(),
                epmd_address: None,
            },
            timeout_ms: 1,
        };

        assert_eq!(probe_rpc(args).await, EXIT_USAGE);
    }

    #[test]
    fn dial_args_and_outer_cli_commands_redact_cookie_in_debug() {
        let secret = "super-secret-cluster-cookie";
        let dial = DialArgs {
            cookie: secret.to_owned(),
            epmd_address: Some("127.0.0.1:4369".to_owned()),
        };
        let dial_dbg = format!("{dial:?}");
        assert!(!dial_dbg.contains(secret), "{dial_dbg}");
        assert!(dial_dbg.contains("cookie: \"<redacted>\""), "{dial_dbg}");

        let empty_dial = DialArgs {
            cookie: String::new(),
            epmd_address: None,
        };
        let empty_dbg = format!("{empty_dial:?}");
        assert!(empty_dbg.contains("cookie: \"\""), "{empty_dbg}");

        let rpc = RpcArgs {
            node: "peer@127.0.0.1".to_owned(),
            module: "erlang".to_owned(),
            function: "node".to_owned(),
            args: Vec::new(),
            name: "dreamvm_probe@127.0.0.1".to_owned(),
            dial,
            timeout_ms: 1000,
        };
        let cmd = ClusterArgs {
            what: ClusterWhat::Rpc(rpc),
        };
        let cmd_dbg = format!("{cmd:?}");
        assert!(!cmd_dbg.contains(secret), "{cmd_dbg}");
        assert!(cmd_dbg.contains("cookie: \"<redacted>\""), "{cmd_dbg}");
    }
}
