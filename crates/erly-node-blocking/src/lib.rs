//! Drive a Rust-side BEAM distribution node over blocking I/O.
//!
//! An [`Node`] instance participates in an OTP cluster as a real BEAM node:
//! it binds a TCP listener, registers with EPMD, completes the Erlang
//! distribution handshake on inbound connections, and routes inbound messages
//! to per-pid [`Mailbox`]es. Use it when a long-running Rust-side peer must
//! appear in `nodes()` on real BEAM nodes, accept links and monitors from
//! them, and host typed RPC clients that share one connection per peer.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_node_blocking::{
//!     GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig,
//!     NodeEvent, NodeMode, SendTarget,
//! };
//! use erly_etf::Term;
//! use erly_symbols::{Atom, NodeName};
//! use std::time::Duration;
//!
//! let config = NodeConfig {
//!     name: NodeName::parse("erly@127.0.0.1").unwrap(),
//!     cookie: "secret-cookie".to_string(),
//!     mode: NodeMode::Visible,
//!     bind: "127.0.0.1:0".parse().unwrap(),
//!     creation: 1,
//!     epmd: erly_epmd::blocking::ConnectOptions::default(),
//!     global_strategy: GlobalStrategy::HonestStub,
//!     net_kernel_strategy: NetKernelStrategy::Minimal,
//!     system_message_handler: None,
//!     mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
//!     net_ticktime: Duration::from_secs(60),
//!     tls: None,
//!     tls_connect: None,
//!     spawn_defer_timeout: None,
//! };
//! let mut node = Node::start(config).unwrap();
//!
//! // Bring up a local pid + mailbox the cluster can talk to.
//! let options = erly_node_blocking::MailboxOptions {
//!     policy: MailboxOverflowPolicy::Unbounded,
//!     trap_exit: false,
//! };
//! let (pid, mut mailbox) = node.spawn_local(options);
//! node.register_name(Atom::known("echo"), pid).unwrap();
//!
//! // Drive the node: each poll drains accepts, peer sockets, and events.
//! let events = node.poll(Duration::from_millis(100));
//! for event in events {
//!     match event {
//!         NodeEvent::PeerConnected { node: peer, .. } => {
//!             eprintln!("peer connected: {peer}");
//!         }
//!         NodeEvent::PeerDisconnected { node: peer, .. } => {
//!             eprintln!("peer disconnected: {peer}");
//!         }
//!         _ => {}
//!     }
//! }
//!
//! // Send a message to a registered name on a connected peer.
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! node.connect(&peer).unwrap();
//! let _ = node.send(
//!     SendTarget::RemoteName { node: peer, name: Atom::known("svc") },
//!     Term::Atom(Atom::known("hello")),
//! );
//!
//! node.shutdown().unwrap();
//! ```
//!
//! ## Background
//!
//! To a Rust reader: the Erlang distribution protocol ("dist") is the wire
//! format BEAM nodes use to talk to each other. A real node binds a TCP
//! listener, registers its port and creation with EPMD (the daemon that other
//! nodes ask "where is X?"), and runs a handshake that authenticates the peer
//! via a shared cookie and negotiates capability flags. Once a connection is
//! up, every `Pid ! Msg`, `link/1`, `monitor/2`, and `rpc:call/4` that crosses
//! a node boundary is encoded as a dist control message. This crate speaks
//! that protocol directly: it owns the listener, the EPMD registration, the
//! peer registry, and a per-pid mailbox layer, so your Rust code sees
//! typed [`NodeEvent`]s and uses [`SendTarget`] / [`LinkTarget`] instead of
//! hand-encoding terms.
//!
//! To a BEAM reader: the blocking node is single-threaded by design, mirroring
//! OTP's scheduler-one-per-node assumption. [`Node`] is `!Send` (state is held
//! behind `Rc<RefCell<...>>`); share it by polling it from one thread and
//! using the [`NodePeerHandle`] adapter to host typed RPC clients on the same
//! thread, the same way a `gen_server` callback runs on its own scheduler and
//! is messaged rather than locked.
//!
//! ## Main entry points
//!
//! - [`Node`] - the node handle. Construct via [`Node::start`] (production,
//!   registers with EPMD) or [`Node::start_no_epmd`] (tests). Drive with
//!   [`Node::poll`]; tear down with [`Node::shutdown`].
//! - [`NodeConfig`] - listener bind address, cookie, mode (hidden or visible),
//!   tick time, optional TLS, and the strategies for `global` and
//!   `net_kernel` protocol messages from peers.
//! - [`Mailbox`] - the per-pid receive handle returned by [`Node::subscribe`],
//!   [`Node::spawn_local`], and [`Node::spawn_local_named`]. Pull messages
//!   with [`Mailbox::recv`] or [`Mailbox::try_recv`].
//! - [`NodeEvent`] - what [`Node::poll`] returns: peer up/down, inbound
//!   handshake failures, inbound spawn requests, backpressure transitions,
//!   handler panics. The caller's drive loop dispatches on these.
//! - [`SendTarget`] / [`LinkTarget`] - typed targets for [`Node::send`] and
//!   [`Node::link`] (local pid, local name, remote pid, remote name, alias).
//! - `Node::start_rpc` and the `start_<family>_blocking` constructors host a
//!   typed RPC client (`erly-rpc`, `erly-supervisor-blocking`, ...) that
//!   shares this node's connection to a peer. See [`NodePeerHandle`].
//!
//! ## Related crates
//!
//! - `erly-node-tokio` - async sibling with the same operation surface,
//!   driven by a tokio runtime instead of a blocking poll loop.
//! - `erly-node-substrate` - the runtime-neutral trait
//!   (`NodeSubstrate`) and value types (`SendTarget`, `LinkTarget`,
//!   `GenCallEnvelope`, `SpawnRequest`, ...) this crate re-exports. Host
//!   crates like `erly-genserver-blocking` are written against the trait so
//!   they work under either the blocking or the tokio node.
//! - `erly-erldist` and `erly-erldist-blocking` - the dist codec and the
//!   blocking listener / connection types this crate drives.
//! - `erly-symbols` - the identity types (`NodeName`, `Pid`, `Ref`, `Atom`)
//!   used across the surface.
//!
//! ## Runtime stance and limitations
//!
//! Blocking and single-threaded. [`Node`] owns its TCP listener thread and
//! every per-peer connection; [`Node::poll`] does the socket reads. The node
//! is `!Send` (state lives behind `Rc<RefCell<...>>`); drive it from one
//! thread and host any RPC clients on the same thread.
//!
//! Outbound aliases (`erlang:alias/0,1` minted on the Rust side) are not
//! supported. Inbound alias-targeted messages that are not RPC replies (for
//! an alias minted elsewhere) are silently dropped. The node does not run
//! Erlang code: an inbound `rex` call for any MFA other than
//! `erlang:process_info/2` receives a typed `{badrpc, {'EXIT', undef}}` reply.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client_host;
mod config;
mod conn;
mod error;
mod events;
mod gen_call;
mod global;
mod handler;
#[doc(hidden)]
pub mod identity;
mod links;
mod mailbox;
#[doc(hidden)]
pub mod names;
mod node;
mod peers;
mod send_target;
mod spawn;
mod substrate_event;
mod substrate_impl;
mod system;

pub use client_host::NodePeerHandle;
pub use config::{NetKernelStrategy, NodeConfig, NodeMode};
pub use conn::PeerConnError;
pub use erly_dist::blocking::DistConnection;
pub use error::NodeError;
pub use events::{
    HandlerContext, HandlerKind, NetKernelQueryKind, NodeDownCause, NodeEvent, PeerDirection,
    node_down_reason_term,
};
pub use gen_call::{GenCallEnvelope, GenCallTag};
pub use global::{GlobalHandler, GlobalPhase, GlobalPhaseKind, GlobalResponse, GlobalStrategy};
pub use mailbox::{Mailbox, MailboxError, MailboxEvent, MailboxOptions, MailboxOverflowPolicy};
pub use node::Node;
pub use send_target::{LinkTarget, SendTarget};
pub use spawn::{SpawnMfa, SpawnOpts, SpawnRequest, SpawnResponse};
pub use system::{SystemMessage, SystemMessageHandler, SystemMessageKind};

// The identity and term vocabulary the Node's own surface speaks in, so a
// consumer needs no direct dependency on the crate that defines it.
// `NodeConfig::name` and `connect` take a `NodeName`; `spawn_local` /
// `register_name` / `monitor` / `reply_spawn_request` deal in `Pid`, `Atom`,
// `MonitorTarget` and `Ref`; `NodeError` and `NetKernelQueryKind` carry
// `Atom` / `Pid` / `Term`; `MailboxEvent::MonitorDown` carries a
// `MonitorDownTarget`.
pub use erly_etf::Term;
pub use erly_node_substrate::MonitorDownTarget;
pub use erly_symbols::{Atom, MonitorTarget, NodeName, Pid, Ref};

// Transport configuration and error types `NodeConfig` and `PeerConnError`
// expose. `ConnectOptions` is aliased because the workspace has two distinct
// types under that name and this crate's own docs reference both: the EPMD
// client's (what `NodeConfig::epmd` holds) and `erly-erldist-blocking`'s (what
// `net_ticktime` is threaded into). Same disambiguation `erly-cluster-strategy`
// makes.
pub use erly_dist::blocking::DistBlockingError;
pub use erly_dist::blocking::tls::{TlsAcceptOptions, TlsConnectOptions, TlsDistBlockingError};
pub use erly_epmd::blocking::ConnectOptions as EpmdConnectOptions;

// What the ADR 0025 `Node::start_X_blocking` constructors hand back. Each
// returns `(XClient<NodePeerHandle>, Pid, Mailbox)`, and a caller that wants
// to store one -- in a struct field, behind a helper, anywhere past the `let`
// -- has to be able to spell the client type. Re-exporting the family here is
// what makes a Node-hosted client reachable through one dependency, which is
// the whole point of the Node-bound construction surface.
pub use erly_app_runtime_blocking::AppRuntimeClient;
pub use erly_code_blocking::CodeClient;
pub use erly_cprof_blocking::CprofClient;
pub use erly_dist::rpc::Rpc;
pub use erly_eprof_blocking::EprofClient;
pub use erly_file_blocking::FileClient;
pub use erly_fprof_blocking::FprofClient;
pub use erly_global_blocking::GlobalClient;
pub use erly_instrument_blocking::InstrumentClient;
pub use erly_msacc_blocking::MsaccClient;
pub use erly_net_kernel_blocking::NetKernelClient;
pub use erly_pg_blocking::PgClient;
pub use erly_port_info_blocking::PortInfoClient;
pub use erly_process_info_blocking::ProcessInfoClient;
pub use erly_supervisor_blocking::SupervisorClient;
pub use erly_sys_blocking::SysClient;
pub use erly_system_info_blocking::SystemInfoClient;
pub use erly_trace_blocking::TraceClient;
