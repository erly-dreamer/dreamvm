//! Clap-derive argument structs for `rizer-explorer`.
//!
//! One struct per subcommand; shared connection flags in `ConnectionArgs`
//! flattened into every subcommand that talks to a remote node.

use std::ffi::OsString;

use clap::{Args, Parser, Subcommand};

// ---------------------------------------------------------------------------
// Root
// ---------------------------------------------------------------------------

/// Single-shot CLI for read-only introspection of a running BEAM cluster.
#[derive(Debug, Parser)]
#[command(name = "rizer-explorer", version)]
pub struct Cli {
    /// Subcommand to run.
    #[command(subcommand)]
    pub command: Commands,
}

// ---------------------------------------------------------------------------
// Top-level subcommand groups
// ---------------------------------------------------------------------------

/// Top-level subcommand groups.
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// List nodes registered with EPMD (no --node required).
    Nodes(NodesArgs),
    /// Process introspection subcommands.
    #[command(subcommand)]
    Process(ProcessCommands),
    /// Application introspection subcommands.
    #[command(subcommand)]
    App(AppCommands),
    /// ETS table introspection subcommands.
    #[command(subcommand)]
    Ets(EtsCommands),
    /// System-level introspection subcommands.
    #[command(subcommand)]
    System(SystemCommands),
}

// ---------------------------------------------------------------------------
// Shared connection flags
// ---------------------------------------------------------------------------

/// Shared connection flags. Flattened into every subcommand that talks to
/// a remote node.
#[derive(Debug, Args, Clone)]
pub struct ConnectionArgs {
    /// Target node (name@host format, e.g. myapp@127.0.0.1).
    #[arg(long, value_name = "NAME@HOST")]
    pub node: String,

    /// Authentication cookie (overrides RIZER_COOKIE env and ~/.erlang.cookie).
    #[arg(long, value_name = "COOKIE")]
    pub cookie: Option<String>,

    /// EPMD address (HOST[:PORT], default 127.0.0.1:4369).
    #[arg(long, value_name = "HOST[:PORT]", default_value = "127.0.0.1:4369")]
    pub epmd: String,

    /// Local node name (default: rizer-explorer-<PID>@127.0.0.1).
    #[arg(long, value_name = "NAME@HOST")]
    pub name: Option<String>,

    /// Connection timeout in seconds (default: 5).
    #[arg(long, value_name = "SECS", default_value = "5")]
    pub connect_timeout: u64,

    /// RPC timeout in seconds (default: 5).
    #[arg(long, value_name = "SECS", default_value = "5")]
    pub rpc_timeout: u64,

    /// Force IPv6 for all connections.
    #[arg(long)]
    pub ipv6: bool,
}

// ---------------------------------------------------------------------------
// nodes
// ---------------------------------------------------------------------------

/// List nodes registered with the EPMD daemon.
#[derive(Debug, Args)]
pub struct NodesArgs {
    /// EPMD address (HOST[:PORT], default 127.0.0.1:4369).
    #[arg(long, value_name = "HOST[:PORT]", default_value = "127.0.0.1:4369")]
    pub epmd: String,
}

// ---------------------------------------------------------------------------
// process subcommands
// ---------------------------------------------------------------------------

/// Process introspection verbs.
#[derive(Debug, Subcommand)]
pub enum ProcessCommands {
    /// List all process PIDs on the node.
    List(ProcessListArgs),
    /// Query process_info for a specific process.
    Info(ProcessInfoArgs),
    /// List registered names (with resolved PIDs).
    Registered(ProcessRegisteredArgs),
    /// Resolve a registered name to its PID.
    Whereis(ProcessWhereis),
    /// Check whether a process is alive.
    IsAlive(ProcessIsAlive),
}

/// `process list` arguments.
#[derive(Debug, Args)]
pub struct ProcessListArgs {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,
}

/// `process info` arguments.
#[derive(Debug, Args)]
pub struct ProcessInfoArgs {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,

    /// PID in OTP textual format (<0.NNN.M>).
    #[arg(long, value_name = "PID")]
    pub pid: String,

    /// Comma-separated info keys to fetch, or "all" for the full set.
    /// Default curated set: status,current_function,message_queue_len,
    /// memory,reductions,registered_name,group_leader,total_heap_size,links.
    #[arg(long, value_name = "K1,K2,...")]
    pub keys: Option<String>,
}

/// `process registered` arguments.
#[derive(Debug, Args)]
pub struct ProcessRegisteredArgs {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,
}

/// `process whereis` arguments.
#[derive(Debug, Args)]
pub struct ProcessWhereis {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,

    /// Registered name to look up.
    #[arg(long = "reg-name", value_name = "NAME")]
    pub reg_name: String,
}

/// `process is-alive` arguments.
#[derive(Debug, Args)]
pub struct ProcessIsAlive {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,

    /// PID in OTP textual format (<0.NNN.M>).
    #[arg(long, value_name = "PID")]
    pub pid: String,
}

// ---------------------------------------------------------------------------
// app subcommands
// ---------------------------------------------------------------------------

/// Application introspection verbs.
#[derive(Debug, Subcommand)]
pub enum AppCommands {
    /// List running (or loaded) applications.
    List(AppListArgs),
    /// Show one level of a supervision tree.
    Tree(AppTreeArgs),
    /// Show the application master PID.
    Master(AppMasterArgs),
}

/// `app list` arguments.
#[derive(Debug, Args)]
pub struct AppListArgs {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,

    /// Show loaded applications instead of running ones.
    #[arg(long)]
    pub loaded: bool,
}

/// `app tree` arguments.
#[derive(Debug, Args)]
pub struct AppTreeArgs {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,

    /// Supervisor PID (<0.N.M>) or registered name.
    #[arg(long, value_name = "PID|NAME")]
    pub supervisor: String,
}

/// `app master` arguments.
#[derive(Debug, Args)]
pub struct AppMasterArgs {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,

    /// Application name atom.
    #[arg(long, value_name = "APP")]
    pub app: String,
}

// ---------------------------------------------------------------------------
// ets subcommands
// ---------------------------------------------------------------------------

/// ETS table introspection verbs.
#[derive(Debug, Subcommand)]
pub enum EtsCommands {
    /// List all ETS tables.
    List(EtsListArgs),
    /// Query table info.
    Info(EtsInfoArgs),
}

/// `ets list` arguments.
#[derive(Debug, Args)]
pub struct EtsListArgs {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,
}

/// `ets info` arguments.
#[derive(Debug, Args)]
pub struct EtsInfoArgs {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,

    /// Table atom name or #Ref<...> textual form.
    #[arg(long, value_name = "NAME|REF")]
    pub table: String,

    /// Comma-separated info keys, or "all" for all supported keys.
    /// Default curated set: name,type,size,memory,owner,protection,keypos.
    #[arg(long, value_name = "K1,K2,...")]
    pub keys: Option<String>,
}

// ---------------------------------------------------------------------------
// system subcommands
// ---------------------------------------------------------------------------

/// System-level introspection verbs.
#[derive(Debug, Subcommand)]
pub enum SystemCommands {
    /// Query erlang:system_info.
    Info(SystemInfoArgs),
    /// Query erlang:memory.
    Memory(SystemMemoryArgs),
    /// Query erlang:statistics.
    Stats(SystemStatsArgs),
    /// Query the number of online schedulers.
    Schedulers(SystemSchedulersArgs),
    /// List connected peer nodes.
    Peers(SystemPeersArgs),
}

/// `system info` arguments.
#[derive(Debug, Args)]
pub struct SystemInfoArgs {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,

    /// Print a single key's value. Without this, a curated set is shown.
    #[arg(long, value_name = "KEY")]
    pub key: Option<String>,
}

/// `system memory` arguments.
#[derive(Debug, Args)]
pub struct SystemMemoryArgs {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,
}

/// `system stats` arguments.
#[derive(Debug, Args)]
pub struct SystemStatsArgs {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,

    /// Statistics key (run_queue, runtime, wall_clock, reductions,
    /// garbage_collection, io, scheduler_wall_time).
    #[arg(long, value_name = "KEY")]
    pub key: String,
}

/// `system schedulers` arguments.
#[derive(Debug, Args)]
pub struct SystemSchedulersArgs {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,
}

/// `system peers` arguments.
#[derive(Debug, Args)]
pub struct SystemPeersArgs {
    /// Connection flags.
    #[command(flatten)]
    pub conn: ConnectionArgs,
}

// ---------------------------------------------------------------------------
// Parsing helper
// ---------------------------------------------------------------------------

/// Parse an argv slice into the root `Cli` struct.
///
/// Returns `Err(exit_code, message)` on argument parse failure.
pub fn parse(argv: &[OsString]) -> Result<Cli, (u8, String)> {
    use clap::error::ErrorKind;
    Cli::try_parse_from(argv).map_err(|e| {
        let code = match e.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => 0,
            _ => 2,
        };
        (code, e.to_string())
    })
}
