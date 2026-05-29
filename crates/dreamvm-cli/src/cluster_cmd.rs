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
//!
//! Attaching to a live daemon to read its full pool (a control-plane RPC) is a
//! deferred follow-on; it needs an IPC surface the daemon does not expose yet.

use std::sync::Arc;

use clap::{Args, Subcommand};
use dreamvm_atom_table::AtomTable;
use dreamvm_node::DreamNode;
use dreamvm_process::ProcessTable;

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
        }
    });
    std::process::ExitCode::from(code)
}

/// Build a transient hidden prober node and dial the peer. Returns the
/// connected `DreamNode` + its `ProcessTable` on success, or an exit code on a
/// usage / connect failure.
async fn dial(args: &ProbeArgs) -> Result<(DreamNode, ProcessTable), u8> {
    let atoms = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atoms));
    let mut node = match DreamNode::start(&args.name, &args.cookie, atoms) {
        Ok(n) => n,
        Err(e) => {
            eprintln!("error: invalid prober node name {:?}: {e}", args.name);
            return Err(EXIT_USAGE);
        }
    };
    match node.connect(&args.peer, &mut proc_table).await {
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
