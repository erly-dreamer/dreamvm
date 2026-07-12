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

use crate::command::{HostCommand, HostEvent, PgOutbound, ScopeSnapshot};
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
    /// The default scope (the atom passed to [`Self::spawn`], conventionally
    /// `pg`). The scope-free convenience methods (`join` / `get_members` / ...)
    /// target this scope; the scope-explicit `*_in` methods take their own. The
    /// default scope is pre-created in the host task so single-scope consumers
    /// (Phoenix.PubSub uses the default `pg` scope) are unchanged.
    default_scope: Atom,
}

impl PgHostHandle {
    /// Spawn the host task on `runtime` and return the driving handle plus the
    /// event receiver the scheduler drains.
    ///
    /// Builds a Mode-A erly [`Node`] under `node_name` (no listener, no EPMD --
    /// the host's pg-scope bookkeeping needs a `Node` for member monitoring and
    /// notification delivery, but the *wire* transport is the DREAM
    /// coordinator's job), creates the *default*-scope [`PgHost`] for `scope`,
    /// and spawns [`task::run`] onto `runtime`.
    ///
    /// `scope` is the *default* scope (conventionally `pg`, matching OTP's
    /// `pg:start_link/0` = `?DEFAULT_SCOPE`, `pg.erl:194-195`). It is the scope
    /// the scope-free convenience methods target. Additional scopes are created
    /// on demand inside the host task the first time a scope-explicit `*_in`
    /// method names them, so a single spawned host serves every scope -- one
    /// independent registry per scope name, exactly as OTP `pg`'s multiple
    /// `pg:start_link(Scope)` servers are independent (`pg.erl:96-105`).
    ///
    /// `node_name` MUST be the DREAM node's own name (e.g. `"dream@host"`): the
    /// host's `Node::name` is what `PgHost::join` checks local member pids
    /// against (`pid.node() == node.name()`), and DREAM pids carry the DREAM
    /// node name.
    ///
    /// # Returns
    ///
    /// The driving handle, the membership-notification receiver
    /// ([`PgHostEvents`], the scheduler drains it), and the outbound-protocol
    /// receiver ([`PgOutboundEvents`], the node coordinator drains it to re-emit
    /// the host's `discover` / `local_data` / `update` sends over DREAM's
    /// distribution -- the leg that closes cross-node convergence).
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
    ) -> Result<(Self, PgHostEvents, PgOutboundEvents), HostRuntimeError> {
        let name = NodeName::parse(node_name).map_err(|e| HostRuntimeError::InvalidNodeName {
            name: node_name.to_owned(),
            reason: e.to_string(),
        })?;

        let (command_tx, command_rx) = unbounded_channel::<HostCommand>();
        let (event_tx, event_rx): (StdSender<HostEvent>, StdReceiver<HostEvent>) = std_channel();
        let (outbound_tx, outbound_rx): (StdSender<PgOutbound>, StdReceiver<PgOutbound>) =
            std_channel();

        // Build the node + host on the runtime. PgHost::with_substrate is sync
        // but requires a substrate guard, which must be acquired inside the
        // executor (node.substrate() is async). block_on is safe here because
        // spawn() is called from the synchronous setup path, not from within
        // an async task.
        //
        // with_substrate replaces with_node (erly-pg-host-core/src/host.rs:195).
        let cookie = cookie.to_owned();
        let default_scope = scope.clone();
        let (node, pg) = runtime.block_on(async move {
            let config = host_node_config(name, cookie);
            let node = Node::new(config).map_err(|e| HostRuntimeError::NodeBuild {
                reason: e.to_string(),
            })?;
            let pg = {
                let mut sub = node.substrate().await;
                PgHost::with_substrate(&mut sub, scope).map_err(|e| {
                    HostRuntimeError::NodeBuild {
                        reason: e.to_string(),
                    }
                })?
            };
            Ok::<_, HostRuntimeError>((node, pg))
        })?;

        // P2 exit-to-peers: unlike the mint-pid-first hosts (file/code/io/
        // global/net_kernel/erpc), the pg host's BEAM-visible ProcessTable pid
        // is NOT minted here -- it is minted caller-side by wrapping this handle
        // in a `SupervisedPgHost` and calling `spawn_rust_process` AFTER
        // `spawn()` returns and this task has already started. So there is no
        // pid to hand the watcher at task-start, and pg stays log-only on a
        // panic for now. Closing this needs a mint-pid-first restructure of the
        // pg spawn path (see the A1 report); `None` keeps today's behaviour.
        crate::supervise::spawn_supervised(
            &runtime,
            "pg",
            None,
            task::run(
                node,
                default_scope.clone(),
                pg,
                command_rx,
                event_tx,
                outbound_tx,
            ),
        );

        Ok((
            Self {
                command_tx,
                runtime,
                default_scope,
            },
            PgHostEvents { rx: event_rx },
            PgOutboundEvents { rx: outbound_rx },
        ))
    }

    /// The default scope this handle's scope-free methods target (the atom
    /// passed to [`Self::spawn`], conventionally `pg`).
    pub fn default_scope(&self) -> &Atom {
        &self.default_scope
    }

    /// `pg:join(Scope, Group, PidOrPids)` -- add `pids` to `group` in `scope`
    /// atomically.
    ///
    /// Blocks until the host task applies the join (a single
    /// `PgHost::join_many`, OTP-atomic over the whole add set). A non-local
    /// pid surfaces as the typed [`HostRuntimeError::PidNotLocal`] carrying the
    /// offending pid, so the BIF can build OTP's `error:{nolocal, Pid}`. `scope`
    /// names the independent registry to join in (`pg.erl:236-238`); an unknown
    /// scope is created on first use.
    pub fn join_in(
        &self,
        scope: Atom,
        group: EtfTerm,
        pids: Vec<ErlPid>,
    ) -> Result<(), HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::Join {
            scope,
            group,
            pids,
            reply,
        })?;
        self.recv(rx)?
    }

    /// `pg:join/3` against the default scope. See [`Self::join_in`].
    pub fn join(&self, group: EtfTerm, pids: Vec<ErlPid>) -> Result<(), HostRuntimeError> {
        self.join_in(self.default_scope.clone(), group, pids)
    }

    /// `pg:leave(Scope, Group, PidOrPids)` -- remove `pids` from `group` in
    /// `scope`.
    ///
    /// Returns `Ok(true)` when at least one pid was removed, `Ok(false)` when
    /// none of the pids were members (OTP `not_joined`), via a single
    /// `PgHost::leave_many`. A non-local pid surfaces as the typed
    /// [`HostRuntimeError::PidNotLocal`].
    pub fn leave_in(
        &self,
        scope: Atom,
        group: EtfTerm,
        pids: Vec<ErlPid>,
    ) -> Result<bool, HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::Leave {
            scope,
            group,
            pids,
            reply,
        })?;
        self.recv(rx)?
    }

    /// `pg:leave/3` against the default scope. See [`Self::leave_in`].
    pub fn leave(&self, group: EtfTerm, pids: Vec<ErlPid>) -> Result<bool, HostRuntimeError> {
        self.leave_in(self.default_scope.clone(), group, pids)
    }

    /// `pg:monitor_scope(Scope)` -- subscribe `subscriber` to every group in
    /// `scope`.
    ///
    /// Returns the fresh monitor `Ref` and the current scope snapshot. Future
    /// membership changes arrive as [`HostEvent`]s (drained via
    /// [`PgHostEvents`]) carrying this `Ref`.
    pub fn monitor_scope_in(
        &self,
        scope: Atom,
        subscriber: ErlPid,
    ) -> Result<(ErlRef, ScopeSnapshot), HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::MonitorScope {
            scope,
            subscriber,
            reply,
        })?;
        self.recv(rx)?
    }

    /// `pg:monitor_scope/1` against the default scope. See
    /// [`Self::monitor_scope_in`].
    pub fn monitor_scope(
        &self,
        subscriber: ErlPid,
    ) -> Result<(ErlRef, ScopeSnapshot), HostRuntimeError> {
        self.monitor_scope_in(self.default_scope.clone(), subscriber)
    }

    /// `pg:monitor(Scope, Group)` -- subscribe `subscriber` to one group in
    /// `scope`.
    ///
    /// Returns the fresh monitor `Ref` and the group's current members.
    pub fn monitor_in(
        &self,
        scope: Atom,
        group: EtfTerm,
        subscriber: ErlPid,
    ) -> Result<(ErlRef, Vec<ErlPid>), HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::Monitor {
            scope,
            group,
            subscriber,
            reply,
        })?;
        self.recv(rx)?
    }

    /// `pg:monitor/2` against the default scope. See [`Self::monitor_in`].
    pub fn monitor(
        &self,
        group: EtfTerm,
        subscriber: ErlPid,
    ) -> Result<(ErlRef, Vec<ErlPid>), HostRuntimeError> {
        self.monitor_in(self.default_scope.clone(), group, subscriber)
    }

    /// `pg:demonitor(Scope, Ref)` -- stop the subscription `ref_` in `scope`.
    ///
    /// Returns `true` if a subscription was removed, `false` for an unknown ref.
    pub fn demonitor_in(&self, scope: Atom, ref_: ErlRef) -> Result<bool, HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::Demonitor { scope, ref_, reply })?;
        self.recv(rx)
    }

    /// `pg:demonitor/2` against the default scope. See [`Self::demonitor_in`].
    pub fn demonitor(&self, ref_: ErlRef) -> Result<bool, HostRuntimeError> {
        self.demonitor_in(self.default_scope.clone(), ref_)
    }

    /// `pg:get_members(Scope, Group)` -- all members across `scope`'s overlay.
    pub fn get_members_in(
        &self,
        scope: Atom,
        group: EtfTerm,
    ) -> Result<Vec<ErlPid>, HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::GetMembers {
            scope,
            group,
            reply,
        })?;
        self.recv(rx)
    }

    /// `pg:get_members/2` against the default scope. See [`Self::get_members_in`].
    pub fn get_members(&self, group: EtfTerm) -> Result<Vec<ErlPid>, HostRuntimeError> {
        self.get_members_in(self.default_scope.clone(), group)
    }

    /// `pg:get_local_members(Scope, Group)` -- members on this node in `scope`.
    pub fn get_local_members_in(
        &self,
        scope: Atom,
        group: EtfTerm,
    ) -> Result<Vec<ErlPid>, HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::GetLocalMembers {
            scope,
            group,
            reply,
        })?;
        self.recv(rx)
    }

    /// `pg:get_local_members/2` against the default scope. See
    /// [`Self::get_local_members_in`].
    pub fn get_local_members(&self, group: EtfTerm) -> Result<Vec<ErlPid>, HostRuntimeError> {
        self.get_local_members_in(self.default_scope.clone(), group)
    }

    /// `pg:which_groups(Scope)` -- all known groups in `scope` (local + remote).
    pub fn which_groups_in(&self, scope: Atom) -> Result<Vec<EtfTerm>, HostRuntimeError> {
        let (reply, rx) = oneshot::channel();
        self.send(HostCommand::WhichGroups { scope, reply })?;
        self.recv(rx)
    }

    /// `pg:which_groups/1` against the default scope. See [`Self::which_groups_in`].
    pub fn which_groups(&self) -> Result<Vec<EtfTerm>, HostRuntimeError> {
        self.which_groups_in(self.default_scope.clone())
    }

    /// Register `scope` under its name and enter peer-broadcast mode
    /// (`PgHost::enable_peer_broadcast`).
    ///
    /// Call once per scope at host start, *after* the DREAM-side scope name is
    /// registered in the `ProcessTable` so inbound REG_SEND to the scope name
    /// reaches this host. Fire-and-forget: the discover/local_data exchange
    /// completes asynchronously over DREAM's distribution (inbound terms arrive
    /// via [`PgHostHandle::peer_message_in`]).
    pub fn enable_peer_broadcast_in(&self, scope: Atom) -> Result<(), HostRuntimeError> {
        self.send(HostCommand::EnablePeerBroadcast { scope })
    }

    /// Enable peer broadcast for the default scope. See
    /// [`Self::enable_peer_broadcast_in`].
    pub fn enable_peer_broadcast(&self) -> Result<(), HostRuntimeError> {
        self.enable_peer_broadcast_in(self.default_scope.clone())
    }

    /// Feed an inbound pg protocol term (a REG_SEND to `scope`'s name that
    /// arrived over DREAM's distribution) into that scope's peer-broadcast state
    /// machine (`PgHost::handle_peer_message`).
    ///
    /// Fire-and-forget. Driven by `SupervisedPgHost::handle_message` (the DREAM
    /// process registered under the scope name converts the inbound DREAM term
    /// to ETF and calls this) -- or by C7's node-coordinator inbound router.
    pub fn peer_message_in(&self, scope: Atom, term: EtfTerm) -> Result<(), HostRuntimeError> {
        self.send(HostCommand::PeerMessage { scope, term })
    }

    /// Feed an inbound pg protocol term to the default scope. See
    /// [`Self::peer_message_in`].
    pub fn peer_message(&self, term: EtfTerm) -> Result<(), HostRuntimeError> {
        self.peer_message_in(self.default_scope.clone(), term)
    }

    /// Tell the host a local member process exited: reap it from every group
    /// in every scope and fire the resulting `leave` notifications.
    ///
    /// Fire-and-forget. Driven by the scheduler when a process that joined a pg
    /// group exits -- the auto-removal-on-death the scope guarantees. On
    /// single-node DREAM the host's own erly node cannot observe the exit (the
    /// member lives in the scheduler, not as an erly-node mailbox), so the
    /// scheduler is the authority. Maps to `PgHost::leave` per group, which
    /// removes the local occurrences and notifies subscribers, mirroring OTP's
    /// `pg.erl::handle_info({'DOWN', ...})`.
    pub fn member_down(&self, pid: ErlPid) -> Result<(), HostRuntimeError> {
        self.send(HostCommand::MemberDown { pid })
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
/// mailbox. That conversion + enqueue is part of the deferred D3-era pg unit
/// (`10-increments.md` C7 STATUS), landing with the native pg host's
/// headless-boot install and the `pg_monitor` verb.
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

/// The coordinator-side receiver for the host's self-initiated outbound pg
/// protocol sends ([`PgOutbound`]).
///
/// The node coordinator (`dreamvm-node`) drains this each service cycle and
/// re-emits each [`PgOutbound`] as a `DOP_REG_SEND` to the scope name on the
/// peer over DREAM's distribution. This is the outbound twin of [`PgHostEvents`]
/// and the leg that closes the cross-node convergence loop (the host's Mode-A
/// erly node cannot carry these itself).
pub struct PgOutboundEvents {
    rx: StdReceiver<PgOutbound>,
}

impl PgOutboundEvents {
    /// Drain all currently-buffered outbound pg sends. Never blocks.
    ///
    /// Returns the sends in arrival order. An empty `Vec` means none are
    /// pending (or the host task has stopped).
    pub fn drain(&self) -> Vec<PgOutbound> {
        let mut out = Vec::new();
        while let Ok(send) = self.rx.try_recv() {
            out.push(send);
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
/// # Monitor / DOWN forwarding (deferred D3-era pg unit)
///
/// DREAM-side supervision (a supervisor monitoring THIS process, restarting it
/// on crash) is standard `dreamvm-process` machinery once the pg host gets its
/// production install. C7 (`10-increments.md`) did NOT wire that: the pg host
/// has zero production installs in either world (the booted daemon serves pg
/// via loaded `pg.beam` bytecode), so the mint-first spawn + `HostExitRoute` +
/// the `PgHostEvents` drain-and-enqueue defer as one unit to the D3 fiber-await
/// tier (the `pg_monitor` verb's snapshot needs the in-scheduler gen_call
/// await). The reverse direction -- forwarding a DREAM monitor DOWN of a
/// *member* pid into `PgHost` so it drops the member -- is already covered
/// inside the host task: `PgHost::ensure_monitored` monitors each member via its
/// own erly `Node`, and the member's exit fires a `MonitorDown` the task
/// services. No extra DREAM->host DOWN plumbing is needed for member departure;
/// the only open wire is delivering the harvested notifications into DREAM
/// mailboxes, which is that D3-era unit's `drain` + enqueue.
pub struct SupervisedPgHost {
    handle: PgHostHandle,
    /// Atom table for converting an inbound REG_SEND DREAM term to ETF before
    /// feeding it into the host's peer-broadcast state machine.
    atom_table: std::sync::Arc<dreamvm_atom_table::AtomTable>,
}

impl SupervisedPgHost {
    /// Wrap an already-spawned host handle in a supervisable process.
    ///
    /// The returned value is passed to
    /// `dreamvm_rust_process::spawn_rust_process` to register it in the
    /// `ProcessTable` and obtain its supervising `RustProcessHost`. C7 then
    /// registers the scope name -> this process's pid in the `ProcessTable`, so
    /// an inbound REG_SEND to the scope name lands in this process's mailbox and
    /// is forwarded into the host via [`Self::handle_message`].
    ///
    /// `atom_table` must be the VM's shared atom table (the same one the node
    /// coordinator's router converts inbound terms against), so the inbound
    /// DREAM term -> ETF conversion sees the same interned atoms.
    pub fn new(
        handle: PgHostHandle,
        atom_table: std::sync::Arc<dreamvm_atom_table::AtomTable>,
    ) -> Self {
        Self { handle, atom_table }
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
    /// Forward an inbound pg protocol message into the host (C7 inbound path).
    ///
    /// The scope name is registered in the `ProcessTable` -> this process's pid,
    /// so `dreamvm_distribution::router` delivers an inbound REG_SEND to the
    /// scope name as a `MailboxEvent::Message` here. We convert the DREAM term
    /// to an `erly_etf::Term` and hand it to the host via the handle, which
    /// drives `PgHost::handle_peer_message` (the discover / local_data / update
    /// state machine). A non-protocol term is dropped inside the host
    /// (`handle_peer_message` returns `false`); a term that does not convert to
    /// ETF is dropped here. Returns no reply terms: the host's own
    /// notifications flow out via `PgHostEvents`, not as `handle_message`
    /// replies.
    ///
    /// OTP mapping: the scope gen_server's `handle_info/2` for inbound
    /// discover / local_data / update messages (`data_publisher.erl`).
    fn handle_message(&mut self, msg: Term) -> Vec<Term> {
        // A term the converter cannot represent is not a pg protocol message;
        // dropping it is correct (the host would reject it anyway).
        if let Ok(etf) = dreamvm_distribution::term_conv::dream_to_etf(&msg, &self.atom_table) {
            let _ = self.handle.peer_message(etf);
        }
        Vec::new()
    }
}

/// Build the Mode-A `NodeConfig` for the host's internal erly node.
///
/// The bind / EPMD addresses are placeholders: a Mode-A node binds nothing and
/// registers nowhere (`Node::new` ignores them beyond validation), so the host
/// task never opens a socket. The DREAM coordinator owns the real transport.
///
/// `creation: 1` (not 0): the host's `self_pid` and every pid it allocates carry
/// the DREAM node's *name* plus creation 1, never the `nonode@nohost` / creation
/// 0 boot sentinel. So when these pids ride the wire in a captured outbound send
/// (ERLY-4), the coordinator's C4c encode-time resolver leaves them untouched --
/// it only rewrites the sentinel. This works because the same node name is used
/// for the host node, `DreamNode::with_epmd`, and the member pids the BIFs hand
/// in, and pg routing is name-based. The latent footgun (a host minted under a
/// name that later diverges from the coordinator's registered identity) is the
/// same one the C4c `PidGenerator` resolution owns; see
/// `docs/crates/dreamvm-node.md` "Added at v0.5 C4c".
fn host_node_config(name: NodeName, cookie: String) -> NodeConfig {
    // spawn_handler was removed from NodeConfig (erly-node-tokio/src/config.rs).
    NodeConfig {
        name,
        cookie,
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().expect("static placeholder addr"),
        creation: 1,
        epmd_address: "127.0.0.1:4369".parse().expect("static placeholder addr"),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: std::time::Duration::from_secs(60),
    }
}
