//! [`PgHostHandle`]: the synchronous API the pg BIFs (C7) drive, plus
//! [`SupervisedPgHost`], the `RustProcess` that ties the host task's lifecycle
//! to a DREAM process.
//!
//! # The bridge, end to end
//!
//! ```text
//!            sync DREAM world                    async host task
//!   ----------------------------------    -----------------------------
//!   PgHostHandle::join(...)  -- cmd -->    command_rx.recv()
//!                            <-- reply --  oneshot (block_on)
//!                                          pg.join(...) / notify / broadcast
//!   scheduler.drain_events() <- HostEvent  sink mailbox -> std::mpsc
//! ```
//!
//! - Commands flow over a `tokio::sync::mpsc` (sync side `send`s; async task
//!   `recv`s). Query commands carry a `oneshot` reply the handle blocks on via
//!   the stored runtime [`Handle`] (`block_on`), exactly as `dreamvm-bif-pg`'s
//!   `PgScope` bridges its client.
//! - Notifications flow back over a `std::sync::mpsc` the scheduler drains
//!   ([`PgHostHandle::drain_events`]), modelled on A7's socket_delivery.

use std::sync::mpsc::{Receiver as StdReceiver, Sender as StdSender, channel as std_channel};

use dreamvm_term::Term;
use erly_etf::Term as EtfTerm;
use erly_node_tokio::{MailboxOverflowPolicy, Node, NodeConfig, NodeMode};
use erly_pg_host_tokio::PgHost;
use erly_symbols::{Atom, NodeName, Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;

use crate::command::{HostCommand, HostEvent, ScopeSnapshot};
use crate::error::HostRuntimeError;
use crate::task;

/// A synchronous handle onto the supervised pg host task.
///
/// Clone cheaply: every clone shares the same command channel into the one host
/// task. `dreamvm-bif-pg` (C7) holds a handle and drives the local pg BIFs
/// (`join` / `leave` / `monitor_scope` / `monitor` / `demonitor` /
/// `get_members` / `which_groups` / `get_local_members`); the node coordinator
/// drives the peer-event entry points.
///
/// Query methods block the calling thread on a `oneshot` via the stored runtime
/// [`Handle`]. They must NOT be called from within an async context (the
/// `block_on` contract), which holds for the synchronous scheduler/BIF call
/// path.
#[derive(Clone)]
pub struct PgHostHandle {
    /// Outbound command channel into the host task.
    command_tx: UnboundedSender<HostCommand>,
    /// Runtime handle used to `block_on` query replies.
    runtime: Handle,
}

impl PgHostHandle {
    /// Spawn the host task on `runtime` and return the driving handle plus the
    /// event receiver the scheduler drains.
    ///
    /// Builds a Mode-A erly [`Node`] under `node_name` (no listener, no EPMD --
    /// the host's pg-scope bookkeeping needs a `Node` for member monitoring and
    /// notification delivery, but the *wire* transport is the DREAM
    /// coordinator's job), creates a [`PgHost`] for `scope`, and spawns
    /// [`task::run`] onto `runtime`.
    ///
    /// `node_name` MUST be the DREAM node's own name (e.g. `"dream@host"`): the
    /// host's `Node::name` is what `PgHost::join` checks local member pids
    /// against (`pid.node() == node.name()`), and DREAM pids carry the DREAM
    /// node name.
    ///
    /// # Errors
    ///
    /// Returns [`HostRuntimeError::InvalidNodeName`] if `node_name` is not a
    /// valid node name, or [`HostRuntimeError::NodeBuild`] if the erly node
    /// fails to build.
    pub fn spawn(
        node_name: &str,
        cookie: &str,
        scope: Atom,
        runtime: Handle,
    ) -> Result<(Self, PgHostEvents), HostRuntimeError> {
        let name = NodeName::parse(node_name).map_err(|e| HostRuntimeError::InvalidNodeName {
            name: node_name.to_owned(),
            reason: e.to_string(),
        })?;

        let (command_tx, command_rx) = unbounded_channel::<HostCommand>();
        let (event_tx, event_rx): (StdSender<HostEvent>, StdReceiver<HostEvent>) = std_channel();

        // Build the node + host on the runtime: PgHost::with_node is async
        // (it spawns the host's self mailbox), so it must run inside the
        // executor. block_on is safe here because spawn() is called from the
        // synchronous setup path, not from within an async task.
        let cookie = cookie.to_owned();
        let (node, pg) = runtime.block_on(async move {
            let config = host_node_config(name, cookie);
            let node = Node::new(config).map_err(|e| HostRuntimeError::NodeBuild {
                reason: e.to_string(),
            })?;
            let pg = PgHost::with_node(&node, scope).await;
            Ok::<_, HostRuntimeError>((node, pg))
        })?;

        runtime.spawn(task::run(node, pg, command_rx, event_tx));

        Ok((
            Self {
                command_tx,
                runtime,
            },
            PgHostEvents { rx: event_rx },
        ))
    }

    /// `pg:join(Scope, Group, Pid)` -- add `pid` to `group`.
    ///
    /// Blocks until the host task applies the join. Returns the host error
    /// string (e.g. a non-local pid) on failure.
    pub fn join(&self, group: EtfTerm, pid: ErlPid) -> Result<(), HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::Join { group, pid, reply })?;
        self.recv(rx)?
            .map_err(|e| HostRuntimeError::Host { reason: e })
    }

    /// `pg:leave(Scope, Group, Pid)` -- remove one occurrence of `pid`.
    pub fn leave(&self, group: EtfTerm, pid: ErlPid) -> Result<(), HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::Leave { group, pid, reply })?;
        self.recv(rx)?
            .map_err(|e| HostRuntimeError::Host { reason: e })
    }

    /// `pg:monitor_scope(Scope)` -- subscribe `subscriber` to every group.
    ///
    /// Returns the fresh monitor `Ref` and the current scope snapshot. Future
    /// membership changes arrive as [`HostEvent`]s (drained via
    /// [`PgHostEvents`]) carrying this `Ref`.
    pub fn monitor_scope(
        &self,
        subscriber: ErlPid,
    ) -> Result<(ErlRef, ScopeSnapshot), HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::MonitorScope { subscriber, reply })?;
        self.recv(rx)
    }

    /// `pg:monitor(Scope, Group)` -- subscribe `subscriber` to one group.
    ///
    /// Returns the fresh monitor `Ref` and the group's current members.
    pub fn monitor(
        &self,
        group: EtfTerm,
        subscriber: ErlPid,
    ) -> Result<(ErlRef, Vec<ErlPid>), HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::Monitor {
            group,
            subscriber,
            reply,
        })?;
        self.recv(rx)
    }

    /// `pg:demonitor(Scope, Ref)` -- stop the subscription `ref_`.
    ///
    /// Returns `true` if a subscription was removed, `false` for an unknown ref.
    pub fn demonitor(&self, ref_: ErlRef) -> Result<bool, HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::Demonitor { ref_, reply })?;
        self.recv(rx)
    }

    /// `pg:get_members(Scope, Group)` -- all members across the overlay.
    pub fn get_members(&self, group: EtfTerm) -> Result<Vec<ErlPid>, HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::GetMembers { group, reply })?;
        self.recv(rx)
    }

    /// `pg:get_local_members(Scope, Group)` -- members on this node only.
    pub fn get_local_members(&self, group: EtfTerm) -> Result<Vec<ErlPid>, HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::GetLocalMembers { group, reply })?;
        self.recv(rx)
    }

    /// `pg:which_groups(Scope)` -- all known groups (local + remote overlay).
    pub fn which_groups(&self) -> Result<Vec<EtfTerm>, HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::WhichGroups { reply })?;
        self.recv(rx)
    }

    /// Tell the host a cluster peer connected: probe it so the overlay syncs.
    ///
    /// Fire-and-forget (the discover/local_data exchange completes
    /// asynchronously). Driven by the node coordinator's peer-connect path.
    pub fn peer_connected(&self, peer_node: &str) -> Result<(), HostRuntimeError> {
        self.send(HostCommand::PeerConnected {
            peer_node: peer_node.to_owned(),
        })
    }

    /// Tell the host a cluster peer disconnected: drop its overlay contribution.
    ///
    /// Fire-and-forget. Driven by the node coordinator's nodedown path (C4).
    pub fn peer_disconnected(&self, peer_node: &str) -> Result<(), HostRuntimeError> {
        self.send(HostCommand::PeerDisconnected {
            peer_node: peer_node.to_owned(),
        })
    }

    /// Send a [`HostCommand::Shutdown`], stopping the host task.
    ///
    /// Called by the supervising [`SupervisedPgHost`] on its own exit so the
    /// host's lifecycle is tied to the DREAM process.
    pub fn shutdown(&self) {
        let _ = self.command_tx.send(HostCommand::Shutdown);
    }

    /// Push a command, mapping a closed channel to [`HostRuntimeError::HostGone`].
    fn send(&self, cmd: HostCommand) -> Result<(), HostRuntimeError> {
        self.command_tx
            .send(cmd)
            .map_err(|_| HostRuntimeError::HostGone)
    }

    /// Block on a reply oneshot, mapping a dropped sender to
    /// [`HostRuntimeError::HostGone`].
    fn recv<T>(&self, rx: oneshot::Receiver<T>) -> Result<T, HostRuntimeError> {
        self.runtime
            .block_on(rx)
            .map_err(|_| HostRuntimeError::HostGone)
    }
}

/// The scheduler-side receiver for membership notifications.
///
/// The scheduler drains this each slot via [`PgHostEvents::drain`] (the
/// analogue of `dreamvm_resources::socket_delivery::drain`), converts each
/// [`HostEvent`] to a DREAM term, and enqueues it into the subscriber's
/// mailbox. C7 owns that conversion + enqueue.
pub struct PgHostEvents {
    rx: StdReceiver<HostEvent>,
}

impl PgHostEvents {
    /// Drain all currently-buffered membership notifications. Never blocks.
    ///
    /// Returns the events in arrival order. An empty `Vec` means no
    /// notifications are pending (or the host task has stopped).
    pub fn drain(&self) -> Vec<HostEvent> {
        let mut out = Vec::new();
        while let Ok(event) = self.rx.try_recv() {
            out.push(event);
        }
        out
    }
}

/// A `RustProcess` that supervises the pg host task: its lifecycle owns the
/// task's lifecycle.
///
/// Spawned via `dreamvm_rust_process::spawn_rust_process`, this appears in the
/// DREAM `ProcessTable` with a real pid. Its `RustProcessHost` drives it; when
/// the host process exits (via `RustProcessHost::exit`, or the GC drop hook
/// firing on the wrapping `Resource`), `Drop` sends a [`HostCommand::Shutdown`]
/// so the async task stops and the erly `Node` is torn down. That is the
/// start/link/monitor/shutdown/restart-on-crash tie the scope doc requires: the
/// host task lives exactly as long as this DREAM process.
///
/// # Monitor / DOWN forwarding (C7 seam)
///
/// DREAM-side supervision (a supervisor monitoring THIS process, restarting it
/// on crash) is standard `dreamvm-process` machinery once C7 wires the spawn.
/// The reverse direction -- forwarding a DREAM monitor DOWN of a *member* pid
/// into `PgHost` so it drops the member -- is already covered inside the host
/// task: `PgHost::ensure_monitored` monitors each member via its own erly
/// `Node`, and the member's exit fires a `MonitorDown` the task services. No
/// extra DREAM->host DOWN plumbing is needed for member departure; the only
/// open wire is delivering the harvested notifications into DREAM mailboxes,
/// which is C7's `drain` + enqueue.
pub struct SupervisedPgHost {
    handle: PgHostHandle,
}

impl SupervisedPgHost {
    /// Wrap an already-spawned host handle in a supervisable process.
    ///
    /// The returned value is passed to
    /// `dreamvm_rust_process::spawn_rust_process` to register it in the
    /// `ProcessTable` and obtain its supervising `RustProcessHost`.
    pub fn new(handle: PgHostHandle) -> Self {
        Self { handle }
    }

    /// A clone of the driving handle, for the BIF surface (C7) to hold.
    pub fn handle(&self) -> PgHostHandle {
        self.handle.clone()
    }
}

impl Drop for SupervisedPgHost {
    /// On process exit (explicit `exit()` or GC drop hook), stop the host task.
    ///
    /// The async task also stops if every `PgHostHandle` clone is dropped (the
    /// command channel closes); this is the deterministic shutdown when the
    /// supervising process goes away while a BIF still holds a handle clone.
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}

impl dreamvm_rust_process::RustProcess for SupervisedPgHost {
    /// The host process consumes no DREAM mailbox messages at C6: the command
    /// surface is the synchronous [`PgHostHandle`], not the mailbox. Any
    /// message delivered here is ignored (no reply). C7 may extend this to
    /// accept control messages if a use surfaces; today the handle is the
    /// whole command path.
    fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
        Vec::new()
    }
}

/// Build the Mode-A `NodeConfig` for the host's internal erly node.
///
/// The bind / EPMD addresses are placeholders: a Mode-A node binds nothing and
/// registers nowhere (`Node::new` ignores them beyond validation), so the host
/// task never opens a socket. The DREAM coordinator owns the real transport.
fn host_node_config(name: NodeName, cookie: String) -> NodeConfig {
    NodeConfig {
        name,
        cookie,
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().expect("static placeholder addr"),
        creation: 1,
        epmd_address: "127.0.0.1:4369".parse().expect("static placeholder addr"),
        spawn_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: std::time::Duration::from_secs(60),
    }
}
