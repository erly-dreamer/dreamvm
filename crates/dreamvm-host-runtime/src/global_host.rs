//! VM-local host for the registered `global_name_server` process.
//!
//! [`SupervisedGlobalHost`] forwards gen-server requests to a Tokio drive task
//! backed by [`erly_global_host_core::GlobalHost`]. It serves local registration,
//! unregistration, lookup, and send operations through
//! [`DreamSubstrateTx`]. The erly host owns protocol state; DREAM owns the
//! process identity, mailbox, and routing effects.
//!
//! # Authoritative process queries
//!
//! OTP treats a name whose owner has died as available. The host therefore
//! cannot rely only on its registry snapshot. Its substrate uses a query channel
//! to ask the scheduler's live process authority about liveness and registered
//! names. The Tokio task may wait for that reply without blocking the scheduler
//! thread that answers it.
//!
//! This is a local-node registry host. OTP's cluster-wide lock, synchronization,
//! conflict-resolution, and tracing protocols require shared cluster state and
//! are not represented by [`GlobalHost`]. Unsupported requests receive an
//! explicit protocol error rather than mutating incomplete state. Dropping the
//! registered host closes its inbound channel and ends the drive task.

use std::sync::Arc;
use std::sync::mpsc::Sender as StdSender;

use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_etf::dream_to_etf;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_etf::owned_to_etf;
use dreamvm_node_substrate::{DreamSubstrateTx, HostMailbox, HostOp, HostOpSender, SubstrateQuery};
use dreamvm_process::{PendingMessage, PendingMessageTracker, PidGenerator, SpawnOpts};
use dreamvm_sched::{RootRustHostConfig, Scheduler};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
use dreamvm_term::Pid as DreamPid;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{OffHeapTerm, Term as DreamTerm};
use erly_etf::Term as EtfTerm;
use erly_global_host_core::GlobalHost;
use erly_node_substrate::{GenCallEnvelope, NodeSubstrate, SubstrateEvent, try_from_down_object};
use erly_symbols::{Atom, Pid as ErlPid};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::SubstrateWiring;

/// The OTP name the local `global` registry host registers under.
const GLOBAL_NAME_SERVER: &[u8] = b"global_name_server";

/// The `RustProcess` that supervises the `global_name_server` drive task.
///
/// Its resident pid is the identity `global_name_server` resolves to, so
/// inbound `'$gen_call'` envelopes land in this process's mailbox; its
/// `RustProcess` implementation forwards each message to the Tokio task. Its
/// lifecycle owns the task's: on exit, `Drop` closes the inbound
/// channel and the drive loop ends.
///
/// Built in two steps: [`Self::new`] returns the host and bridge, then
/// [`Self::start`] receives the pid assigned by typed scheduler admission and
/// launches the drive task.
pub struct SupervisedGlobalHost {
    /// The inbound bridge to the drive task: each mailbox message (a
    /// `'$gen_call'` envelope, as a DREAM term) is forwarded here.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    inbound_tx: UnboundedSender<PendingMessage<OffHeapTerm>>,
    /// The selected inbound bridge retains the exact mailbox owner until the
    /// drive task consumes it for ETF conversion.
    #[cfg(feature = "term-heap-kernel-migration")]
    inbound_tx: UnboundedSender<PendingMessage<OwnedTerm>>,
    pending: PendingMessageTracker,
}

/// The receiver half of the inbound bridge, returned by
/// [`SupervisedGlobalHost::new`] and consumed by [`SupervisedGlobalHost::start`].
pub struct GlobalHostInbound {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    rx: UnboundedReceiver<PendingMessage<OffHeapTerm>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    rx: UnboundedReceiver<PendingMessage<OwnedTerm>>,
}

impl SupervisedGlobalHost {
    /// Build the inbound bridge and return the supervisor `RustProcess` plus the
    /// inbound receiver.
    ///
    /// No tokio task runs yet: the supervisor pid is not known until typed
    /// scheduler admission publishes the returned `RustProcess`. Call
    /// [`Self::start`] with that pid and the returned [`GlobalHostInbound`] to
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
    /// `supervisor_pid` is the pid assigned by scheduler admission, which is
    /// the process whose mailbox receives inbound envelopes. `inbound` is the
    /// receiver half from [`Self::new`].
    ///
    /// `wiring` bundles the scheduler-side inputs. The global host requires
    /// `wiring.query_tx = Some(sched.substrate_query_sender())`: its
    /// `DreamSubstrateTx` is built with `with_query` so the registry's liveness
    /// gate reads the authoritative table. If `query_tx` is `None`, the host
    /// falls back to the snapshot path (correct for a single-incarnation node
    /// where the host's own-name view suffices, but it loses the
    /// dead-pid-frees-the-name `where/1` semantics). Production callers should
    /// pass the query sender.
    ///
    /// # Panics
    ///
    /// Panics if the literal `global_name_server` byte string fails
    /// `Atom::from_utf8` (invalid UTF-8 or over the 255-character OTP atom
    /// cap). Neither holds for this compiled-in literal, so the panic is
    /// unreachable in practice.
    pub fn start(
        supervisor_pid: DreamPid,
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

        // Bind global_name_server to the real mailbox-backed pid before the
        // drive task performs its internal setup. A closed channel means the scheduler is
        // already gone; the host is then inert, the correct degraded behaviour.
        let name = Atom::from_utf8(GLOBAL_NAME_SERVER).expect("static atom 'global_name_server'");
        let _ = host_op_tx.send(HostOp::Register {
            name,
            pid: supervisor_pid.clone(),
        });

        let drive_pid = supervisor_pid.clone();
        // The pid exists before the task starts, so the watcher can exit it
        // abnormally if the task panics.
        let exit_route = Some(crate::supervise::HostExitRoute::terminal_producer(
            supervisor_pid,
            host_op_tx.clone(),
        ));
        crate::supervise::spawn_supervised(
            runtime,
            "global_name_server",
            exit_route,
            drive(
                inbound.rx, host_op_tx, query_tx, pid_gen, atom_table, drive_pid,
            ),
        );
    }
}

impl Drop for SupervisedGlobalHost {
    /// Dropping the process-side sender ends the drive task.
    fn drop(&mut self) {
        // Dropping `inbound_tx` is the signal; the struct holds the only sender,
        // so this closes the channel.
    }
}

impl dreamvm_rust_process::RustProcess for SupervisedGlobalHost {
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        Some(self.pending.clone())
    }

    /// Forward an inbound mailbox term to the drive task.
    ///
    /// Both shapes the registry serves arrive here: a `'$gen_call'` envelope
    /// and a `{'DOWN', ...}` from a registration monitor.
    ///
    /// Decoding, ETF conversion, and registry work stay on the Tokio task so the
    /// scheduler does minimal work. A send failure means the drive task has
    /// ended, so the message is dropped. Replies return through the
    /// host-operation channel.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_message(&mut self, msg: DreamTerm) -> Vec<DreamTerm> {
        let _ = self
            .inbound_tx
            .send(self.pending.track(OffHeapTerm::detach(&msg)));
        Vec::new()
    }

    /// Move one selected mailbox owner to the drive task without rebuilding a
    /// raw process term or retaining a resident heap borrow across the channel.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn handle_message_owned(&mut self, msg: OwnedTerm) -> Vec<OwnedTerm> {
        let _ = self.inbound_tx.send(self.pending.track(msg));
        Vec::new()
    }
}

/// Install the local `global_name_server` registry and return its supervisor
/// pid.
///
/// Wires the query hatch (`sched.substrate_query_sender()`) so the global
/// host's liveness gate (`where/1` dead-pid check) reads the authoritative
/// live process authority. The host is additive: it registers the name and runs the
/// registry protocol, but does not interfere with existing `global` usage that
/// happens to be running through OTP's own gen_server.
///
/// Follows the same 4-step pattern as the other host installers.
///
/// # Errors
///
/// Returns a process-admission-capacity error when the VM cannot seat the host.
pub fn install_global_host(
    sched: &mut Scheduler,
    runtime: &Handle,
) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
    let (supervised, inbound) = SupervisedGlobalHost::new();
    let supervisor_pid = sched
        .admit_root_rust_host(
            supervised,
            RootRustHostConfig::new(SpawnOpts::default(), "global"),
        )
        .map_err(crate::unnamed_root_host_error)?;

    crate::finish_root_host_start(sched, &supervisor_pid, |sched| {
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
    });

    Ok(supervisor_pid)
}

/// A decoded `global_name_server` registry request (the subset of OTP's
/// `global` `handle_call` protocol the local-node host serves).
///
/// OTP source: the `global` module's `handle_call` clauses. The
/// cluster-protocol clauses (`{registrar, Fun}`, `get_known`, `sync`,
/// high-level-trace, ...) are not decoded here; see the module doc's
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
/// exit). The core is built with `GlobalHost::with_pid`, binding its identity
/// to the supervisor's real resident pid rather than letting
/// `with_substrate` mint one: `DreamSubstrateTx::spawn_local` only mints a pid
/// and emits no `HostOp`, so a substrate-created host would monitor from an
/// identity with no mailbox and never see a `DOWN`. `with_pid` registers no
/// name, so the supervisor's `HostOp::Register` (in `start`) remains the sole
/// name binding.
///
/// Two inbound shapes are served: a `'$gen_call'` envelope (a registry
/// request) and a `{'DOWN', Ref, process, Object, Reason}` signal from a
/// monitor the core took at registration, which
/// [`GlobalHost::handle_event`] turns into the deletion of the registration
/// whose holder died. Anything else is dropped.
async fn drive(
    #[cfg(not(feature = "term-heap-kernel-migration"))] mut inbound_rx: UnboundedReceiver<
        PendingMessage<OffHeapTerm>,
    >,
    #[cfg(feature = "term-heap-kernel-migration")] mut inbound_rx: UnboundedReceiver<
        PendingMessage<OwnedTerm>,
    >,
    host_op_tx: HostOpSender,
    query_tx: Option<StdSender<SubstrateQuery>>,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    supervisor_pid: DreamPid,
) {
    // Build the Tx with the authoritative-read hatch when wired (the global host
    // needs it); fall back to push-only if the caller passed no query sender.
    let mut tx = match query_tx {
        Some(query_tx) => DreamSubstrateTx::with_query_and_self_pid(
            host_op_tx,
            query_tx,
            pid_gen,
            Arc::clone(&atom_table),
            supervisor_pid.clone(),
        ),
        None => DreamSubstrateTx::with_self_pid(
            host_op_tx,
            pid_gen,
            Arc::clone(&atom_table),
            supervisor_pid.clone(),
        ),
    };
    // Bind the host's identity to the supervisor's real, mailbox-backed pid so
    // the monitors it takes on registered pids deliver their DOWN somewhere
    // this loop can read. `HostMailbox` is the substrate's placeholder mailbox
    // token: DREAM's real mailbox is scheduler-owned resident state, drained
    // through `inbound_rx` below rather than through `host.mailbox()`.
    let mut host =
        GlobalHost::<HostMailbox>::with_pid(supervisor_pid.to_erly(), HostMailbox::resident());

    while let Some(dream_term) = inbound_rx.recv().await {
        let dream_term = dream_term.into_inner();
        // Convert the DREAM mailbox term to erly's etf::Term, then decode the
        // '$gen_call' envelope. A term that does not convert is dropped.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let Ok(etf_term) = dream_to_etf(dream_term.as_term()) else {
            continue;
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        let Ok(etf_term) = owned_to_etf(dream_term) else {
            continue;
        };
        let Some(envelope) = GenCallEnvelope::try_from_term(&etf_term) else {
            // Not a call. A DOWN from a registration monitor frees the name its
            // dead holder still occupies (OTP `global`'s `del_name/2`); any
            // other info message gets no reply and is dropped.
            if let Some(event) = decode_monitor_down(&etf_term) {
                host.handle_event(event);
            }
            continue;
        };

        let reply = serve(&mut host, &mut tx, &envelope);
        // reply_gen_call queues a HostOp::Reply, which the scheduler delivers
        // into the caller's mailbox and uses to wake it. An error is only a closed channel (scheduler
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
fn serve(
    host: &mut GlobalHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    envelope: &GenCallEnvelope,
) -> EtfTerm {
    let Some(req) = GlobalRequest::decode(&envelope.request) else {
        // Unsupported (cluster-protocol or malformed): reply loud, never hang.
        return EtfTerm::Tuple(vec![atom("error"), atom("not_supported")]);
    };
    match req {
        GlobalRequest::Register { name, pid } => match host.register_name(tx, name, pid) {
            Ok(()) => atom("yes"),
            // OTP `register_name` returns `no` when the name (or pid, under the
            // default `global_multi_name_action = error`) is already taken.
            Err(_) => atom("no"),
        },
        GlobalRequest::Unregister { name } => {
            host.unregister_name(tx, &name);
            atom("ok")
        }
        GlobalRequest::WhereisName { name } => match host.whereis_name(tx, &name) {
            Some(pid) => EtfTerm::Pid(pid),
            None => atom("undefined"),
        },
        GlobalRequest::Send { name, msg } => match host.send(tx, &name, msg) {
            // OTP `global:send/2` returns the pid it delivered to. The core
            // hands that pid back, so there is no second `whereis_name` here:
            // re-resolving after the send opened a window in which the name
            // could be unregistered, or its holder die, leaving us answering
            // `undefined` for a message that was in fact delivered. OTP's
            // `send/2` never does that -- it returns a pid or exits.
            Ok(pid) => EtfTerm::Pid(pid),
            // Name has no live registered pid: OTP `send/2` exits
            // `{badarg, {Name, Msg}}`; the gen_call form returns `undefined` so
            // the caller can decide (matching `whereis_name` returning
            // undefined).
            Err(_) => atom("undefined"),
        },
    }
}

/// Decode a `{'DOWN', Ref, process, Object, Reason}` mailbox term into the
/// [`SubstrateEvent::MonitorDown`] the registry core dispatches on.
///
/// The registry takes one monitor per registration, so a DOWN reaching this
/// host names the registration to delete. `Ref` is the key `handle_event`
/// looks up; `Object` and `Reason` are carried for completeness. Returns
/// `None` for any other term, which the caller drops.
///
/// The same shape the supervisor host decodes in `decode_supervisor_event`;
/// this host consumes only the DOWN arm (it traps no exits), so it does not
/// share that decoder.
fn decode_monitor_down(etf: &EtfTerm) -> Option<SubstrateEvent> {
    let EtfTerm::Tuple(els) = etf else {
        return None;
    };
    if els.len() != 5 {
        return None;
    }
    let EtfTerm::Atom(tag) = els.first()? else {
        return None;
    };
    if tag.as_str() != "DOWN" {
        return None;
    }
    let EtfTerm::Reference(ref_) = &els[1] else {
        return None;
    };
    Some(SubstrateEvent::MonitorDown {
        ref_: ref_.clone(),
        target: try_from_down_object(&els[3])?,
        reason: els[4].clone(),
    })
}

/// Build an `erly_etf::Term` atom from a static ASCII name (reply tags).
fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("static reply atom is valid"))
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use std::sync::Mutex;

    use dreamvm_bif_erlang::BifTable;
    use dreamvm_process::ExitReason;
    use dreamvm_rust_process::RustProcess;
    use dreamvm_sched::Scheduler;

    use super::*;

    /// Stands in for [`SupervisedGlobalHost`] with the tokio hop removed: it
    /// keeps every term the scheduler delivers instead of forwarding it to a
    /// drive task, so the test can feed the same terms to the registry itself.
    struct RecordingHost {
        received: Arc<Mutex<Vec<dreamvm_term::OffHeapTerm>>>,
    }

    impl RustProcess for RecordingHost {
        fn handle_message(&mut self, msg: DreamTerm) -> Vec<DreamTerm> {
            // Detached exactly as the real host detaches before handing a term
            // to its drive task: `DreamTerm` is scheduler-local and `!Send`.
            self.received
                .lock()
                .expect("recording host mutex")
                .push(dreamvm_term::OffHeapTerm::detach(&msg));
            Vec::new()
        }
    }

    /// A registration whose holder dies is deleted, not leaked.
    ///
    /// The registry monitors every pid it registers; the drive loop turns the
    /// resulting `{'DOWN', ...}` back into `GlobalHost::handle_event`, which
    /// removes the entry (OTP `global`'s `del_name/2`). Without that route the
    /// host still answers `whereis_name` correctly -- the `where/1` liveness
    /// gate filters dead holders on the read path -- but `registered_names()`
    /// keeps reporting them and the map grows for the node's lifetime.
    ///
    /// Everything here is real: a real `Scheduler` and resident store, the
    /// real `DreamSubstrateTx`, the real erly `GlobalHost`, and the `DOWN`
    /// term the scheduler itself produced when the holder exited. That the
    /// term arrives at all is half the proof: it is delivered because the
    /// registry monitors from the host's real, mailbox-backed pid, which is
    /// what `GlobalHost::with_pid` binds. Only the drive task's channel hop is
    /// elided, and that is a plain forward.
    #[test]
    fn monitor_down_deletes_the_registration_its_holder_held() {
        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());

        // The host's identity: a real process the scheduler folds signals into,
        // exactly as `install_global_host` installs the supervisor. A pid
        // minted by the substrate's `spawn_local` instead would have no
        // resident seat, so the monitor below would have nowhere to
        // deliver its DOWN.
        let received = Arc::new(Mutex::new(Vec::new()));
        let host_pid = sched
            .admit_root_rust_host(
                RecordingHost {
                    received: Arc::clone(&received),
                },
                RootRustHostConfig::new(SpawnOpts::default(), "global"),
            )
            .expect("test process capacity");

        let svc_pid = sched.test_admit_resident(SpawnOpts::default());

        // No query hatch: this test never asks the scheduler about liveness, and
        // the push-only substrate answers `is_process_alive` without the
        // blocking round-trip a single-threaded test cannot answer.
        let mut tx = DreamSubstrateTx::with_self_pid(
            sched.host_op_sender(),
            sched.arc_pid_gen(),
            sched.arc_atom_table(),
            host_pid.clone(),
        );
        let mut host =
            GlobalHost::<HostMailbox>::with_pid(host_pid.to_erly(), HostMailbox::resident());

        let name = atom("my_service");
        host.register_name(&mut tx, name.clone(), svc_pid.to_erly())
            .expect("registering a fresh name to a live pid succeeds");
        assert_eq!(host.registered_count(), 1, "the name is registered");

        // Apply the queued HostOp::Monitor against the real table.
        for _ in 0..8 {
            let _ = sched.run_one();
        }

        sched.terminate_process(&svc_pid, ExitReason::Normal);

        // Run until the holder's exit has been folded into a DOWN and handed
        // to the host process.
        let mut delivered = Vec::new();
        for _ in 0..200 {
            let _ = sched.run_one();
            delivered = std::mem::take(&mut *received.lock().expect("recording host mutex"));
            if !delivered.is_empty() {
                break;
            }
        }
        assert!(
            !delivered.is_empty(),
            "the holder's exit must deliver a DOWN to the host process"
        );

        let mut events = 0;
        for msg in &delivered {
            let etf = dream_to_etf(msg.as_term()).expect("a delivered term converts to ETF");
            if let Some(event) = decode_monitor_down(&etf) {
                host.handle_event(event);
                events += 1;
            }
        }
        assert_eq!(events, 1, "exactly one DOWN names the registration");

        assert_eq!(
            host.registered_count(),
            0,
            "the DOWN deletes the dead holder's registration"
        );
        assert!(
            host.registered_names().is_empty(),
            "no name survives its holder"
        );
    }

    /// Terms this host does not act on are rejected, so the drive loop drops
    /// them rather than mistaking one for a registry signal.
    #[test]
    fn decode_monitor_down_rejects_other_shapes() {
        assert!(decode_monitor_down(&atom("hello")).is_none());
        assert!(
            decode_monitor_down(&EtfTerm::Tuple(vec![
                atom("EXIT"),
                atom("from"),
                atom("normal"),
            ]))
            .is_none(),
            "an EXIT is a supervisor signal, not a registry one"
        );
        assert!(
            decode_monitor_down(&EtfTerm::Tuple(vec![
                atom("DOWN"),
                atom("not_a_ref"),
                atom("process"),
                atom("object"),
                atom("normal"),
            ]))
            .is_none(),
            "a DOWN whose tag is not a reference names no registration"
        );
    }
}
