//! The `global_name_server` registry host drive task + supervisor (ADR 0015
//! C10).
//!
//! This is the C10 leg of the `NodeSubstrate`-over-`ProcessTable` seam: it wires
//! erly's [`erly_global_host_core::GlobalHost`] (the substrate-generic local
//! `global` name registry) onto DREAM's
//! [`dreamvm_node_substrate::DreamSubstrateTx`] so a `gen_server:call(
//! global_name_server, Req)` round-trips for the registry-transaction protocol
//! (`{register, ...}` / `{unregister, ...}` / `{whereis_name, ...}` /
//! `{send, ...}`).
//!
//! # The one new seam capability: the authoritative-read query hatch
//!
//! `global` is the first host whose registry logic gates on an **authoritative**
//! `is_process_alive` / `whereis` for an arbitrary pid/name -- OTP's
//! `global:where/1` (`global.erl:2070-2082`) treats a name registered to a
//! since-dead pid as free, which the push-only Tx snapshot (the host's own
//! names) cannot detect. So this host's `DreamSubstrateTx` is built with
//! [`DreamSubstrateTx::with_query`](dreamvm_node_substrate::DreamSubstrateTx::with_query):
//! its `is_process_alive` / `whereis` round-trip a
//! [`SubstrateQuery`](dreamvm_node_substrate::SubstrateQuery) to the scheduler
//! drain (`drain_substrate_queries`) and block on the reply, reading the real
//! `ProcessTable`. The drive task runs on the tokio thread; the scheduler
//! answers on its own thread, so blocking the drive task is safe (different
//! threads, no deadlock) -- the request/reply mirror of the `HostOp` effect
//! channel.
//!
//! # The shape (mirrors `SupervisedCodeHost`, C7)
//!
//! The erly `GlobalHost` is a **pure registry struct** -- unlike the file / code
//! / io hosts it has no `with_substrate` / `handle_event` gen_server loop; it
//! exposes direct methods (`register_name` / `unregister_name` / `whereis_name`
//! / `send`) the runtime bridge calls. So THIS drive task owns the
//! gen_server-protocol decode: it lifts each inbound `'$gen_call'` envelope to a
//! [`GlobalRequest`], dispatches to the core method (passing the query-wired
//! `DreamSubstrateTx` as the substrate the core consults for liveness /
//! routing), and replies via `reply_gen_call`.
//!
//! The supervisor split is identical to the code / file / io hosts:
//!
//! - [`SupervisedGlobalHost`] -- a `RustProcess` whose `ProcessTable` pid is the
//!   one `global_name_server` resolves to. A caller's `gen_server:call(
//!   global_name_server, Req)` resolves the name via `whereis_name` to this pid
//!   and `ProcessTable::send`s the `{'$gen_call', {From, Tag}, Req}` envelope
//!   into this process's mailbox; the scheduler drives the mailbox through
//!   `RustProcessHost::drive` -> [`SupervisedGlobalHost::handle_message`], which
//!   forwards the raw term to the tokio drive task. On exit, `Drop` closes the
//!   inbound channel so the task ends.
//!
//! - The tokio drive task ([`drive`], private) -- owns the erly `GlobalHost` and
//!   a query-wired `DreamSubstrateTx`. It `recv().await`s each inbound term,
//!   decodes the gen_call envelope + request, runs the registry op, and replies
//!   via `tx.reply_gen_call`. C2's `drain_host_ops` delivers the reply into the
//!   caller's mailbox + unparks it.
//!
//! # What lands vs what is deferred
//!
//! The erly `GlobalHost` core is a **local-node** registry (per its module doc:
//! "the full OTP `global` protocol maintains a cluster-wide registry via a
//! distributed lock-set protocol... this crate is local-node only"). So this
//! host serves the local registry transaction set -- `register_name` (with the
//! `where/1` liveness-aware stale-entry overwrite + the
//! `global_multi_name_action` dup-pid rule), `unregister_name`, `whereis_name`,
//! and `send` -- which is the registry surface a single-node DREAM uses. The
//! cluster-wide distributed-lock protocol (`{registrar, Fun}` /
//! `trans_all_known` / `lock_set` / name-collision resolution,
//! `global.erl:1058-1075`) is NOT served: it is an erly-side extension (the
//! erly core defers it), gated on the erly cluster-global work, and flagged here
//! rather than faked. The high-level-trace / get_known / get_synced / sync
//! introspection calls are likewise out (cluster-protocol state this local host
//! does not hold). See `docs/design/node-substrate-over-process-table.md` C10.

use std::sync::Arc;
use std::sync::mpsc::Sender as StdSender;

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::dream_to_etf;
use dreamvm_node_substrate::{DreamSubstrateTx, HostOp, HostOpSender, SubstrateQuery};
use dreamvm_process::{PendingMessage, PendingMessageTracker, PidGenerator, SpawnOpts};
use dreamvm_rust_process::spawn_rust_process;
use dreamvm_sched::Scheduler;
use dreamvm_term::Term as DreamTerm;
use erly_etf::Term as EtfTerm;
use erly_global_host_core::GlobalHost;
use erly_node_substrate::{GenCallEnvelope, NodeSubstrate};
use erly_symbols::{Atom, Pid as ErlPid};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::SubstrateWiring;

/// The OTP name the local `global` registry host registers under.
const GLOBAL_NAME_SERVER: &[u8] = b"global_name_server";

/// The `RustProcess` that supervises the `global_name_server` drive task.
///
/// Its `ProcessTable` pid is the identity `global_name_server` resolves to, so
/// inbound `'$gen_call'` envelopes land in this process's mailbox; its
/// `RustProcess` implementation forwards each message to the Tokio task. Its
/// lifecycle owns the task's: on exit, `Drop` closes the inbound
/// channel and the drive loop ends.
///
/// Built in two steps -- [`Self::new`] (before `spawn_rust_process`, to obtain
/// the supervisor pid) then [`Self::start`] (after, to register the name and
/// launch the drive task). See the module doc on construction order.
pub struct SupervisedGlobalHost {
    /// The inbound bridge to the drive task: each mailbox message (a
    /// `'$gen_call'` envelope, as a DREAM term) is forwarded here.
    inbound_tx: UnboundedSender<PendingMessage<dreamvm_term::OffHeapTerm>>,
    pending: PendingMessageTracker,
}

/// The receiver half of the inbound bridge, returned by
/// [`SupervisedGlobalHost::new`] and consumed by [`SupervisedGlobalHost::start`].
pub struct GlobalHostInbound {
    rx: UnboundedReceiver<PendingMessage<dreamvm_term::OffHeapTerm>>,
}

impl SupervisedGlobalHost {
    /// Build the inbound bridge and return the supervisor `RustProcess` plus the
    /// inbound receiver.
    ///
    /// No tokio task runs yet: the supervisor pid is not known until
    /// `spawn_rust_process` registers the returned `RustProcess`. Call
    /// [`Self::start`] with that pid + the returned [`GlobalHostInbound`] to
    /// launch the drive task.
    #[must_use]
    pub fn new() -> (Self, GlobalHostInbound) {
        let (inbound_tx, rx) = unbounded_channel();
        (
            Self {
                inbound_tx,
                pending: PendingMessageTracker::new(),
            },
            GlobalHostInbound { rx },
        )
    }

    /// Register `global_name_server -> supervisor_pid` and launch the drive task.
    ///
    /// `supervisor_pid` is the pid `spawn_rust_process` registered the
    /// `RustProcess` under -- the one with the driven mailbox, so the name binds
    /// where inbound envelopes actually land (the mint-then-Register window, as
    /// in the code / file / io hosts). `inbound` is the receiver half from
    /// [`Self::new`].
    ///
    /// `wiring` bundles the scheduler-side inputs. **The global host requires
    /// `wiring.query_tx = Some(sched.substrate_query_sender())`**: its
    /// `DreamSubstrateTx` is built with `with_query` so the registry's liveness
    /// gate reads the authoritative table. If `query_tx` is `None`, the host
    /// falls back to the snapshot path (correct for a single-incarnation node
    /// where the host's own-name view suffices, but it loses the
    /// dead-pid-frees-the-name `where/1` semantics) -- callers wiring the global
    /// host SHOULD pass the query sender.
    pub fn start(
        supervisor_pid: ErlPid,
        inbound: GlobalHostInbound,
        wiring: SubstrateWiring,
        runtime: &Handle,
    ) {
        let SubstrateWiring {
            host_op_tx,
            pid_gen,
            atom_table,
            query_tx,
        } = wiring;

        // Bind global_name_server -> the supervisor's (real, mailbox-backed) pid
        // FIRST, so it wins the registration race against any host-side
        // self-registration. A closed channel here means the scheduler is
        // already gone; the host is then inert, the correct degraded behaviour.
        let name = Atom::from_utf8(GLOBAL_NAME_SERVER).expect("static atom 'global_name_server'");
        let _ = host_op_tx.send(HostOp::Register {
            name,
            pid: supervisor_pid.clone(),
        });

        // P2 exit-to-peers: the supervisor pid was minted before this task
        // starts, so the watcher can exit it abnormally on a panic.
        let exit_route = Some(crate::supervise::HostExitRoute {
            pid: supervisor_pid,
            host_op_tx: host_op_tx.clone(),
        });
        crate::supervise::spawn_supervised(
            runtime,
            "global_name_server",
            exit_route,
            drive(inbound.rx, host_op_tx, query_tx, pid_gen, atom_table),
        );
    }
}

impl Drop for SupervisedGlobalHost {
    /// On process exit, drop the inbound sender so the drive task's
    /// `recv().await` returns `None` and the loop ends -- tying the host task's
    /// lifetime to this process (exactly as the code / file / io hosts).
    fn drop(&mut self) {
        // Dropping `inbound_tx` is the signal; the struct holds the only sender,
        // so this closes the channel.
    }
}

impl dreamvm_rust_process::RustProcess for SupervisedGlobalHost {
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        Some(self.pending.clone())
    }

    /// Forward an inbound `'$gen_call'` envelope to the drive task.
    ///
    /// We do NOT decode here: decoding + the etf conversion + the registry op
    /// belong on the tokio task, next to the host, so the scheduler thread does
    /// the least work. A send failure means the drive task already ended (the
    /// host is shutting down), so the message is dropped -- BEAM-faithful
    /// (`gen_server:call` to a dead server fires the caller's monitor `noproc`).
    /// Returns no inline replies: the reply path is the `HostOp` channel.
    fn handle_message(&mut self, msg: DreamTerm) -> Vec<DreamTerm> {
        let _ = self
            .inbound_tx
            .send(self.pending.track(dreamvm_term::OffHeapTerm::detach(&msg)));
        Vec::new()
    }
}

/// Install the `global_name_server` local-registry host (K-C C-4) and return
/// the supervisor pid.
///
/// Wires the query hatch (`sched.substrate_query_sender()`) so the global
/// host's liveness gate (`where/1` dead-pid check) reads the authoritative
/// `ProcessTable`. The host is additive: it registers the name and runs the
/// registry protocol, but does NOT interfere with existing `global` usage that
/// happens to be running through OTP's own gen_server.
///
/// Follows the same 4-step pattern as the other host installers.
///
/// # Errors
///
/// Returns a process-limit error when the VM has no slot for the host.
pub fn install_global_host(
    sched: &mut Scheduler,
    runtime: &Handle,
) -> Result<ErlPid, dreamvm_process::SpawnLimitError> {
    let (supervised, inbound) = SupervisedGlobalHost::new();
    let (supervisor_pid, host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut())?;

    SupervisedGlobalHost::start(
        supervisor_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            // The global host requires the authoritative-read query hatch so
            // its dead-pid-frees-the-name `where/1` semantics work correctly.
            query_tx: Some(sched.substrate_query_sender()),
        },
        runtime,
    );

    sched.install_rust_host(Box::new(host), "global");
    Ok(supervisor_pid)
}

/// A decoded `global_name_server` registry request (the subset of OTP's
/// `global` `handle_call` protocol the local-node host serves).
///
/// OTP source: `global.erl:1058-1110` (the `handle_call` clauses). The
/// cluster-protocol clauses (`{registrar, Fun}`, `get_known`, `sync`,
/// high-level-trace, ...) are not decoded here -- see the module doc's
/// "deferred" note.
enum GlobalRequest {
    /// `{register, Name, Pid}` (or the OTP `{register, Name, Pid, Method}` form,
    /// whose `Method` resolver is the local-node-irrelevant cluster-collision
    /// callback -- ignored here). Reply: `yes` on success, `no` on conflict.
    Register { name: EtfTerm, pid: ErlPid },
    /// `{unregister, Name}`. Reply: `ok` (idempotent).
    Unregister { name: EtfTerm },
    /// `{whereis_name, Name}` -- DREAM's gen_call form of OTP's ETS-direct
    /// `global:whereis_name/1`. Reply: the pid, or `undefined`.
    WhereisName { name: EtfTerm },
    /// `{send, Name, Msg}` -- the `global:send/2` route-to-registered-name op.
    /// Reply: the pid the message was routed to, or `undefined` if the name has
    /// no live registered pid (the caller's `global:send/2` then exits
    /// `{badarg, {Name, Msg}}`, matching OTP).
    Send { name: EtfTerm, msg: EtfTerm },
}

impl GlobalRequest {
    /// Decode a `'$gen_call'` request payload into a [`GlobalRequest`].
    ///
    /// Returns `None` for any shape this local host does not serve (the
    /// cluster-protocol calls + malformed terms) -- the drive task replies
    /// `{error, not_supported}` so the caller's `gen_server:call` resolves
    /// rather than hanging, and the unsupported surface stays visible (never a
    /// silent drop).
    fn decode(request: &EtfTerm) -> Option<Self> {
        let EtfTerm::Tuple(elems) = request else {
            return None;
        };
        let EtfTerm::Atom(tag) = elems.first()? else {
            return None;
        };
        match (tag.as_str(), elems.len()) {
            // {register, Name, Pid} | {register, Name, Pid, Method}
            ("register", 3) | ("register", 4) => {
                let EtfTerm::Pid(pid) = &elems[2] else {
                    return None;
                };
                Some(GlobalRequest::Register {
                    name: elems[1].clone(),
                    pid: pid.clone(),
                })
            }
            ("unregister", 2) => Some(GlobalRequest::Unregister {
                name: elems[1].clone(),
            }),
            ("whereis_name", 2) => Some(GlobalRequest::WhereisName {
                name: elems[1].clone(),
            }),
            ("send", 3) => Some(GlobalRequest::Send {
                name: elems[1].clone(),
                msg: elems[2].clone(),
            }),
            _ => None,
        }
    }
}

/// The tokio drive loop: owns the erly `GlobalHost` registry + the query-wired
/// `DreamSubstrateTx`, services each inbound `'$gen_call'` envelope, and replies
/// via the substrate.
///
/// Runs until the inbound channel closes (the supervisor dropped its sender on
/// exit). Unlike the file / code / io hosts, the global core is a plain struct
/// (`GlobalHost::new()`), so there is no `with_substrate` self-registration --
/// the supervisor's `HostOp::Register` (in `start`) is the sole name binding.
async fn drive(
    mut inbound_rx: UnboundedReceiver<PendingMessage<dreamvm_term::OffHeapTerm>>,
    host_op_tx: HostOpSender,
    query_tx: Option<StdSender<SubstrateQuery>>,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
) {
    // Build the Tx with the authoritative-read hatch when wired (the global host
    // needs it); fall back to push-only if the caller passed no query sender.
    let mut tx = match query_tx {
        Some(query_tx) => {
            DreamSubstrateTx::with_query(host_op_tx, query_tx, pid_gen, Arc::clone(&atom_table))
        }
        None => DreamSubstrateTx::new(host_op_tx, pid_gen, Arc::clone(&atom_table)),
    };
    let mut host = GlobalHost::new();

    while let Some(dream_term) = inbound_rx.recv().await {
        let dream_term = dream_term.into_inner();
        // Convert the DREAM mailbox term to erly's etf::Term, then decode the
        // '$gen_call' envelope. A term that does not convert, or is not a
        // gen_call shape, is dropped (a non-call info message gets no reply).
        let Ok(etf_term) = dream_to_etf(dream_term.as_term(), &atom_table) else {
            continue;
        };
        let Some(envelope) = GenCallEnvelope::try_from_term(&etf_term) else {
            continue;
        };

        let reply = serve(&mut host, &mut tx, &envelope);
        // reply_gen_call -> HostOp::Reply, which C2 delivers into the caller's
        // mailbox + unparks it. An Err is only a closed HostOp channel (scheduler
        // gone); the next recv() then also ends the loop, so continue.
        let _ = tx.reply_gen_call(&envelope, reply);
    }
}

/// Dispatch a decoded registry request to the erly `GlobalHost` core and build
/// the OTP wire reply term.
///
/// Split out of [`drive`] so the request -> core-method -> reply mapping reads
/// as a flat match. Every core call passes `tx` (the query-wired substrate) so
/// the registry's `where/1` liveness gate + local/remote routing read the
/// authoritative table.
fn serve(host: &mut GlobalHost, tx: &mut DreamSubstrateTx, envelope: &GenCallEnvelope) -> EtfTerm {
    let Some(req) = GlobalRequest::decode(&envelope.request) else {
        // Unsupported (cluster-protocol or malformed): reply loud, never hang.
        return EtfTerm::Tuple(vec![atom("error"), atom("not_supported")]);
    };
    match req {
        GlobalRequest::Register { name, pid } => match host.register_name(name, pid, tx) {
            Ok(()) => atom("yes"),
            // OTP `register_name` returns `no` when the name (or pid, under the
            // default `global_multi_name_action = error`) is already taken.
            Err(_) => atom("no"),
        },
        GlobalRequest::Unregister { name } => {
            host.unregister_name(&name);
            atom("ok")
        }
        GlobalRequest::WhereisName { name } => match host.whereis_name(tx, &name) {
            Some(pid) => EtfTerm::Pid(pid),
            None => atom("undefined"),
        },
        GlobalRequest::Send { name, msg } => match host.send(tx, &name, msg) {
            // OTP `global:send/2` returns the registered pid on success. The
            // message itself was routed by the core via `substrate.send`.
            Ok(()) => match host.whereis_name(tx, &name) {
                Some(pid) => EtfTerm::Pid(pid),
                None => atom("undefined"),
            },
            // Name has no live registered pid: OTP `send/2` exits
            // `{badarg, {Name, Msg}}`; the gen_call form returns `undefined` so
            // the caller can decide (matching `whereis_name` returning
            // undefined).
            Err(_) => atom("undefined"),
        },
    }
}

/// Build an `erly_etf::Term` atom from a static ASCII name (reply tags).
fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("static reply atom is valid"))
}
