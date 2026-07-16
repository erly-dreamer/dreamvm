//! The `net_kernel` host drive task + supervisor (ADR 0015 C11).
//!
//! This is the C11 leg of the `NodeSubstrate`-over-`ProcessTable` seam: it moves
//! the OTP `net_kernel` gen_server onto DREAM's
//! [`dreamvm_node_substrate::DreamSubstrateTx`], registering `net_kernel` and
//! serving the connection-state query surface (`nodename` / `get_state` /
//! `ticktime` / `longnames`) plus a host-level `monitor_nodes` subscription.
//!
//! # The one new seam capability: nodeup/nodedown forwarding
//!
//! `net_kernel` is the convergence step that turns DREAM's bespoke dist control
//! into a substrate host. DREAM already runs distribution outside this seam (the
//! dist daemon, epmd, the handshake), and when a peer connects/disconnects the
//! node coordinator pushes a `DistEvent::NodeUp` / `DistEvent::NodeDown` onto the
//! dist inbox. The scheduler's slot-boundary drain already fans
//! `{nodeup, Node}` / `{nodedown, Node}` out to every BEAM process whose
//! `monitor_nodes` *emulator* flag is set (OTP moved `monitor_nodes` into the
//! emulator -- `net_kernel.erl:468`), which is the authoritative path for plain
//! BEAM subscribers and is untouched here.
//!
//! C11's seam delta is the OTHER direction: the scheduler ALSO forwards each
//! node-up/down event INTO this host's mailbox as a sentinel term
//! (`{'$nodeup', Node}` / `{'$nodedown', Node, Reason}`, see
//! [`dreamvm_sched`]'s `forward_node_event_to_net_kernel`), so the host loop
//! lifts it to a [`SubstrateEvent::NodeUp`] / [`SubstrateEvent::NodeDown`]. This
//! is the `NodeSubstrate` contract's inbound node-up/down surface -- the
//! capability the design doc names for C11 -- letting a host serve its own
//! node-list view and `monitor_nodes` subscribers off the substrate event
//! stream rather than off the emulator flag. The host fans the
//! `{nodeup, Node}` / `{nodedown, Node}` message to each subscriber it holds via
//! `HostOp::Send`.
//!
//! Forwarding reuses the existing mailbox-delivery primitive (the scheduler
//! delivers the sentinel into `net_kernel`'s registered mailbox under its
//! `&mut ProcessTable`, exactly where it already delivers everything else), so
//! C11 adds no new scheduler channel and stays ADR-0014-safe.
//!
//! # The shape (mirrors `SupervisedGlobalHost`, C10)
//!
//! There is NO `erly-net-kernel-host-core` crate: erly's `erly-net-kernel` is a
//! sans-io *codec* over the query surface, not a substrate host loop. So -- as
//! the global host owns its registry-protocol decode -- THIS drive task owns the
//! net_kernel gen_server protocol: it lifts each inbound `'$gen_call'` envelope
//! to a [`NetKernelRequest`], answers from its own state, and replies via
//! `reply_gen_call`; and it lifts each forwarded node-event sentinel to a
//! [`SubstrateEvent`] and fans the subscriber messages.
//!
//! - [`SupervisedNetKernelHost`] -- a `RustProcess` whose `ProcessTable` pid is
//!   the one `net_kernel` resolves to. A caller's `gen_server:call(net_kernel,
//!   Req)` (and the forwarded node-event sentinels) land in this process's
//!   mailbox; the scheduler drives them through [`Self::handle_message`], which
//!   forwards each to the tokio drive task. On exit, `Drop` closes the inbound
//!   channel so the task ends.
//!
//! - The tokio drive task ([`drive`], private) -- owns the net_kernel state +
//!   a [`DreamSubstrateTx`]. It `recv().await`s each inbound term and routes:
//!   a node-event sentinel updates the live-node set + fans subscriber sends; a
//!   `'$gen_call'` envelope answers a state query or a `monitor_nodes`
//!   register/unregister.
//!
//! # What lands vs what is deferred
//!
//! LANDED: the host skeleton + registration; the nodeup/nodedown forwarding
//! (the C11 seam delta) end to end; the host-level `monitor_nodes` subscribe /
//! unsubscribe + `{nodeup, Node}` / `{nodedown, Node}` fan-out; and the
//! read-only state queries `nodename` / `get_state` / `ticktime` /
//! `get_net_ticktime` / `longnames`.
//!
//! LANDED (connection control): `{connect, _Type, Node}` -- the
//! `net_kernel:connect_node/1` front door. The host parks an outbound dial on
//! its VM's connect state (`dreamvm_resources::connect_queue`) and replies
//! `true`/`false` ASYNC once the daemon serve loop resolves it, exactly as the
//! `dreamvm_dist:connect_node/1` BIF trap does. This is what lets an interactive
//! `dreamvm erl -sname` / scripted-boot (Elixir/iex/release) node -- where THIS
//! host owns the registered `net_kernel`, not the `dreamvm_net_kernel` BEAM shim
//! -- dial out from BEAM. See [`spawn_connect_reply`].
//!
//! LANDED (tick-time synchronization): `{new_ticktime, T, _}` returns
//! `unchanged` when `T` already matches the configured interval. OTP's remote
//! shell performs this idempotent synchronization before starting its group
//! leader, even when both nodes use the default. A request that would actually
//! change DREAM's distribution timers remains unsupported; acknowledging it
//! without changing the transport would be a lie.
//!
//! DEFERRED (replied `{error, not_supported}`, never faked or hung): the
//! REMAINING connection-control surface (`{disconnect, Node}` / tick-time
//! mutation / `setopts` / `getopts` / `{allow, Nodes}` /
//! the kernel-spawn calls). DREAM's existing dist control owns connection
//! lifecycle + tick management today; moving those onto the host is a follow-on
//! once a consumer needs net_kernel-as-controller (the same "no consumer yet"
//! trigger the design doc's lowest-urgency note records). The
//! `{nodeup, Node, Info}` / `{nodedown, Node, Info}` info-list form (the
//! `monitor_nodes/2` options) is served by the EMULATOR path (the scheduler's
//! `apply_nodeup_to_subscribers` info fan-out) and is not re-implemented at the
//! host layer.

use std::collections::BTreeSet;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::dream_to_etf;
use dreamvm_node_substrate::{
    DreamSubstrateTx, HostOp, HostOpSender, NODEDOWN_FORWARD_SENTINEL, NODEUP_FORWARD_SENTINEL,
};
use dreamvm_process::{PendingMessage, PendingMessageTracker, PidGenerator, SpawnOpts};
use dreamvm_resources::connect_queue::{ConnectReq, ConnectState};
use dreamvm_rust_process::spawn_rust_process;
use dreamvm_sched::Scheduler;
use dreamvm_term::Term as DreamTerm;
use erly_etf::Term as EtfTerm;
use erly_node_substrate::{GenCallEnvelope, NodeSubstrate, SendTarget, SubstrateEvent};
use erly_symbols::{Atom, NodeName, Pid as ErlPid};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::SubstrateWiring;

/// The OTP name the net_kernel host registers under.
const NET_KERNEL: &[u8] = b"net_kernel";

/// The `RustProcess` that supervises the `net_kernel` host drive task.
///
/// Its `ProcessTable` pid is the identity `net_kernel` resolves to, so inbound
/// `'$gen_call'` envelopes AND the scheduler-forwarded node-event sentinels land
/// in this process's mailbox; its `RustProcess` implementation forwards each
/// message to the Tokio task. Its
/// lifecycle owns the task's: on exit, `Drop` closes the inbound channel and the
/// drive loop ends.
///
/// Built in two steps -- [`Self::new`] (before `spawn_rust_process`, to obtain
/// the supervisor pid) then [`Self::start`] (after, to register the name and
/// launch the drive task), the mint-then-Register window of the code / io /
/// global hosts.
pub struct SupervisedNetKernelHost {
    /// The inbound bridge to the drive task: each mailbox message (a
    /// `'$gen_call'` envelope or a node-event sentinel) is forwarded here.
    inbound_tx: UnboundedSender<PendingMessage<dreamvm_term::OffHeapTerm>>,
    pending: PendingMessageTracker,
}

/// The receiver half of the inbound bridge, returned by
/// [`SupervisedNetKernelHost::new`] and consumed by
/// [`SupervisedNetKernelHost::start`].
pub struct NetKernelHostInbound {
    rx: UnboundedReceiver<PendingMessage<dreamvm_term::OffHeapTerm>>,
    connect_state: Arc<ConnectState>,
}

impl SupervisedNetKernelHost {
    /// Build the inbound bridge and return the supervisor `RustProcess` plus the
    /// inbound receiver.
    ///
    /// No tokio task runs yet: the supervisor pid is not known until
    /// `spawn_rust_process` registers the returned `RustProcess`. Call
    /// [`Self::start`] with that pid + the returned [`NetKernelHostInbound`] to
    /// launch the drive task. `connect_state` must come from the scheduler that
    /// will own the host; the inbound half carries it into the async task.
    #[must_use]
    pub fn new(connect_state: Arc<ConnectState>) -> (Self, NetKernelHostInbound) {
        let (inbound_tx, rx) = unbounded_channel();
        (
            Self {
                inbound_tx,
                pending: PendingMessageTracker::new(),
            },
            NetKernelHostInbound { rx, connect_state },
        )
    }

    /// Register `net_kernel -> supervisor_pid` and launch the drive task.
    ///
    /// `supervisor_pid` is the pid `spawn_rust_process` registered the
    /// `RustProcess` under -- the one with the driven mailbox, so the name binds
    /// where inbound envelopes + forwarded node-event sentinels actually land.
    /// `inbound` is the receiver half from [`Self::new`].
    ///
    /// `wiring` bundles the scheduler-side inputs; the net_kernel host is
    /// push-only (it answers state queries from its own snapshot + the node-event
    /// stream, never gating on an authoritative arbitrary-pid liveness read), so
    /// `wiring.query_tx` is unused.
    ///
    /// `node_name` is this node's name -- the reply to `nodename` / the `name`
    /// field of `get_state`. `net_ticktime` is the configured net tick time in
    /// SECONDS (OTP's default is 60); the `ticktime` gen_server reply scales it to
    /// MILLISECONDS, since `net_kernel:get_net_ticktime/0` divides the reply by
    /// 1000 (see `serve`). `longnames` records whether this node uses long names
    /// (the `get_state` `name_domain` + the `longnames` reply). The per-VM
    /// connect state supplied to [`Self::new`] is captured by the async task.
    pub fn start(
        supervisor_pid: ErlPid,
        inbound: NetKernelHostInbound,
        wiring: SubstrateWiring,
        node_name: Atom,
        net_ticktime: u32,
        longnames: bool,
        runtime: &Handle,
    ) {
        let SubstrateWiring {
            host_op_tx,
            pid_gen,
            atom_table,
            // The net_kernel host is push-only (no authoritative-read hatch).
            query_tx: _,
        } = wiring;

        // Bind net_kernel -> the supervisor's (real, mailbox-backed) pid FIRST,
        // so it wins any registration race. A closed channel here means the
        // scheduler is already gone; the host is then inert, the correct degraded
        // behaviour.
        let name = Atom::from_utf8(NET_KERNEL).expect("static atom 'net_kernel'");
        let _ = host_op_tx.send(HostOp::Register {
            name,
            pid: supervisor_pid.clone(),
        });

        let config = NetKernelConfig {
            node_name,
            net_ticktime,
            longnames,
        };
        // P2 exit-to-peers: the supervisor pid was minted before this task
        // starts, so the watcher can exit it abnormally on a panic.
        let exit_route = Some(crate::supervise::HostExitRoute {
            pid: supervisor_pid,
            host_op_tx: host_op_tx.clone(),
        });
        crate::supervise::spawn_supervised(
            runtime,
            "net_kernel",
            exit_route,
            drive(
                inbound.rx,
                host_op_tx,
                pid_gen,
                atom_table,
                config,
                inbound.connect_state,
            ),
        );
    }
}

impl Drop for SupervisedNetKernelHost {
    /// On process exit, drop the inbound sender so the drive task's
    /// `recv().await` returns `None` and the loop ends -- tying the host task's
    /// lifetime to this process (exactly as the code / io / global hosts).
    fn drop(&mut self) {
        // Dropping `inbound_tx` is the signal; the struct holds the only sender.
    }
}

impl dreamvm_rust_process::RustProcess for SupervisedNetKernelHost {
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        Some(self.pending.clone())
    }

    /// Forward an inbound term (a `'$gen_call'` envelope or a node-event
    /// sentinel) to the drive task.
    ///
    /// We do NOT decode here: the decode + the etf conversion + the protocol op
    /// belong on the tokio task, next to the host, so the scheduler thread does
    /// the least work. A send failure means the drive task already ended (the
    /// host is shutting down), so the message is dropped. Returns no inline
    /// replies: the reply path is the `HostOp` channel.
    fn handle_message(&mut self, msg: DreamTerm) -> Vec<DreamTerm> {
        let _ = self
            .inbound_tx
            .send(self.pending.track(dreamvm_term::OffHeapTerm::detach(&msg)));
        Vec::new()
    }
}

/// Install the `net_kernel` host (K-C C-4) and return the supervisor pid.
///
/// `node_name` is this node's Erlang node name atom (e.g. `dream@host`),
/// `net_ticktime` is the configured tick time in seconds (OTP default: 60),
/// and `longnames` records whether this node uses long names.
///
/// The host is additive: it registers `net_kernel` and answers the read-only
/// state-query protocol (`nodename` / `get_state` / `ticktime` / `longnames`).
/// It serves ONE connection-control call -- `{connect, _, Node}` (outbound dial,
/// parked on this VM's connect queue and answered async); the remaining control
/// calls (`{disconnect, Node}` / tick-time mutation) stay on the existing Rust
/// dist path and are replied `{error, not_supported}` via the host -- explicit,
/// never silent. An idempotent `{new_ticktime, Current, _}` is answered
/// `unchanged`, matching OTP and allowing remote-shell startup to synchronize
/// equal intervals.
///
/// No-collide contract: if `net_kernel` is already registered (e.g. the
/// `dreamvm_net_kernel` BEAM shim started it), the caller must NOT call this
/// function. The daemon's `install_native_net_kernel_host` performs that guard.
///
/// Follows the same 4-step pattern as the other host installers.
///
/// # Errors
///
/// Returns a process-limit error when the VM has no slot for the host.
pub fn install_net_kernel_host(
    sched: &mut Scheduler,
    node_name: Atom,
    net_ticktime: u32,
    longnames: bool,
    runtime: &Handle,
) -> Result<ErlPid, dreamvm_process::SpawnLimitError> {
    let (supervised, inbound) = SupervisedNetKernelHost::new(sched.connect_state());
    let (supervisor_pid, host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut())?;

    SupervisedNetKernelHost::start(
        supervisor_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            // Push-only: the net_kernel host answers from its own state snapshot,
            // not the authoritative ProcessTable (no query hatch needed).
            query_tx: None,
        },
        node_name,
        net_ticktime,
        longnames,
        runtime,
    );

    sched.install_rust_host(Box::new(host), "net_kernel");
    Ok(supervisor_pid)
}

/// The static net_kernel configuration the host answers state queries from.
struct NetKernelConfig {
    /// This node's name (the `nodename` reply + the `get_state` `name`).
    node_name: Atom,
    /// The configured net tick time in seconds; the `ticktime` reply scales it
    /// to milliseconds (see `serve`).
    net_ticktime: u32,
    /// Whether this node uses long names (the `get_state` `name_domain`).
    longnames: bool,
}

/// The net_kernel host's mutable state: the live-node set + the monitor_nodes
/// subscribers, both maintained off the forwarded node-event stream.
struct NetKernelState {
    /// The set of currently-connected peer node names, updated on each
    /// forwarded `NodeUp` / `NodeDown`. Sorted (a `BTreeSet`) so the host can
    /// answer a deterministic node list. Does NOT include this node itself
    /// (OTP's `nodes/0` excludes `node()`).
    live_nodes: BTreeSet<Atom>,
    /// The processes subscribed via the host's `{monitor_nodes, true}` call.
    /// Each receives `{nodeup, Node}` / `{nodedown, Node}` as a forwarded event
    /// arrives. A `{monitor_nodes, false}` removes the subscriber.
    subscribers: BTreeSet<ErlPid>,
}

impl NetKernelState {
    fn new() -> Self {
        Self {
            live_nodes: BTreeSet::new(),
            subscribers: BTreeSet::new(),
        }
    }
}

/// The tokio drive loop: owns the net_kernel state + the `DreamSubstrateTx`,
/// routes each inbound term, and replies / fans subscriber sends via the
/// substrate.
///
/// Runs until the inbound channel closes (the supervisor dropped its sender on
/// exit). Each inbound term is one of: a forwarded node-event sentinel (lifted
/// to a [`SubstrateEvent`] and applied), a `'$gen_call'` (served + replied), or
/// anything else (dropped without reply, like any non-protocol info message).
async fn drive(
    mut inbound_rx: UnboundedReceiver<PendingMessage<dreamvm_term::OffHeapTerm>>,
    host_op_tx: HostOpSender,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    config: NetKernelConfig,
    connect_state: Arc<ConnectState>,
) {
    let mut tx = DreamSubstrateTx::new(
        host_op_tx.clone(),
        Arc::clone(&pid_gen),
        Arc::clone(&atom_table),
    );
    let mut state = NetKernelState::new();

    while let Some(dream_term) = inbound_rx.recv().await {
        let dream_term = dream_term.into_inner();
        // Convert the DREAM mailbox term to erly's etf::Term, then route it. A
        // term that does not convert is dropped (a non-protocol info message
        // gets no reply).
        let Ok(etf_term) = dream_to_etf(dream_term.as_term(), &atom_table) else {
            continue;
        };

        // A forwarded node-event sentinel? Apply it (the C11 seam delta).
        if let Some(event) = node_event_of(&etf_term) {
            handle_node_event(&mut state, &mut tx, event);
            continue;
        }

        // A '$gen_call'? Serve + reply. reply_gen_call -> HostOp::Reply,
        // delivered into the caller's mailbox + unpark by C2's drain. An Err is
        // a closed HostOp channel (scheduler gone); the next recv() then also
        // ends the loop, so continue.
        if let Some(envelope) = GenCallEnvelope::try_from_term(&etf_term) {
            // Connection control: `{connect, _Type, Node}` -- the
            // `net_kernel:connect_node/1` front door. DREAM owns the dist
            // transport outside this gen_server, so this cannot be answered from
            // our snapshot: park an outbound dial on this VM's connect queue and
            // reply `true`/`false` ASYNC once the daemon serve loop resolves it
            // (mirrors the `dreamvm_dist:connect_node/1` BIF trap). The read-only
            // state queries below still answer synchronously.
            if let Some(node) = connect_request_node(&envelope.request) {
                spawn_connect_reply(
                    &connect_state,
                    &host_op_tx,
                    &pid_gen,
                    &atom_table,
                    &envelope,
                    node,
                );
                continue;
            }
            let reply = serve(&mut state, &config, &envelope);
            let _ = tx.reply_gen_call(&envelope, reply);
            continue;
        }

        // Anything else: a non-protocol info message; drop it silently.
    }
}

/// Decode a `{connect, _Type, Node}` net_kernel `'$gen_call'` into the target
/// node name.
///
/// OTP's `net_kernel:connect_node(Node)` is `gen_server:call(net_kernel,
/// {connect, normal, Node})` (`lib/kernel/src/net_kernel.erl` `connect_node/1`
/// -> `request/1`). Returns `None` for any other request shape -- the read-only
/// state queries and the other connection-control calls, which are not outbound
/// dials.
fn connect_request_node(request: &EtfTerm) -> Option<String> {
    let EtfTerm::Tuple(elems) = request else {
        return None;
    };
    let EtfTerm::Atom(tag) = elems.first()? else {
        return None;
    };
    if tag.as_str() != "connect" || elems.len() != 3 {
        return None;
    }
    let EtfTerm::Atom(node) = &elems[2] else {
        return None;
    };
    Some(node.as_str().to_owned())
}

/// Park a `{connect, _, Node}` dial on this VM's connect queue and spawn a task
/// that replies `true`/`false` to the `'$gen_call'` once the daemon serve loop
/// resolves it.
///
/// DREAM owns the dist transport outside this gen_server, so `connect_node/1`
/// cannot be served synchronously here. It parks a [`ConnectReq`] (mirroring the
/// `dreamvm_dist:connect_node/1` BIF trap) carrying a callback that forwards the
/// outcome onto a `tokio::oneshot`; the spawned task awaits that and replies the
/// gen_call via a fresh [`DreamSubstrateTx`] (the drive loop's own `tx` is
/// borrowed across the `recv().await`, so the reply path uses cloned channel
/// handles). The connect queue is the same one the daemon serve loop drains
/// (`drain_beam_connect_requests` -> `DreamNode::connect`), so the dial rides
/// the existing interactive/daemon drain with no new wiring.
fn spawn_connect_reply(
    connect_state: &Arc<ConnectState>,
    host_op_tx: &HostOpSender,
    pid_gen: &Arc<PidGenerator>,
    atom_table: &Arc<AtomTable>,
    envelope: &GenCallEnvelope,
    node: String,
) {
    let (otx, orx) = tokio::sync::oneshot::channel::<bool>();
    connect_state.push(ConnectReq {
        node,
        reply: Some(Box::new(move |connected| {
            let _ = otx.send(connected);
        })),
    });

    let host_op_tx = host_op_tx.clone();
    let pid_gen = Arc::clone(pid_gen);
    let atom_table = Arc::clone(atom_table);
    let envelope = envelope.clone();
    crate::supervise::spawn_supervised(
        &Handle::current(),
        "net_kernel_connect_reply",
        // A transient reply task backs no BEAM pid of its own, so a panic here
        // is log-only (no exit route to translate it onto -- we never invent a
        // pid).
        None,
        async move {
            // A dropped sender (nothing drained the queue -- distribution is not
            // being served) resolves `false`, so the caller's `gen_server:call`
            // returns rather than hanging.
            let connected = orx.await.unwrap_or(false);
            let mut tx = DreamSubstrateTx::new(host_op_tx, pid_gen, atom_table);
            let reply = atom(if connected { "true" } else { "false" });
            let _ = tx.reply_gen_call(&envelope, reply);
        },
    );
}

/// Lift a forwarded node-event sentinel term to a [`SubstrateEvent`].
///
/// Recognises the two forwarded sentinels (`{'$nodeup', Node}` /
/// `{'$nodedown', Node, Reason}`). Returns `None` for any other shape (the
/// caller then tries the gen_call decode).
fn node_event_of(term: &EtfTerm) -> Option<SubstrateEvent> {
    let EtfTerm::Tuple(elems) = term else {
        return None;
    };
    let EtfTerm::Atom(tag) = elems.first()? else {
        return None;
    };
    match (tag.as_str(), elems.len()) {
        // {'$nodeup', NodeAtom}
        (NODEUP_FORWARD_SENTINEL, 2) => Some(SubstrateEvent::NodeUp(node_name_of(&elems[1])?)),
        // {'$nodedown', NodeAtom, Reason}
        (NODEDOWN_FORWARD_SENTINEL, 3) => Some(SubstrateEvent::NodeDown {
            node: node_name_of(&elems[1])?,
            reason: elems[2].clone(),
        }),
        _ => None,
    }
}

/// Lift a node-name atom `Term` to a [`NodeName`]. Returns `None` for a non-atom
/// or a non-parseable node name (the forwarded sentinel always carries a valid
/// node atom, so this is the fail-loud guard, not an expected miss).
fn node_name_of(term: &EtfTerm) -> Option<NodeName> {
    let EtfTerm::Atom(a) = term else {
        return None;
    };
    NodeName::parse(a.as_str()).ok()
}

/// Apply a forwarded node-up/down event: update the live-node set and fan the
/// `{nodeup, Node}` / `{nodedown, Node}` message to each host subscriber.
///
/// This is the C11 convergence: a `SubstrateEvent::NodeUp` / `NodeDown` (the
/// inbound `NodeSubstrate` contract surface) drives the host's own node-list
/// view + subscriber fan-out, off the substrate event stream. The bare 2-tuple
/// form is delivered (the `monitor_nodes/2` info-list form is the emulator
/// path, served by the scheduler's `apply_nodeup_to_subscribers`).
fn handle_node_event(state: &mut NetKernelState, tx: &mut DreamSubstrateTx, event: SubstrateEvent) {
    let (node, msg_tag) = match event {
        SubstrateEvent::NodeUp(node) => {
            let node_atom = node_atom(&node);
            state.live_nodes.insert(node_atom.clone());
            (node_atom, "nodeup")
        }
        SubstrateEvent::NodeDown { node, .. } => {
            let node_atom = node_atom(&node);
            state.live_nodes.remove(&node_atom);
            (node_atom, "nodedown")
        }
        // The host is fed only node events here; any other event is ignored.
        _ => return,
    };

    // Snapshot the subscribers so a closed-channel mid-fan does not leave the
    // set half-walked (the Tx send only fails on scheduler shutdown anyway).
    let subscribers: Vec<ErlPid> = state.subscribers.iter().cloned().collect();
    for pid in subscribers {
        // erly's NodeSubstrate::send is the typed send: it crosses the etf
        // boundary and routes a SendTarget::LocalPid onto HostOp::Send {
        // LocalPid }, which C2 delivers into the subscriber's mailbox + unparks
        // it. An Err is a closed HostOp channel (scheduler gone), so stop fanning.
        let message = EtfTerm::Tuple(vec![atom(msg_tag), EtfTerm::Atom(node.clone())]);
        if tx.send(SendTarget::LocalPid(pid), message).is_err() {
            return;
        }
    }
}

/// A decoded `net_kernel` `'$gen_call'` request (the subset the host serves).
///
/// OTP source: `lib/kernel/src/net_kernel.erl` `handle_call` clauses. The
/// connection-control clauses are not decoded here (see the module doc's
/// "deferred" note).
enum NetKernelRequest {
    /// `nodename` -> this node's name (`net_kernel.erl:1242`).
    Nodename,
    /// `get_state` -> the `#{started, name_type, name, name_domain}` map
    /// (`net_kernel.erl:1322`).
    GetState,
    /// `ticktime` / `get_net_ticktime` -> the net tick time in milliseconds
    /// (`net_kernel.erl:1256`; `get_net_ticktime/0` divides by 1000 for seconds).
    Ticktime,
    /// `{new_ticktime, Milliseconds, TransitionMilliseconds}`. DREAM can answer
    /// the idempotent same-value case exactly; a real mutation remains
    /// unsupported until the distribution transport exposes live timer updates.
    NewTicktime { milliseconds: u64 },
    /// `longnames` -> the long/short-names boolean (`net_kernel.erl:1239`).
    Longnames,
    /// `{monitor_nodes, Flag}` -> subscribe (`true`) / unsubscribe (`false`)
    /// the caller for `{nodeup, Node}` / `{nodedown, Node}` host fan-out. (OTP
    /// routes `monitor_nodes` through the emulator process flag; the host form
    /// is DREAM's substrate-side subscription -- the C11 capability.)
    MonitorNodes { flag: bool },
    /// `{is_auth, _Node}` -> `yes` (`net_kernel.erl:1229`). This is the call
    /// `net_adm:ping/1` makes: `gen:call({net_kernel, Node}, '$gen_call',
    /// {is_auth, FromNode})` and matches `yes -> pong; _ -> pang`. A connected
    /// node always answers `yes` (OTP ignores the node argument).
    IsAuth,
}

impl NetKernelRequest {
    /// Decode a `'$gen_call'` request payload into a [`NetKernelRequest`].
    ///
    /// Returns `None` for any shape this host does not serve (the
    /// connection-control calls + malformed terms) -- the drive task replies
    /// `{error, not_supported}` so the caller's `gen_server:call` resolves
    /// rather than hanging, and the unsupported surface stays visible.
    fn decode(request: &EtfTerm) -> Option<Self> {
        match request {
            EtfTerm::Atom(a) => match a.as_str() {
                "nodename" => Some(NetKernelRequest::Nodename),
                "get_state" => Some(NetKernelRequest::GetState),
                // OTP's gen_server call is `ticktime`; net_kernel:get_net_ticktime/0
                // is the public wrapper. Accept both spellings as the same query.
                "ticktime" | "get_net_ticktime" => Some(NetKernelRequest::Ticktime),
                "longnames" => Some(NetKernelRequest::Longnames),
                _ => None,
            },
            EtfTerm::Tuple(elems) => {
                let EtfTerm::Atom(tag) = elems.first()? else {
                    return None;
                };
                match (tag.as_str(), elems.len()) {
                    ("new_ticktime", 3) => {
                        let milliseconds = positive_u64_of(&elems[1])?;
                        let _transition_milliseconds = non_negative_u64_of(&elems[2])?;
                        Some(NetKernelRequest::NewTicktime { milliseconds })
                    }
                    ("monitor_nodes", 2) => {
                        let flag = bool_of(&elems[1])?;
                        Some(NetKernelRequest::MonitorNodes { flag })
                    }
                    // `{is_auth, _Node}` -- the auth probe `net_adm:ping/1`
                    // sends. The node argument is ignored (OTP always answers
                    // `yes` for a connected node).
                    ("is_auth", 2) => Some(NetKernelRequest::IsAuth),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// Decode a non-negative ETF integer that fits the OTP request's machine-sized
/// value. The public `net_kernel` wrapper has already checked these guards, but
/// the host also rejects malformed direct gen-calls instead of accepting a
/// shape OTP could not produce.
fn non_negative_u64_of(term: &EtfTerm) -> Option<u64> {
    erly_etf::term_to_u64(term)
}

fn positive_u64_of(term: &EtfTerm) -> Option<u64> {
    non_negative_u64_of(term).filter(|value| *value > 0)
}

/// Decode an Erlang boolean atom (`true` / `false`) to a Rust `bool`.
fn bool_of(term: &EtfTerm) -> Option<bool> {
    match term {
        EtfTerm::Atom(a) => match a.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Dispatch a decoded request to the net_kernel state and build the OTP wire
/// reply term.
fn serve(
    state: &mut NetKernelState,
    config: &NetKernelConfig,
    envelope: &GenCallEnvelope,
) -> EtfTerm {
    let Some(req) = NetKernelRequest::decode(&envelope.request) else {
        // Unsupported (connection-control or malformed): reply loud, never hang.
        return EtfTerm::Tuple(vec![atom("error"), atom("not_supported")]);
    };
    match req {
        // net_kernel.erl:1242 -- handle_call(nodename, ...) -> State#state.node.
        NetKernelRequest::Nodename => EtfTerm::Atom(config.node_name.clone()),
        // net_kernel.erl:1256 -- handle_call(ticktime, ...) -> T, where T is the
        // tick time in MILLISECONDS (`State#state.tick#tick.time`). The public
        // `get_net_ticktime/0` wrapper does `ticktime_res(request(ticktime))`,
        // and `ticktime_res/1` divides by 1000 to yield SECONDS
        // (`net_kernel.erl:681`). So the gen_server reply must be milliseconds:
        // returning the config value (seconds) unscaled makes `get_net_ticktime`
        // report 0, which crashes `erl -remsh`'s `user_drv:init_remote_shell/3`
        // (it feeds the result to `net_kernel:set_net_ticktime/1`, whose
        // `T > 0` guard then fails). Scale to ms here, matching the
        // `dreamvm_net_kernel` shim's `ticktime` reply.
        NetKernelRequest::Ticktime => non_negative_integer(net_ticktime_milliseconds(config)),
        NetKernelRequest::NewTicktime { milliseconds }
            if milliseconds == net_ticktime_milliseconds(config) =>
        {
            atom("unchanged")
        }
        NetKernelRequest::NewTicktime { .. } => {
            EtfTerm::Tuple(vec![atom("error"), atom("not_supported")])
        }
        // net_kernel.erl:1239 -- handle_call(longnames, ...) -> get(longnames).
        NetKernelRequest::Longnames => atom(if config.longnames { "true" } else { "false" }),
        // net_kernel.erl:1322 -- handle_call(get_state, ...) -> the state map.
        NetKernelRequest::GetState => get_state_map(config),
        NetKernelRequest::MonitorNodes { flag } => {
            // Subscribe / unsubscribe the CALLER (the gen_call's from_pid).
            if flag {
                state.subscribers.insert(envelope.from_pid.clone());
            } else {
                state.subscribers.remove(&envelope.from_pid);
            }
            atom("ok")
        }
        // net_kernel.erl:1229 -- handle_call({is_auth, _Node}, ...) -> yes.
        NetKernelRequest::IsAuth => atom("yes"),
    }
}

/// Build the `get_state` reply map per `net_kernel.erl:1322-1344`.
///
/// `#{started => static, name_type => static, name => Node,
///    name_domain => longnames|shortnames}`. DREAM nodes are statically named
/// (the dynamic-node-name path is not a v0.6 target), so `started` /
/// `name_type` are `static`.
fn get_state_map(config: &NetKernelConfig) -> EtfTerm {
    let name_domain = if config.longnames {
        "longnames"
    } else {
        "shortnames"
    };
    EtfTerm::Map(vec![
        (atom("started"), atom("static")),
        (atom("name_type"), atom("static")),
        (atom("name"), EtfTerm::Atom(config.node_name.clone())),
        (atom("name_domain"), atom(name_domain)),
    ])
}

/// Build an `erly_etf::Term` atom from a static ASCII name (reply tags).
fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("static reply atom is valid"))
}

fn net_ticktime_milliseconds(config: &NetKernelConfig) -> u64 {
    u64::from(config.net_ticktime) * 1_000
}

/// Encode a host-sized non-negative integer without narrowing it to ETF's
/// 32-bit `INTEGER_EXT` representation.
fn non_negative_integer(value: u64) -> EtfTerm {
    if let Ok(value) = u8::try_from(value) {
        return EtfTerm::SmallInteger(value);
    }
    if let Ok(value) = i32::try_from(value) {
        return EtfTerm::Integer(value);
    }

    let bytes = value.to_le_bytes();
    let used = bytes
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |index| index + 1);
    EtfTerm::BigInt(erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits: bytes[..used].to_vec(),
    })
}

/// Re-stamp a `NodeName` as the canonical node `Atom`.
fn node_atom(node: &NodeName) -> Atom {
    Atom::from_utf8(node.as_str().as_bytes()).expect("node name is always a valid atom")
}

#[cfg(test)]
mod tests {
    use super::non_negative_integer;

    #[test]
    fn ticktime_reply_preserves_values_beyond_integer_ext() {
        let ordinary = non_negative_integer(60_000);
        assert_eq!(erly_etf::term_to_u64(&ordinary), Some(60_000));

        let maximum_milliseconds = u64::from(u32::MAX) * 1_000;
        let maximum = non_negative_integer(maximum_milliseconds);
        assert!(matches!(maximum, erly_etf::Term::BigInt(_)));
        assert_eq!(erly_etf::term_to_u64(&maximum), Some(maximum_milliseconds));
    }
}
