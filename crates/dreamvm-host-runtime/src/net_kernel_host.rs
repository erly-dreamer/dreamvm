//! VM-local host for the registered `net_kernel` process.
//!
//! DREAM owns distribution transport, EPMD, and handshakes outside this host.
//! This module provides the gen-server process that OTP code expects to find at
//! the name `net_kernel`. It answers node identity and tick-time queries,
//! manages substrate-side node monitors, and forwards connection requests to
//! the VM's distribution driver.
//!
//! # Node events
//!
//! The scheduler delivers ordinary `monitor_nodes` notifications directly to
//! BEAM subscribers, matching OTP's emulator path. It also forwards each node
//! event to this process as an internal sentinel. The drive task converts that
//! sentinel to [`SubstrateEvent::NodeUp`] or [`SubstrateEvent::NodeDown`],
//! updates its live-node view, and notifies subscribers registered through the
//! substrate host.
//!
//! # Requests and lifecycle
//!
//! [`SupervisedNetKernelHost`] owns the BEAM-visible pid and forwards mailbox
//! messages to a Tokio drive task. The task decodes `'$gen_call'` requests,
//! replies through [`DreamSubstrateTx`], and exits when the process-side channel
//! closes.
//!
//! The host supports the read-only `nodename`, `get_state`, `ticktime`,
//! `get_net_ticktime`, and `longnames` requests. A `connect` request completes
//! asynchronously after the distribution driver attempts the connection.
//! `passive_cnct` likewise waits for the existing connection owner and returns
//! its boolean decision. The supported runtime has no barred-connection state
//! or `dist_auto_connect=once` policy. OTP uses the same connect decision for
//! an unbarred peer; a barred peer's inbound-only wait needs that policy owner.
//! `new_ticktime` likewise queues an OTP-compatible fleet transition and
//! replies only after the distribution owner admits it. Other
//! connection-control requests receive `{error, not_supported}` instead of
//! hanging or reporting success for work DREAM did not perform. The
//! `monitor_nodes/2` info-list form remains on the scheduler's
//! emulator-compatible path.

use std::collections::BTreeSet;
use std::sync::Arc;

use dreamvm_etf::owned_to_etf;
use dreamvm_node_substrate::{
    DreamSubstrateTx, HostOp, HostOpSender, NODEDOWN_FORWARD_SENTINEL, NODEUP_FORWARD_SENTINEL,
};
use dreamvm_process::{PendingMessage, PendingMessageTracker, PidGenerator, SpawnOpts};
use dreamvm_resources::connect_queue::{ConnectReq, ConnectState};
use dreamvm_sched::{RootRustHostConfig, Scheduler};

use dreamvm_term::OwnedTerm;
use dreamvm_term::Pid as DreamPid;

use erly_etf::Term as EtfTerm;
use erly_node_substrate::{GenCallEnvelope, NodeSubstrate, SendTarget, SubstrateEvent};
use erly_symbols::{Atom, NodeName, Pid as ErlPid};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::SubstrateWiring;
use dreamvm_resources::net_ticktime::{NetTicktimeReply, NetTicktimeSnapshot, NetTicktimeState};

/// The OTP name the net_kernel host registers under.
const NET_KERNEL: &[u8] = b"net_kernel";

/// The `RustProcess` that supervises the `net_kernel` host drive task.
///
/// Its resident pid is the identity `net_kernel` resolves to, so inbound
/// `'$gen_call'` envelopes and scheduler-forwarded node-event sentinels land
/// in this process's mailbox; its `RustProcess` implementation forwards each
/// message to the Tokio task. On exit, dropping the process-side sender closes
/// the inbound channel and ends the drive loop.
///
/// Construction has two steps: [`Self::new`] creates the bridge before the pid
/// exists, then [`Self::start`] registers that pid and launches the drive task.
pub struct SupervisedNetKernelHost {
    /// The selected bridge retains the exact mailbox owner until the drive
    /// task consumes it for ETF projection.
    inbound_tx: UnboundedSender<PendingMessage<OwnedTerm>>,
    pending: PendingMessageTracker,
}

/// The receiver half of the inbound bridge, returned by
/// [`SupervisedNetKernelHost::new`] and consumed by
/// [`SupervisedNetKernelHost::start`].
pub struct NetKernelHostInbound {
    rx: UnboundedReceiver<PendingMessage<OwnedTerm>>,
    connect_state: Arc<ConnectState>,
    lifecycle: NetKernelHostLifecycle,
}

pub use dreamvm_resources::net_kernel_lifecycle::NetKernelHostLifecycle;

impl SupervisedNetKernelHost {
    /// Build the inbound bridge and return the supervisor `RustProcess` plus the
    /// inbound receiver.
    ///
    /// No tokio task runs yet: the supervisor pid is not known until typed
    /// scheduler admission publishes the returned `RustProcess`. Call
    /// [`Self::start`] with that pid and the returned [`NetKernelHostInbound`] to
    /// launch the drive task. `connect_state` must come from the scheduler that
    /// will own the host; the inbound half carries it into the async task.
    #[must_use]
    pub fn new(connect_state: Arc<ConnectState>) -> (Self, NetKernelHostInbound) {
        let (inbound_tx, rx) = unbounded_channel();
        let lifecycle = NetKernelHostLifecycle::new();
        (
            Self {
                inbound_tx,
                pending: PendingMessageTracker::new(),
            },
            NetKernelHostInbound {
                rx,
                connect_state,
                lifecycle,
            },
        )
    }

    /// Register `net_kernel -> supervisor_pid` and launch the drive task.
    ///
    /// `supervisor_pid` is the pid assigned by scheduler admission, the one
    /// with the driven mailbox, so the name binds
    /// where inbound envelopes and forwarded node-event sentinels actually land.
    /// `inbound` is the receiver half from [`Self::new`].
    ///
    /// `wiring` bundles the scheduler-side inputs; the net_kernel host is
    /// push-only (it answers state queries from its own snapshot and node-event
    /// stream, never gating on an authoritative arbitrary-pid liveness read), so
    /// `wiring.query_tx` is unused.
    ///
    /// `node_name` is this node's name -- the reply to `nodename` / the `name`
    /// field of `get_state`. `net_ticktime_state` is the distribution owner's
    /// live query snapshot and mutation queue. `longnames` records whether this
    /// node uses long names (the `get_state` `name_domain` + the `longnames`
    /// reply). The per-VM connect state supplied to [`Self::new`] is captured by
    /// the async task.
    ///
    /// # Panics
    ///
    /// Panics if the literal `net_kernel` byte string fails `Atom::from_utf8`
    /// (invalid UTF-8 or over the 255-character OTP atom cap). Neither holds
    /// for this compiled-in literal, so the panic is unreachable in practice.
    ///
    /// Also panics if `inbound`'s [`NetKernelHostLifecycle`] is already
    /// stopping when this call admits the drive task. `inbound` is always the
    /// receiver half [`Self::new`] just returned, and nothing outside this
    /// module can reach that lifecycle's `stop` before `start` runs, so this
    /// is unreachable in practice too.
    pub fn start(
        supervisor_pid: DreamPid,
        inbound: NetKernelHostInbound,
        wiring: SubstrateWiring,
        node_name: Atom,
        net_ticktime_state: Arc<NetTicktimeState>,
        longnames: bool,
        runtime: &Handle,
    ) -> NetKernelHostLifecycle {
        let SubstrateWiring {
            host_op_tx,
            pid_gen,
            atom_table: _,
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
            origin: NetKernelStartOrigin::Static,
            node_name,
            net_ticktime: net_ticktime_state,
            longnames,
        };
        let drive_pid = supervisor_pid.clone();
        // P2 exit-to-peers: the supervisor pid was minted before this task
        // starts, so the watcher can exit it abnormally on a panic.
        let exit_route = Some(crate::supervise::HostExitRoute::terminal_producer(
            supervisor_pid,
            host_op_tx.clone(),
        ));
        let lifecycle = inbound.lifecycle;
        let task_guard = lifecycle
            .begin_task()
            .expect("a newly constructed net_kernel lifecycle accepts its drive task");
        let watcher = crate::supervise::spawn_supervised_tracked(
            runtime,
            "net_kernel",
            exit_route,
            drive(
                NetKernelHostInput::Static(inbound.rx),
                host_op_tx,
                pid_gen,
                drive_pid,
                config,
                inbound.connect_state,
                lifecycle.clone(),
            ),
        );
        runtime.spawn(async move {
            let _ = watcher.await;
            drop(task_guard);
        });
        lifecycle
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

    /// Move one selected mailbox owner into the drive task. Dropping the
    /// channel or stopping the lifecycle retires every pending owner exactly
    /// once through the channel and tracker drop paths.
    fn handle_message_owned(&mut self, msg: OwnedTerm) -> Vec<OwnedTerm> {
        let _ = self.inbound_tx.send(self.pending.track(msg));
        Vec::new()
    }
}

struct NetKernelMailboxCallerApply {
    mailbox: Arc<crate::process_tier::NativeMailbox>,
    host_effects: crate::RuntimeHostEffects,
    pid: DreamPid,
}

impl dreamvm_bif_erlang::lifecycle::NetKernelCallerApply for NetKernelMailboxCallerApply {
    fn apply_in_caller(
        &self,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        args: Vec<erly_etf::Term>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<erly_etf::Term, String>> + Send>>
    {
        let arity = args.len();
        let mailbox = Arc::clone(&self.mailbox);
        let host_effects = self.host_effects.clone();
        let pid = self.pid.clone();
        Box::pin(async move {
            let arguments = dreamvm_node_substrate::ProcessApplyArguments::Encoded {
                arity,
                source: dreamvm_nif::SelectedEncodeSource::from_owned(
                    dreamvm_node_substrate::EtfArgsEncode(args),
                ),
            };
            let result = mailbox
                .apply(
                    &host_effects,
                    &pid,
                    dreamvm_messaging::ProcessApplyTarget::Mfa { module, function },
                    arguments,
                    true,
                )
                .await;
            match result {
                Ok(term) => dreamvm_etf::owned_to_etf(term).map_err(|e| e.to_string()),
                Err(dreamvm_messaging::ProcessApplyError::Exception {
                    class,
                    reason,
                    stacktrace,
                }) => {
                    crate::process_tier::retire_native_home_value(stacktrace);
                    let reason_etf =
                        dreamvm_etf::owned_to_etf(reason).map_err(|e| e.to_string())?;
                    if class.as_str() == "throw" {
                        Ok(reason_etf)
                    } else {
                        Ok(erly_etf::Term::Tuple(vec![
                            erly_etf::Term::Atom(Atom::known("EXIT")),
                            reason_etf,
                        ]))
                    }
                }
                Err(dreamvm_messaging::ProcessApplyError::Unavailable) => {
                    Ok(erly_etf::Term::Tuple(vec![
                        erly_etf::Term::Atom(Atom::known("EXIT")),
                        erly_etf::Term::Atom(Atom::known("undef")),
                    ]))
                }
                Err(error) => {
                    let message = format!("{error:?}");
                    crate::process_tier::retire_native_home_value(error);
                    Err(message)
                }
            }
        })
    }
}

/// Original capabilities needed by the built-in distribution child factory.
/// No whole-VM Arc is retained by VM-owned factory storage.
#[derive(Clone)]
pub(crate) struct NetKernelChildFactory {
    start: Arc<dreamvm_bif_erlang::NetKernelStartQueue>,
    stop: Arc<dreamvm_bif_erlang::NetKernelStopQueue>,
    connect: Arc<ConnectState>,
    ticktime: Arc<NetTicktimeState>,
    sender: HostOpSender,
    origin: NetKernelStartOrigin,
}

impl NetKernelChildFactory {
    pub(crate) fn new(scheduler: &Scheduler) -> Self {
        let vm = scheduler.vm_registries();
        Self {
            start: Arc::clone(&vm.net_kernel_start_queue),
            stop: Arc::clone(&vm.net_kernel_stop_queue),
            connect: Arc::clone(&vm.connect_state),
            ticktime: Arc::clone(&vm.net_ticktime_state),
            sender: scheduler.host_op_sender(),
            origin: if scheduler.init_args().node_name_mode().is_some() {
                NetKernelStartOrigin::Static
            } else {
                NetKernelStartOrigin::Dynamic
            },
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original argument graph"
    )]
    pub(crate) fn prepare(
        &self,
        arguments: OwnedTerm,
        name: Atom,
        runtime: &Handle,
    ) -> Result<
        crate::gen_supervisor_host::PlannedChild,
        dreamvm_sched::SelectedNativeChildFactoryRefusal,
    > {
        type Input = (Atom, Atom, u64, u32, bool, bool, Atom);
        let (source, (node, domain, ticks, intensity, listen, hidden, registrar)) =
            crate::compiled_native_child::decode_registered_arguments::<Input>(arguments)?;
        if name.as_str() != "net_kernel" || !matches!(domain.as_str(), "shortnames" | "longnames") {
            return Err(dreamvm_sched::SelectedNativeChildFactoryRefusal {
                arguments: source,
                kind: dreamvm_sched::SelectedNativeChildFactoryRefusalKind::Badarg,
            });
        }
        drop(source);
        let options = dreamvm_bif_erlang::NetKernelStartOpts {
            longnames: domain.as_str() == "longnames",
            net_ticktime_ms: ticks,
            net_tickintensity: intensity,
            dist_listen: Some(listen),
            hidden: Some(hidden),
        };
        let factory = self.clone();
        let runtime = runtime.clone();
        Ok(crate::gen_supervisor_host::PlannedChild::build(
            SpawnOpts::default(),
            move |admission, receiver| {
                let (bridge, inbound) = crate::gen_server_host::SupervisedGenServer::new();
                let lifecycle = NetKernelHostLifecycle::new();
                let seat = admission.seat_rust_process(
                    bridge,
                    dreamvm_sched::ChildConfig::new("net_kernel")
                        .proc_lib_startup()
                        .registered(name)
                        .trap_exit(true),
                )?;
                let pid = seat.pid().clone();
                let (ready, ack) = tokio::sync::oneshot::channel();
                let started =
                    crate::gen_supervisor_host::StartedChild::initializing(pid.clone(), ack, None);
                let executor = runtime.clone();
                runtime.spawn(async move {
                    let Ok(authority) = receiver.wait_active().await else {
                        return;
                    };
                    let exit = crate::supervise::HostExitRoute::terminal_producer_for_resident(
                        authority.resident_effects(),
                    );
                    crate::supervise::spawn_supervised(
                        &executor,
                        "net_kernel",
                        Some(exit),
                        async move {
                            factory
                                .drive_child(
                                    authority, inbound, lifecycle, node, registrar, options, ready,
                                )
                                .await;
                        },
                    );
                });
                Ok((seat, started))
            },
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn drive_child(
        self,
        authority: Arc<dreamvm_sched::ResidentRuntime>,
        inbound: crate::gen_server_host::GenServerInbound,
        lifecycle: NetKernelHostLifecycle,
        name: Atom,
        registrar: Atom,
        options: dreamvm_bif_erlang::NetKernelStartOpts,
        ready: tokio::sync::oneshot::Sender<crate::process_tier::InitAck>,
    ) {
        let mut cancellation = inbound.cancellation();
        if cancellation.has_changed().unwrap_or(true) {
            lifecycle.begin_stop();
        }
        let effects = authority.resident_effects();
        let host_effects = crate::RuntimeHostEffects::resident(effects.clone());
        let caller_apply: Option<Arc<dyn dreamvm_bif_erlang::lifecycle::NetKernelCallerApply>> =
            Some(Arc::new(NetKernelMailboxCallerApply {
                mailbox: Arc::clone(inbound.mailbox()),
                host_effects: host_effects.clone(),
                pid: effects.pid().clone(),
            }));
        // Count only the producer segment. It relinquishes this credit before
        // joining auxiliary tasks or awaiting transport-stop completion.
        let producer = lifecycle.begin_task();
        // net_sup owns registrar start_link. Retain its exact selection so
        // transport admission cannot replace it with the default carrier.
        let request = if !lifecycle.is_stopping() {
            dreamvm_bif_erlang::lifecycle::request_net_kernel_child_start(
                &self.start,
                name.as_str(),
                options,
                registrar,
                effects.pid().clone(),
                effects.generation(),
                lifecycle.clone(),
                caller_apply,
            )
        } else {
            None
        };
        let started = match request {
            Some(mut reply) => {
                // This producer runs outside an interpreter trap. Wake the
                // existing transport owner after publishing its queue entry.
                self.sender.wake_scheduler();
                let result = tokio::select! {
                    biased;
                    _ = cancellation.changed() => {
                        lifecycle.begin_stop();
                        // Do not orphan an accepted transport acquisition. Its
                        // exact result determines whether we must stop it.
                        reply.await
                    }
                    result = &mut reply => result,
                };
                matches!(result, Ok(Ok(ref pid)) if pid == effects.pid())
            }
            None => false,
        };
        if !started {
            let cleanup = authority.selected_initialization_close_claim().or_else(|| {
                authority
                    .fail_initialization_claim(
                        dreamvm_node_substrate::SelectedNativeExitSource::from_typed(Atom::known(
                            "nodistribution",
                        )),
                    )
                    .map_err(crate::retire_selected_native_exit_source)
                    .ok()
            });
            let _ = ready.send(crate::process_tier::InitAck::Failed { cleanup });
            return;
        }
        if !lifecycle.is_stopping() {
            // OTP start_protos synchronizes auth after set_node and before the
            // original child startup reply. Use this child's same-PID apply
            // owner, while its init receipt and acquired transport remain held.
            // The apply is caught: an uncaught exception would terminate the
            // child, and its exit waits on the startup claim this task can
            // only release after the apply returns.
            let host_effects = crate::RuntimeHostEffects::resident(effects.clone());
            let synchronized = tokio::select! {
                biased;
                _ = lifecycle.cancelled() => Err(dreamvm_messaging::ProcessApplyError::Closed),
                _ = cancellation.changed() => Err(dreamvm_messaging::ProcessApplyError::Closed),
                result = inbound.mailbox().apply(
                    &host_effects,
                    effects.pid(),
                    dreamvm_messaging::ProcessApplyTarget::Mfa {
                        module: Atom::known("auth"),
                        function: Atom::known("sync_cookie"),
                    },
                    dreamvm_node_substrate::ProcessApplyArguments::Owned(Vec::new()),
                    true,
                ) => result,
            };
            match synchronized {
                Ok(result) => {
                    crate::process_tier::retire_native_home_value(result);
                    let config = NetKernelConfig {
                        origin: self.origin,
                        node_name: effects.live_node().as_atom().clone(),
                        net_ticktime: self.ticktime,
                        longnames: options.longnames,
                    };
                    let startup_ready = if ready.send(crate::process_tier::InitAck::Ready).is_ok() {
                        tokio::select! {
                            biased;
                            _ = lifecycle.cancelled() => false,
                            _ = cancellation.changed() => {
                                lifecycle.begin_stop();
                                false
                            }
                            ready = authority.wait_startup_ready() => ready,
                        }
                    } else {
                        false
                    };
                    if startup_ready && !lifecycle.is_stopping() {
                        drive(
                            NetKernelHostInput::Child {
                                inbound,
                                effects: effects.clone(),
                            },
                            self.sender.clone(),
                            authority.pid_generator(),
                            effects.pid().clone(),
                            config,
                            self.connect,
                            lifecycle.clone(),
                        )
                        .await;
                    }
                }
                Err(failure) => {
                    lifecycle.begin_stop();
                    let reason = match failure {
                        dreamvm_messaging::ProcessApplyError::Exception { reason, .. } => reason,
                        dreamvm_messaging::ProcessApplyError::Unavailable => {
                            OwnedTerm::portable_atom(Atom::known("undef"))
                        }
                        dreamvm_messaging::ProcessApplyError::Closed => {
                            OwnedTerm::portable_atom(Atom::known("shutdown"))
                        }
                        _ => OwnedTerm::portable_atom(Atom::known("system_limit")),
                    };
                    let cleanup = authority.selected_initialization_close_claim().or_else(|| {
                        authority
                            .fail_initialization_claim(
                                dreamvm_node_substrate::SelectedNativeExitSource::from_typed(
                                    reason,
                                ),
                            )
                            .map_err(crate::retire_selected_native_exit_source)
                            .ok()
                    });
                    let _ = ready.send(crate::process_tier::InitAck::Failed { cleanup });
                }
            }
        }
        drop(producer);
        // The main child is deliberately outside this auxiliary-producer
        // fence. CLI can join the same completed fence while handling stop.
        lifecycle.stop().await;
        loop {
            match dreamvm_bif_erlang::request_net_kernel_stop(&self.stop) {
                Ok(stopped) => {
                    // The scheduler may already be parked on the original
                    // supervisor's shutdown timer after the hosted-exit handshake.
                    self.sender.wake_scheduler();
                    let _ = stopped.await;
                    break;
                }
                Err(dreamvm_bif_erlang::NetKernelStopAdmissionError::Closed) => break,
                Err(dreamvm_bif_erlang::NetKernelStopAdmissionError::Allocation) => {
                    // Retain this original driver until transport retirement;
                    // an unpublished request cannot authorize child completion.
                    tokio::task::yield_now().await;
                }
            }
        }
    }
}

/// Install the VM-local `net_kernel` host and return its supervisor pid.
///
/// `node_name` is this node's Erlang node name atom (e.g. `dream@host`),
/// `net_ticktime_secs` is the configured tick time in whole seconds (OTP
/// default: 60), and `longnames` records whether this node uses long names.
///
/// Boot paths configure the tick time in whole seconds because that is the unit
/// `-kernel net_ticktime` and `sys.config` use. A caller that has a tick time
/// OTP has already normalised -- one that came through
/// `net_kernel:start/1,2`'s options, where the tick intensity can make it a
/// non-whole number of seconds -- must use
/// [`install_net_kernel_host_with_lifecycle`] and pass milliseconds directly.
///
/// The host is additive: it registers `net_kernel`, answers node-state queries,
/// parks `{connect, _, Node}` on the VM's dial queue, and parks
/// `{new_ticktime, _, _}` on the distribution owner's fleet-transition queue.
/// Other connection-control calls, including `{disconnect, Node}`, remain
/// explicitly unsupported here.
///
/// The caller must check that `net_kernel` is not already registered. The
/// daemon does this before installation because its BEAM shim may already own
/// the name.
///
/// Follows the same typed admission and guarded-start pattern as the other
/// host installers.
///
/// # Errors
///
/// Returns a process-admission-capacity error when the VM cannot seat the host.
pub fn install_net_kernel_host(
    sched: &mut Scheduler,
    node_name: Atom,
    net_ticktime_secs: u32,
    longnames: bool,
    runtime: &Handle,
) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
    install_net_kernel_host_with_lifecycle(
        sched,
        node_name,
        u64::from(net_ticktime_secs) * 1_000,
        longnames,
        runtime,
    )
    .map(|(pid, _lifecycle)| pid)
}

/// Install a native `net_kernel` and retain its task-completion lifecycle.
///
/// This is the restartable counterpart to [`install_net_kernel_host`]. The
/// on-demand distribution owner must stop the returned lifecycle and drain the
/// resulting host ops before resetting or publishing a new incarnation.
///
/// `net_ticktime_ms` is the net tick time in MILLISECONDS, which is the unit
/// OTP keeps it in (`net_kernel:make_init_opts/1` stores `NTT0*1000`, rounded
/// up to a whole multiple of the tick intensity, and `net_kernel:init/1`
/// derives the ticker period as `NetTicktime div NetTickIntensity`). Whole
/// seconds cannot express a tick time an intensity has rounded, so callers that
/// honour `net_kernel:start/2` options pass milliseconds here.
#[doc(hidden)]
pub fn install_net_kernel_host_with_lifecycle(
    sched: &mut Scheduler,
    node_name: Atom,
    net_ticktime_ms: u64,
    longnames: bool,
    runtime: &Handle,
) -> Result<(DreamPid, NetKernelHostLifecycle), dreamvm_process::SpawnLimitError> {
    let (supervised, inbound) = SupervisedNetKernelHost::new(sched.connect_state());
    let net_ticktime_state = sched.net_ticktime_state();
    net_ticktime_state.publish_stable(net_ticktime_ms);
    let supervisor_pid = sched
        .admit_root_rust_host(
            supervised,
            RootRustHostConfig::new(SpawnOpts::default(), "net_kernel"),
        )
        .map_err(crate::unnamed_root_host_error)?;

    let lifecycle = crate::finish_root_host_start(sched, &supervisor_pid, |sched| {
        SupervisedNetKernelHost::start(
            supervisor_pid.clone(),
            inbound,
            SubstrateWiring {
                host_op_tx: sched.host_op_sender(),
                pid_gen: sched.arc_pid_gen(),
                atom_table: sched.arc_atom_table(),
                // Push-only: the net_kernel host answers from its own state snapshot,
                // not authoritative resident state (no query hatch needed).
                query_tx: None,
            },
            node_name,
            net_ticktime_state,
            longnames,
            runtime,
        )
    });

    Ok((supervisor_pid, lifecycle))
}

/// The original distribution startup owner, independent of node-name type.
#[derive(Clone, Copy)]
enum NetKernelStartOrigin {
    Static,
    Dynamic,
}

/// The immutable net_kernel configuration the host answers state queries from.
struct NetKernelConfig {
    origin: NetKernelStartOrigin,
    /// This node's name (the `nodename` reply + the `get_state` `name`).
    node_name: Atom,
    /// The configured net tick time in seconds; the `ticktime` reply scales it
    /// to milliseconds (see `serve`).
    net_ticktime: Arc<NetTicktimeState>,
    /// Whether this node uses long names (the `get_state` `name_domain`).
    longnames: bool,
}

/// The net_kernel host's mutable state: the live-node set + the monitor_nodes
/// subscribers, both maintained off the forwarded node-event stream.
struct NetKernelState {
    /// The set of currently-connected peer node names, updated on each
    /// forwarded `NodeUp` / `NodeDown`. Sorted (a `BTreeSet`) so the host can
    /// answer a deterministic node list. The set excludes this node itself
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

enum NetKernelHostInput {
    Static(UnboundedReceiver<PendingMessage<OwnedTerm>>),
    Child {
        inbound: crate::gen_server_host::GenServerInbound,
        effects: dreamvm_node_substrate::ResidentHostEffects,
    },
}

impl NetKernelHostInput {
    fn substrate(
        &self,
        sender: HostOpSender,
        pid_gen: Arc<PidGenerator>,
        pid: DreamPid,
    ) -> DreamSubstrateTx {
        match self {
            Self::Static(_) => DreamSubstrateTx::with_self_pid(sender, pid_gen, pid),
            Self::Child { effects, .. } => {
                DreamSubstrateTx::with_resident(effects.clone(), pid_gen)
            }
        }
    }

    fn connect_reply_to(
        &self,
        tx: DreamSubstrateTx,
        reply_to: NetKernelReplyTo,
    ) -> NetKernelConnectReply {
        match self {
            Self::Static(_) => NetKernelConnectReply::Static { tx, reply_to },
            Self::Child { .. } => NetKernelConnectReply::Child { tx, reply_to },
        }
    }

    async fn receive(&mut self, tx: &mut DreamSubstrateTx, pid: &DreamPid) -> Option<OwnedTerm> {
        match self {
            Self::Static(receiver) => receiver.recv().await.map(PendingMessage::into_inner),
            Self::Child { inbound, effects } => {
                use crate::gen_server_host::GenServerInboundEvent;
                match inbound
                    .receive(
                        &crate::RuntimeHostEffects::resident(effects.clone()),
                        None,
                        false,
                    )
                    .await
                    .ok()?
                {
                    GenServerInboundEvent::Message(message) => Some(message),
                    GenServerInboundEvent::Exit(reason) => {
                        crate::process_tier::retire_native_home_value(reason);
                        None
                    }
                    GenServerInboundEvent::ParentExit(reason) => {
                        // Preserve the ordinary gen_server parent terminal.
                        // Its watcher completes only after transport retirement.
                        let retained = tx.prepare_hosted_exit_owned(pid.to_erly(), reason).await;
                        if retained.is_err() {
                            // Match the ordinary gen_server's own-generation
                            // fallback when terminal preparation is rejected.
                            tx.terminate_local(&pid.to_erly());
                        }
                        crate::process_tier::retire_native_home_value(retained);
                        None
                    }
                }
            }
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
#[allow(clippy::too_many_arguments)]
async fn drive(
    mut inbound: NetKernelHostInput,
    host_op_tx: HostOpSender,
    pid_gen: Arc<PidGenerator>,
    supervisor_pid: DreamPid,
    config: NetKernelConfig,
    connect_state: Arc<ConnectState>,
    lifecycle: NetKernelHostLifecycle,
) {
    let mut tx = inbound.substrate(
        host_op_tx.clone(),
        Arc::clone(&pid_gen),
        supervisor_pid.clone(),
    );
    let mut state = NetKernelState::new();

    loop {
        let dream_term = tokio::select! {
            biased;
            () = lifecycle.cancelled() => break,
            message = inbound.receive(&mut tx, &supervisor_pid) => {
                let Some(message) = message else {
                    break;
                };
                message
            }
        };

        // Convert the DREAM mailbox term to erly's etf::Term, then route it. A
        // term that does not convert is dropped (a non-protocol info message
        // gets no reply).

        let Ok(mut etf_term) = owned_to_etf(dream_term) else {
            continue;
        };

        // Apply scheduler-forwarded node events before decoding gen-server calls.
        if let Some(event) = node_event_of(&mut etf_term) {
            handle_node_event(&mut state, &mut tx, event);
            continue;
        }

        // Serve gen-server calls through the ordinary host reply path. A send
        // error means the scheduler-side channel has closed; the inbound side
        // will close as the process is torn down.
        if let Some(envelope) = GenCallEnvelope::try_from_term(&etf_term) {
            if let Some(node) = passive_connect_request_node(&envelope.request) {
                match node {
                    Some(node) => spawn_connect_reply(
                        &connect_state,
                        inbound.connect_reply_to(
                            inbound.substrate(
                                host_op_tx.clone(),
                                Arc::clone(&pid_gen),
                                supervisor_pid.clone(),
                            ),
                            envelope,
                        ),
                        node,
                        &lifecycle,
                    ),
                    None => {
                        let _ = tx.reply_gen_call(&envelope, EtfTerm::Atom(Atom::known("false")));
                    }
                }
                continue;
            }
            // Connection control: `{connect, _Type, Node}` -- the
            // `net_kernel:connect_node/1` front door. DREAM owns the dist
            // transport outside this gen_server, so this cannot be answered from
            // our snapshot: park an outbound dial on this VM's connect queue and
            // reply `true`/`false` once the daemon serve loop resolves it
            // (mirrors the `dreamvm_internal:connect_node/1` BIF trap). The read-only
            // state queries below still answer synchronously.
            if let Some(node) = connect_request_node(&envelope.request) {
                spawn_connect_reply(
                    &connect_state,
                    inbound.connect_reply_to(
                        inbound.substrate(
                            host_op_tx.clone(),
                            Arc::clone(&pid_gen),
                            supervisor_pid.clone(),
                        ),
                        envelope,
                    ),
                    node,
                    &lifecycle,
                );
                continue;
            }
            if let Some(NetKernelRequest::NewTicktime {
                milliseconds,
                transition_milliseconds,
            }) = NetKernelRequest::decode(&envelope.request)
            {
                spawn_net_ticktime_reply(
                    &config.net_ticktime,
                    inbound.substrate(
                        host_op_tx.clone(),
                        Arc::clone(&pid_gen),
                        supervisor_pid.clone(),
                    ),
                    envelope,
                    milliseconds,
                    transition_milliseconds,
                    &lifecycle,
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

type NetKernelReplyTo = GenCallEnvelope;

// The task retains its original query and effect owner. Only a child's
// admitted reply may finish through its same deferred close after live
// publication refuses it. A static root host keeps its ordinary reply path.
enum NetKernelConnectReply {
    Static {
        tx: DreamSubstrateTx,
        reply_to: NetKernelReplyTo,
    },
    Child {
        tx: DreamSubstrateTx,
        reply_to: NetKernelReplyTo,
    },
}

impl NetKernelConnectReply {
    fn complete(self, connected: bool) -> Result<(), dreamvm_node_substrate::SubstrateError> {
        let reply = EtfTerm::Atom(Atom::known(if connected { "true" } else { "false" }));
        match self {
            Self::Static { mut tx, reply_to } => tx.reply_gen_call(&reply_to, reply),
            Self::Child { mut tx, reply_to } => {
                // Either cancellation or the connection result can win after
                // directory removal. Keep live publication first; only its
                // unqueued refusal may use the exact retained close.
                match tx.reply_gen_call(&reply_to, reply.clone()) {
                    Err(dreamvm_node_substrate::SubstrateError::ChannelClosed) => {
                        tx.reply_gen_call_from_hosted_callback(&reply_to, reply)
                    }
                    result => result,
                }
            }
        }
    }

    fn cancel(self) -> Result<(), dreamvm_node_substrate::SubstrateError> {
        self.complete(false)
    }
}

/// Decode OTP's passive request, retaining malformed node atoms as a false
/// connection decision rather than an unsupported protocol error.
fn passive_connect_request_node(request: &EtfTerm) -> Option<Option<NodeName>> {
    let EtfTerm::Tuple(elements) = request else {
        return None;
    };
    let [EtfTerm::Atom(tag), EtfTerm::Atom(node)] = elements.as_slice() else {
        return None;
    };
    (tag.as_str() == "passive_cnct").then(|| NodeName::from_atom(node.clone()).ok())
}

/// Decode the ordinary `{connect, _Type, Node}` outbound request.
fn connect_request_node(request: &EtfTerm) -> Option<NodeName> {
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
    NodeName::from_atom(node.clone()).ok()
}

/// Park a `{connect, _, Node}` dial on this VM's connect queue and spawn a task
/// that replies `true`/`false` to the `'$gen_call'` once the daemon serve loop
/// resolves it.
///
/// DREAM owns the dist transport outside this gen_server, so `connect_node/1`
/// cannot be served synchronously here. It parks a [`ConnectReq`] (mirroring the
/// `dreamvm_internal:connect_node/1` BIF trap) carrying a callback that forwards the
/// outcome onto a `tokio::oneshot`; the spawned task awaits that and replies the
/// gen_call via a fresh [`DreamSubstrateTx`] (the drive loop's own `tx` is
/// borrowed across the `recv().await`, so the reply path uses cloned channel
/// handles). The connect queue is the same one the daemon serve loop drains
/// (`drain_beam_connect_requests` -> `DreamNode::connect`), so the dial rides
/// the existing interactive/daemon drain with no new wiring.
fn spawn_connect_reply(
    connect_state: &Arc<ConnectState>,
    reply_to: NetKernelConnectReply,
    node: NodeName,
    lifecycle: &NetKernelHostLifecycle,
) {
    let Some(task_guard) = lifecycle.begin_task() else {
        return;
    };
    let (otx, orx) = tokio::sync::oneshot::channel::<bool>();
    connect_state.push(ConnectReq::new(
        node,
        Some(Box::new(move |connected| {
            let _ = otx.send(connected);
        })),
    ));

    let lifecycle = lifecycle.clone();
    let watcher = crate::supervise::spawn_supervised_tracked(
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
            let _ = tokio::select! {
                biased;
                () = lifecycle.cancelled() => reply_to.cancel(),
                result = orx => reply_to.complete(result.unwrap_or(false)),
            };
        },
    );
    Handle::current().spawn(async move {
        let _ = watcher.await;
        drop(task_guard);
    });
}

/// Queue a live ticktime mutation on the distribution owner and reply when the
/// owner has applied OTP's rounding/transition admission rules.
fn spawn_net_ticktime_reply(
    state: &Arc<NetTicktimeState>,
    mut tx: DreamSubstrateTx,
    reply_to: NetKernelReplyTo,
    milliseconds: u64,
    transition_milliseconds: u64,
    lifecycle: &NetKernelHostLifecycle,
) {
    let Some(task_guard) = lifecycle.begin_task() else {
        return;
    };
    let receiver = state.request(milliseconds, transition_milliseconds);
    let lifecycle = lifecycle.clone();
    let watcher = crate::supervise::spawn_supervised_tracked(
        &Handle::current(),
        "net_kernel_ticktime_reply",
        None,
        async move {
            let reply = tokio::select! {
                biased;
                () = lifecycle.cancelled() => NetTicktimeReply::Unchanged,
                result = receiver => result.unwrap_or(NetTicktimeReply::SystemLimit),
            };
            let reply = net_ticktime_reply_term(reply);

            let _ = tx.reply_gen_call(&reply_to, reply);
        },
    );
    Handle::current().spawn(async move {
        let _ = watcher.await;
        drop(task_guard);
    });
}

fn net_ticktime_reply_term(reply: NetTicktimeReply) -> EtfTerm {
    match reply {
        NetTicktimeReply::Unchanged => atom("unchanged"),
        NetTicktimeReply::ChangeInitiated => atom("change_initiated"),
        NetTicktimeReply::OngoingChangeTo(milliseconds) => EtfTerm::Tuple(vec![
            atom("ongoing_change_to"),
            non_negative_integer(milliseconds),
        ]),
        NetTicktimeReply::SystemLimit => EtfTerm::Tuple(vec![atom("error"), atom("system_limit")]),
    }
}

/// Lift a forwarded node-event sentinel term to a [`SubstrateEvent`].
///
/// Recognises the two forwarded sentinels (`{'$nodeup', Node}` /
/// `{'$nodedown', Node, Reason}`). Returns `None` for any other shape (the
/// caller then tries the gen_call decode). A validated DOWN reason is moved
/// from the disposable converted term into the event.
fn node_event_of(term: &mut EtfTerm) -> Option<SubstrateEvent> {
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
        (NODEDOWN_FORWARD_SENTINEL, 3) => {
            let node = node_name_of(&elems[1])?;
            let reason = std::mem::replace(&mut elems[2], EtfTerm::Nil);
            Some(SubstrateEvent::NodeDown { node, reason })
        }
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
    NodeName::from_atom(a.clone()).ok()
}

/// Apply a forwarded node-up/down event: update the live-node set and fan the
/// `{nodeup, Node}` / `{nodedown, Node}` message to each host subscriber.
///
/// The host consumes the substrate event stream for its own node-list view and
/// subscriber fan-out. It delivers the bare two-tuple notification; the
/// `monitor_nodes/2` info-list form stays on the scheduler's emulator path.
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

    // The substrate send only queues a host operation and cannot mutate this
    // subscriber set, so iterate it directly and clone each pid as it is sent.
    for pid in state.subscribers.iter().cloned() {
        // The typed substrate send crosses the ETF boundary and queues an
        // ordinary local-pid host operation. Stop when scheduler shutdown closes
        // that channel.
        let message = EtfTerm::Tuple(vec![atom(msg_tag), EtfTerm::Atom(node.clone())]);
        if tx.send(SendTarget::LocalPid(pid), message).is_err() {
            return;
        }
    }
}

/// A decoded `net_kernel` `'$gen_call'` request (the subset the host serves).
///
/// OTP source: the `net_kernel` module's `handle_call` clauses.
enum NetKernelRequest {
    /// `nodename` -> this node's name.
    Nodename,
    /// `get_state` -> the `#{started, name_type, name, name_domain}` map.
    GetState,
    /// `ticktime` / `get_net_ticktime` -> the net tick time in milliseconds
    /// (`get_net_ticktime/0` divides by 1000 for seconds).
    Ticktime,
    /// `{new_ticktime, Milliseconds, TransitionMilliseconds}` mutation request.
    NewTicktime {
        milliseconds: u64,
        transition_milliseconds: u64,
    },
    /// `longnames` -> the long/short-names boolean.
    Longnames,
    /// `{monitor_nodes, Flag}` -> subscribe (`true`) / unsubscribe (`false`)
    /// the caller for `{nodeup, Node}` / `{nodedown, Node}` host fan-out. OTP
    /// routes ordinary `monitor_nodes` calls through the emulator process flag;
    /// this form serves substrate-side subscribers.
    MonitorNodes { flag: bool },
    /// `{is_auth, _Node}` -> `yes`. This is the call `net_adm:ping/1` makes:
    /// `gen:call({net_kernel, Node}, '$gen_call', {is_auth, FromNode})` and
    /// matches `yes -> pong; _ -> pang`. A connected node always answers `yes`
    /// (OTP ignores the node argument).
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
                        let transition_milliseconds = non_negative_u64_of(&elems[2])?;
                        Some(NetKernelRequest::NewTicktime {
                            milliseconds,
                            transition_milliseconds,
                        })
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
        // tick time in milliseconds (`State#state.tick#tick.time`). The public
        // `get_net_ticktime/0` wrapper does `ticktime_res(request(ticktime))`,
        // and `ticktime_res/1` divides by 1000 to yield seconds
        // (`net_kernel.erl:681`). So the gen_server reply must be milliseconds:
        // returning the config value (seconds) unscaled makes `get_net_ticktime`
        // report 0, which crashes `erl -remsh`'s `user_drv:init_remote_shell/3`
        // (it feeds the result to `net_kernel:set_net_ticktime/1`, whose
        // `T > 0` guard then fails). Scale to ms here, matching the
        // `dreamvm_net_kernel` shim's `ticktime` reply.
        NetKernelRequest::Ticktime => match config.net_ticktime.snapshot() {
            NetTicktimeSnapshot::Stable(milliseconds) => non_negative_integer(milliseconds),
            NetTicktimeSnapshot::ChangingTo(milliseconds) => EtfTerm::Tuple(vec![
                atom("ongoing_change_to"),
                non_negative_integer(milliseconds),
            ]),
        },
        NetKernelRequest::NewTicktime { .. } => unreachable!("handled asynchronously"),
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

/// Build the `get_state` reply map per OTP's `net_kernel:get_state/0`.
///
/// `started` follows the original command-line or runtime startup owner,
/// matching OTP's supervisor distinction. This is independent of the existing
/// `name_type` projection.
fn get_state_map(config: &NetKernelConfig) -> EtfTerm {
    let name_domain = if config.longnames {
        "longnames"
    } else {
        "shortnames"
    };
    EtfTerm::Map(vec![
        (
            atom("started"),
            atom(match config.origin {
                NetKernelStartOrigin::Static => "static",
                NetKernelStartOrigin::Dynamic => "dynamic",
            }),
        ),
        (atom("name_type"), atom("static")),
        (atom("name"), EtfTerm::Atom(config.node_name.clone())),
        (atom("name_domain"), atom(name_domain)),
    ])
}

/// Build an `erly_etf::Term` atom from a static ASCII name (reply tags).
fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("static reply atom is valid"))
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
    node.as_atom().clone()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{NetKernelHostLifecycle, non_negative_integer};

    #[test]
    fn ticktime_reply_preserves_values_beyond_integer_ext() {
        let ordinary = non_negative_integer(60_000);
        assert_eq!(erly_etf::term_to_u64(&ordinary), Some(60_000));

        let maximum_milliseconds = u64::from(u32::MAX) * 1_000;
        let maximum = non_negative_integer(maximum_milliseconds);
        assert!(matches!(maximum, erly_etf::Term::BigInt(_)));
        assert_eq!(erly_etf::term_to_u64(&maximum), Some(maximum_milliseconds));
    }

    #[tokio::test]
    async fn lifecycle_stop_waits_for_normal_and_panicking_watchers() {
        let lifecycle = NetKernelHostLifecycle::new();
        let normal_guard = lifecycle.begin_task().expect("normal task admission");
        let cancelled_guard = lifecycle.begin_task().expect("cancelled task admission");
        let panic_guard = lifecycle.begin_task().expect("panic task admission");

        let normal_watcher = crate::supervise::spawn_supervised_tracked(
            &tokio::runtime::Handle::current(),
            "net_kernel_lifecycle_normal_test",
            None,
            async {},
        );
        tokio::spawn(async move {
            let _ = normal_watcher.await;
            drop(normal_guard);
        });

        let cancelled_lifecycle = lifecycle.clone();
        let cancelled_watcher = crate::supervise::spawn_supervised_tracked(
            &tokio::runtime::Handle::current(),
            "net_kernel_lifecycle_cancel_test",
            None,
            async move { cancelled_lifecycle.cancelled().await },
        );
        tokio::spawn(async move {
            let _ = cancelled_watcher.await;
            drop(cancelled_guard);
        });

        let panic_watcher = crate::supervise::spawn_supervised_tracked(
            &tokio::runtime::Handle::current(),
            "net_kernel_lifecycle_panic_test",
            None,
            async { panic!("expected lifecycle test panic") },
        );
        tokio::spawn(async move {
            let _ = panic_watcher.await;
            drop(panic_guard);
        });

        tokio::time::timeout(Duration::from_secs(1), lifecycle.stop())
            .await
            .expect("normal and panic watcher completion is bounded");
        assert!(
            lifecycle.begin_task().is_none(),
            "a stopped incarnation rejects later task admission"
        );
    }
}
