//! VM-local hosts for OTP's `file_server_2` and file device processes.
//!
//! [`SupervisedFileHost`] owns the registered `file_server_2` pid. It forwards
//! gen-server requests from the scheduler-owned mailbox to a Tokio drive task,
//! where [`erly_file_host_core::FileHost`] performs filesystem work through
//! [`DreamSubstrateTx`]. Filesystem calls therefore do not block the scheduler
//! thread.
//!
//! # File devices
//!
//! Opening a file returns a distinct local pid, matching OTP's
//! `file_io_server` model. [`DeviceObservingTx`] records each device birth and
//! termination requested by the erly host. [`FileDeviceDriver`] turns those
//! identities into scheduler-owned process slots, drains their `io_request`
//! and `file_request` messages, and sends the work back to the Tokio task. The
//! erly host retains the open handle and sends `io_reply` or `file_reply` to the
//! original caller.
//!
//! Device creation is ordered before the `{ok, DevicePid}` reply on the host
//! lanes. The host's synchronous spawn result waits for a bounded acknowledgement
//! sent after the scheduler installs the exact directory record and device slot,
//! so even a reply routed to another scheduler cannot let the unparked caller's
//! first request race publication. Closing a device or observing its owner exit
//! removes the process slot through the ordinary host-operation path.
//!
//! The registered server and device bridges share the same lifecycle: closing
//! their process-side channels ends the drive task and drops its open handles.

use std::sync::Arc;
use std::sync::mpsc::{
    Receiver as StdReceiver, Sender as StdSender, SyncSender as StdSyncSender, TryRecvError,
    channel as std_channel, sync_channel,
};

use dreamvm_atom_table::AtomTable;

use dreamvm_etf::owned_to_etf;
use dreamvm_node_substrate::{DreamSubstrateTx, HostMailbox, HostOp, HostOpSender};
use dreamvm_process::{PendingMessage, PendingMessageTracker, PidGenerator, SpawnOpts};

use dreamvm_sched::SelectedFileDeviceReceiveSettlement;
use dreamvm_sched::{
    FileDeviceServiceContext, FileDeviceServiceDriver, RootRustHostConfig, Scheduler,
};

use dreamvm_term::OwnedTerm;
use dreamvm_term::Pid as DreamPid;

use erly_file_host_core::{FileHost, FileHostConfig, FileHostError, FileRoot};
use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
    SubstrateEvent,
};
use erly_symbols::{Atom, MonitorTarget, Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{
    UnboundedReceiver, UnboundedSender, unbounded_channel as tokio_unbounded_channel,
};

type FileMailboxTerm = OwnedTerm;

/// The `RustProcess` that supervises the `file_server_2` drive task.
///
/// Its resident pid is the identity `file_server_2` is registered to, so
/// inbound `'$gen_call'` envelopes land in this process's mailbox; the
/// `RustProcess` implementation forwards each message to the Tokio task. Its
/// lifecycle owns the task's: on exit, `Drop` closes the
/// inbound channel and the drive loop ends.
///
/// Built in two steps: [`Self::new`] returns the host and bridge, then
/// [`Self::start`] receives the pid assigned by typed scheduler admission and
/// launches the drive task.
pub struct SupervisedFileHost {
    /// The inbound bridge to the drive task: each mailbox message (a
    /// `'$gen_call'` envelope) is retained here until the task consumes it.
    inbound_tx: UnboundedSender<PendingMessage<FileMailboxTerm>>,
    pending: PendingMessageTracker,
}

/// The receiver half of the inbound bridge, returned by
/// [`SupervisedFileHost::new`] and consumed by [`SupervisedFileHost::start`].
///
/// Held by the caller across typed scheduler admission, which moves the
/// [`SupervisedFileHost`] into runtime ownership, so the drive task can launch
/// once the supervisor pid is known.
pub struct FileHostInbound {
    rx: UnboundedReceiver<PendingMessage<FileMailboxTerm>>,
    virtual_files: Option<dreamvm_process::SelectedLoaderFileSource>,
}

/// The scheduler-side wiring a [`SupervisedFileHost`] needs to submit resident
/// effects and share VM inputs with native host adapters. The drive task
/// builds its `DreamSubstrateTx` from the effect sender, PID generator, and
/// resident supervisor PID. [`SupervisedFileHost::start`] reuses
/// `host_op_tx` to push the authoritative
/// `file_server_2` name registration.
///
/// Construct from a `Scheduler`:
/// `SubstrateWiring { host_op_tx: sched.host_op_sender(), pid_gen, atom_table:
/// sched.arc_atom_table(), query_tx: None }` (the `pid_gen` is the node's
/// `Arc<PidGenerator>`). A host that needs authoritative reads (global) sets
/// `query_tx: Some(sched.substrate_query_sender())`.
pub struct SubstrateWiring {
    /// The scheduler's `HostOp` effect sender (`Scheduler::host_op_sender`).
    pub host_op_tx: HostOpSender,
    /// The node pid generator (for `DreamSubstrateTx`'s `local_pid` ops).
    pub pid_gen: Arc<PidGenerator>,
    /// The shared node atom table (for etf <-> DREAM term conversion).
    pub atom_table: Arc<AtomTable>,
    /// The scheduler's authoritative-read query sender, or `None` for a
    /// push-only host.
    ///
    /// `Some(sched.substrate_query_sender())` for the global host: its
    /// `DreamSubstrateTx` is built with `with_query` so `is_process_alive` /
    /// `whereis` round-trip to the scheduler drain for an authoritative answer.
    /// `None` for the file / code / io hosts, which answer reads from the Tx's
    /// own-name snapshot (the push-only path).
    pub query_tx: Option<dreamvm_node_substrate::SubstrateQuerySender>,
}

impl SupervisedFileHost {
    /// Build the inbound bridge and return the supervisor `RustProcess` plus
    /// the inbound receiver.
    ///
    /// No tokio task runs yet: the supervisor pid is not known until typed
    /// scheduler admission publishes the returned `RustProcess`. Call
    /// [`Self::start`] with that pid and the returned [`FileHostInbound`] to
    /// launch the drive task.
    #[must_use]
    pub fn new() -> (Self, FileHostInbound) {
        let (inbound_tx, rx) = tokio_unbounded_channel();
        (
            Self {
                inbound_tx,
                pending: PendingMessageTracker::new(),
            },
            FileHostInbound {
                rx,
                virtual_files: None,
            },
        )
    }

    /// Register `file_server_2 -> supervisor_pid`, launch the drive task, and
    /// return the [`FileDeviceDriver`] to install as its nonresident service.
    ///
    /// `supervisor_pid` is the pid assigned by scheduler admission, which is
    /// the process whose mailbox receives inbound envelopes. `inbound` is the
    /// receiver half from [`Self::new`].
    ///
    /// The drive task builds its `DreamSubstrateTx` from `wiring` and uses the
    /// same host-operation sender for name registration. `root` is the sandbox
    /// the host serves files from; `config`
    /// gates writes (`FileHostConfig::default()` is read-only). `runtime` is the
    /// tokio handle the drive task is spawned onto.
    ///
    /// The returned [`FileDeviceDriver`] must be installed into the same
    /// scheduler (`Scheduler::install_file_device_service`) for the `{open, ...}`
    /// streaming-device path to work: it is the per-slot driver that gives each
    /// spawned device pid a resident mailbox and routes its
    /// `io_request`s back to the host. Without it the whole-file ops still work
    /// but a `file:open/2` -> device-pid caller hangs.
    ///
    /// # Panics
    ///
    /// Panics if the literal `file_server_2` byte string fails
    /// `Atom::from_utf8` (invalid UTF-8 or over the 255-character OTP atom
    /// cap). Neither holds for this compiled-in literal, so the panic is
    /// unreachable in practice.
    #[must_use]
    pub fn start(
        supervisor_pid: DreamPid,
        inbound: FileHostInbound,
        wiring: SubstrateWiring,
        root: FileRoot,
        config: FileHostConfig,
        runtime: &Handle,
    ) -> FileDeviceDriver {
        let SubstrateWiring {
            host_op_tx,
            pid_gen,
            atom_table,
            // The file host is push-only and answers from its own state.
            query_tx: _,
        } = wiring;

        // Bind file_server_2 to the real mailbox-backed pid before the drive
        // task performs its internal setup. A closed
        // channel here means the scheduler is already gone; the host is then
        // inert, the correct degraded behaviour.
        let name = Atom::from_utf8(b"file_server_2").expect("static atom 'file_server_2'");
        let _ = host_op_tx.send(HostOp::Register {
            name,
            pid: supervisor_pid.clone(),
        });

        // The two device-drive bridges (see the module doc on the streaming
        // device): births/deaths flow scheduler-bound over a std mpsc the
        // service drains; device mailbox messages flow tokio-bound over an unbounded
        // tokio channel the drive task selects on alongside the envelopes.
        let (lifecycle_tx, lifecycle_rx) = std_channel::<DeviceLifecycle>();
        let (device_msg_tx, device_msg_rx) =
            tokio_unbounded_channel::<(DreamPid, FileMailboxTerm)>();

        // The pid exists before the task starts, so the watcher can exit it
        // abnormally on panic. Clone the pid and host-operation sender before both are
        // moved into `drive` / the device service below.
        let exit_route = Some(crate::supervise::HostExitRoute::terminal_producer(
            supervisor_pid.clone(),
            host_op_tx.clone(),
        ));
        let reaper = DeviceReaper {
            host_op_tx: host_op_tx.clone(),
            pid_gen: pid_gen.clone(),
        };
        crate::supervise::spawn_supervised(
            runtime,
            "file_server_2",
            exit_route,
            drive(
                supervisor_pid.clone(),
                inbound.rx,
                inbound
                    .virtual_files
                    .unwrap_or_else(dreamvm_process::SelectedLoaderFileSource::host_only),
                device_msg_rx,
                lifecycle_tx,
                host_op_tx,
                pid_gen,
                atom_table,
                root,
                config,
            ),
        );

        FileDeviceDriver::new(lifecycle_rx, device_msg_tx, reaper)
    }
}

/// Install `file_server_2` and its nonresident device service into a live
/// [`Scheduler`].
///
/// Performs the full construction, typed scheduler admission, and
/// [`SupervisedFileHost::start`] sequence so a booted scheduler has a
/// `file_server_2` that actually serves
/// `gen_server:call(file_server_2, Req)` under the normal `run_one` loop, and
/// installs the [`FileDeviceDriver`] so the `{open, ...}` streaming-device path
/// works (a `file:open/2` -> device-pid caller can `file:read/2` /
/// `file:read_line/1` / `io:get_line/2` against the returned pid). The
/// scheduler services the supervisor's nominated resident work, forwarding
/// each inbound `'$gen_call'` envelope to the drive task. The nonresident device
/// service still runs each slot, giving each spawned device pid a mailbox and
/// routing its `io_request`s to the host.
///
/// # The `dreamvm-sched` edge
///
/// This is the one production `dreamvm-host-runtime` (layer 8) ->
/// `dreamvm-sched` (layer 7) edge: a *downward*, acyclic edge (the scheduler
/// does not name host-runtime). The crate's other host adapters stay
/// scheduler-agnostic (they only push onto the `HostOp` channel); this install
/// helper is the deliberate exception because booting a host fundamentally needs
/// the `Scheduler` it installs into.
///
/// `root` is the sandbox the host serves files from; `config` gates writes
/// (`FileHostConfig::default()` is read-only). `runtime` is the tokio handle the
/// drive task runs on -- it must outlive the scheduler and be multi-threaded so
/// the host task makes progress concurrently with the synchronous `run_one`
/// driver.
///
/// Returns the supervisor pid `file_server_2` is registered to. The caller must
/// run at least one scheduler slot after this for the `HostOp::Register` to
/// drain and the name to resolve via `whereis_name`.
///
/// # Errors
///
/// Returns a process-admission-capacity error when the VM cannot seat the host.
pub fn install_file_server_2(
    sched: &mut Scheduler,
    root: FileRoot,
    config: FileHostConfig,
    runtime: &Handle,
) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
    let (supervised, mut inbound) = SupervisedFileHost::new();
    inbound.virtual_files = Some(sched.selected_loader_file_source());
    let supervisor_pid = sched
        .admit_root_rust_host(
            supervised,
            RootRustHostConfig::new(SpawnOpts::default(), "file_server"),
        )
        .map_err(crate::unnamed_root_host_error)?;

    crate::finish_root_host_start(sched, &supervisor_pid, |sched| {
        let device_driver = SupervisedFileHost::start(
            supervisor_pid.clone(),
            inbound,
            SubstrateWiring {
                host_op_tx: sched.host_op_sender(),
                pid_gen: sched.arc_pid_gen(),
                atom_table: sched.arc_atom_table(),
                // This host answers reads from its own state.
                query_tx: None,
            },
            root,
            config,
            runtime,
        );

        // The nonresident device service runs after native hosts in each drive
        // pass. It owns only device birth tracking and io_request forwarding.
        sched.install_file_device_service(Box::new(device_driver));
    });
    Ok(supervisor_pid)
}

impl Drop for SupervisedFileHost {
    /// On process exit (explicit `RustProcessHost::exit` or the GC drop hook),
    /// drop the inbound sender so the drive task's `recv().await` returns `None`
    /// and the loop ends -- tying the host task's lifetime to this process.
    fn drop(&mut self) {
        // Dropping `inbound_tx` is the signal; nothing else to do. (The struct
        // holds the only sender, so this closes the channel.)
    }
}

impl dreamvm_rust_process::RustProcess for SupervisedFileHost {
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        Some(self.pending.clone())
    }

    /// Move one selected server request into the drive task. Channel close and
    /// host teardown consume every queued owner through the ordinary pending
    /// message drop path.
    fn handle_message_owned(&mut self, msg: OwnedTerm) {
        let _ = self.inbound_tx.send(self.pending.track(msg));
    }
}

// ---------------------------------------------------------------------------
// Streaming-device drive
// ---------------------------------------------------------------------------

/// A device-pid lifecycle event captured by [`DeviceObservingTx`] and replayed
/// to [`FileDeviceDriver`] over the lifecycle channel.
///
/// The driver creates a resident mailbox slot for a `Spawned` pid (so
/// caller `{io_request, ...}` sends land) and stops tracking a `Terminated` pid
/// (the host's `terminate_local` already queued the slot reclamation via
/// `HostOp::TerminateLocal`).
enum DeviceLifecycle {
    /// A device pid was just `spawn_local`'d by `open_device`.
    Spawned {
        pid: DreamPid,
        reservation: dreamvm_process::FreshPidReservation,
        /// Scheduler-side acknowledgement sent only after the exact directory
        /// generation and resident mailbox slot are published.
        published: StdSyncSender<()>,
    },
    /// A device pid was just `terminate_local`'d (close / owner-DOWN).
    Terminated(DreamPid),
}

/// The per-slot driver for `file_io_server` streaming devices.
///
/// Installed into the scheduler alongside the [`SupervisedFileHost`] supervisor
/// (`Scheduler::install_file_device_service`), it runs each `run_one` slot
/// under a narrow [`FileDeviceServiceContext`] and:
///
/// 1. Drains the lifecycle channel: each newly `spawn_local`'d device pid and
///    its joined PID-directory reservation become a real mailbox slot (a bare
///    process), so a caller's `{io_request, From, ReplyAs, Req}` to the
///    device pid is enqueued rather than dropped. A `Terminated` event removes
///    the pid from the tracked set.
/// 2. Drains every tracked device pid's mailbox and ships each message to the
///    tokio drive task over `device_msg_tx`, where `handle_device_event` serves
///    it against the open handle.
/// 3. Forgets any tracked pid the table no longer owns (the host's
///    `terminate_local` reclaimed the slot through `HostOp::TerminateLocal`).
///
/// Unlike a `RustProcessHost`, this driver has no process identity or resident
/// execution attachment. Its [`FileDeviceServiceDriver::is_closed`] tracks the
/// drive task: when the supervisor exits and the task ends, the task drops its
/// lifecycle sender, the channel disconnects, and the scheduler drops the
/// service. Dropping the service kills every device it still tracks, as the
/// `spawn_link` from OTP's `file_server` takes its `file_io_server` devices
/// down with it.
pub struct FileDeviceDriver {
    /// Device births/deaths from the tokio drive task's [`DeviceObservingTx`].
    lifecycle_rx: StdReceiver<DeviceLifecycle>,
    /// The tokio-bound channel device mailbox messages are shipped on.
    device_msg_tx: UnboundedSender<(DreamPid, FileMailboxTerm)>,
    /// The device pids with a live mailbox slot this driver drains each slot.
    devices: Vec<DreamPid>,
    /// Set once the lifecycle channel disconnects (the drive task ended).
    closed: bool,
    /// One selected receive retained through detach, settlement and dispatch.
    pending_selected_message: Option<PendingSelectedFileDeviceMessage>,
    /// How to kill the tracked devices once the service is dropped.
    reaper: DeviceReaper,
}

/// The substrate pieces needed to exit a device from outside the drive task.
struct DeviceReaper {
    host_op_tx: HostOpSender,
    pid_gen: Arc<PidGenerator>,
}

impl Drop for FileDeviceDriver {
    /// A device outlives its file server only as a bare mailbox that never
    /// answers, so every caller blocked on it would hang. Kill each one still
    /// tracked; a device that already closed was untracked by `Terminated`.
    fn drop(&mut self) {
        for pid in self.devices.drain(..) {
            let mut tx = DreamSubstrateTx::with_self_pid(
                self.reaper.host_op_tx.clone(),
                self.reaper.pid_gen.clone(),
                pid.clone(),
            );
            let _ = tx.exit(pid.to_erly(), erly_etf::Term::Atom(Atom::known("kill")));
        }
    }
}

#[expect(
    clippy::large_enum_variant,
    reason = "retain the existing selected message inline without a new allocation"
)]
enum PendingSelectedFileDeviceMessage {
    Receiving(DreamPid),
    Settling(SelectedFileDeviceMessage),
}

impl PendingSelectedFileDeviceMessage {
    fn pid(&self) -> &DreamPid {
        match self {
            Self::Receiving(pid) => pid,
            Self::Settling(message) => &message.pid,
        }
    }
}

struct SelectedFileDeviceMessage {
    pid: DreamPid,
    message: Option<OwnedTerm>,
    settlement: Option<SelectedFileDeviceReceiveSettlement>,
    settled: bool,
}

impl FileDeviceDriver {
    fn new(
        lifecycle_rx: StdReceiver<DeviceLifecycle>,
        device_msg_tx: UnboundedSender<(DreamPid, FileMailboxTerm)>,
        reaper: DeviceReaper,
    ) -> Self {
        Self {
            lifecycle_rx,
            device_msg_tx,
            devices: Vec::new(),
            closed: false,

            pending_selected_message: None,
            reaper,
        }
    }

    /// Continue the bounded scan after the device whose message was dispatched.
    fn continue_after_dispatch(&mut self, pid: &DreamPid) {
        if let Some(index) = self.devices.iter().position(|device| device == pid) {
            let next = (index + 1) % self.devices.len();
            self.devices.rotate_left(next);
        }
        self.pending_selected_message = self
            .devices
            .first()
            .cloned()
            .map(PendingSelectedFileDeviceMessage::Receiving);
    }

    /// Drain any pending births/deaths into the tracked device set, creating a
    /// mailbox slot for each new device pid.
    fn apply_lifecycle(&mut self, context: &mut FileDeviceServiceContext<'_, '_>) {
        loop {
            match self.lifecycle_rx.try_recv() {
                Ok(DeviceLifecycle::Spawned {
                    pid,
                    reservation,
                    published,
                }) => {
                    // Give the host-minted device pid a real mailbox slot so a
                    // caller's `{io_request, ...}` lands. The pid came from the
                    // table's joined PID directory, so its nonwrapping identity,
                    // `+P` slot, and private generation cell are one move-only
                    // reservation. Installing the bare `Process` publishes that
                    // transaction.
                    if !context.publish_reserved_mailbox(&pid, reservation) {
                        debug_assert!(false, "a reserved file-device pid was already resident");
                        continue;
                    }
                    if !self.devices.contains(&pid) {
                        self.devices.push(pid);
                    }
                    // This is the release edge for `DeviceObservingTx`'s
                    // synchronous spawn result. The bounded channel cannot
                    // block the scheduler, and the send happens only after the
                    // exact PID-directory record, resident slot, and driver
                    // tracking are all present. The host may now construct its
                    // `{ok, DevicePid}` reply, including a route to a sibling.
                    let _ = published.send(());
                }
                Ok(DeviceLifecycle::Terminated(pid)) => {
                    self.devices.retain(|p| p != &pid);

                    if self
                        .pending_selected_message
                        .as_ref()
                        .is_some_and(|pending| pending.pid() == &pid)
                    {
                        self.pending_selected_message = None;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // The drive task ended (supervisor exited): no more devices
                    // will be born. Mark closed so the scheduler reaps us.
                    self.closed = true;
                    break;
                }
            }
        }
    }
}

impl FileDeviceServiceDriver for FileDeviceDriver {
    fn type_name(&self) -> &'static str {
        // Diagnostic type key for the R3 native-drive ledger.
        std::any::type_name::<Self>()
    }

    fn drive(&mut self, context: &mut FileDeviceServiceContext<'_, '_>) -> u32 {
        self.apply_lifecycle(context);

        if let Some(PendingSelectedFileDeviceMessage::Settling(pending)) =
            self.pending_selected_message.as_mut()
        {
            if pending.settlement.is_some() {
                return 0;
            }
            assert!(
                pending.settled,
                "device callback waits for receive settlement"
            );
            let message = pending
                .message
                .take()
                .expect("a settled device callback retains its exact owner");
            let pid = pending.pid.clone();
            if self.device_msg_tx.send((pid.clone(), message)).is_err() {
                self.closed = true;
            }
            self.pending_selected_message = None;
            if !self.closed {
                self.continue_after_dispatch(&pid);
            }
            return 1;
        }

        #[derive(Copy, Clone, PartialEq, Eq)]
        enum SuffixAction {
            Keep,
            Discard,
        }

        let mut messages = 0u32;
        let mut action = None;
        let mut dispatched = None;
        let selected = match self.pending_selected_message.take() {
            Some(PendingSelectedFileDeviceMessage::Receiving(pid)) => Some(pid),
            None => None,
            Some(PendingSelectedFileDeviceMessage::Settling(_)) => unreachable!(),
        };
        if let Some(index) = selected
            .as_ref()
            .and_then(|pid| self.devices.iter().position(|device| device == pid))
        {
            // Finish the retained device first, then still inspect every other
            // tracked device once before allowing this pass to go idle.
            self.devices.rotate_left(index);
        }
        self.devices.retain(|pid| {
            if let Some(action) = action {
                return action == SuffixAction::Keep;
            }
            let resident = match context.mailbox_is_resident(pid) {
                Ok(resident) => resident,
                Err(_) => {
                    self.pending_selected_message =
                        Some(PendingSelectedFileDeviceMessage::Receiving(pid.clone()));
                    action = Some(SuffixAction::Keep);
                    return true;
                }
            };
            if !resident {
                return false;
            }
            {
                let taken = match context.take_mailbox_message(pid) {
                    Ok(taken) => taken,
                    Err(error) => {
                        let retry = match error {
                            dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::AuthorityUnavailable => true,
                            dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(failure) => failure.is_retryable(),
                        };
                        if retry {
                            self.pending_selected_message =
                                Some(PendingSelectedFileDeviceMessage::Receiving(pid.clone()));
                        }
                        action = Some(SuffixAction::Keep);
                        return true;
                    }
                };
                let Some((message, token)) = taken else {
                    return true;
                };
                messages = messages.saturating_add(1);
                if let Some(token) = token {
                    let settlement = SelectedFileDeviceReceiveSettlement::new(
                        pid.clone(),
                        message.clone(),
                        token,
                    );
                    self.pending_selected_message = Some(
                        PendingSelectedFileDeviceMessage::Settling(SelectedFileDeviceMessage {
                            pid: pid.clone(),
                            message: Some(message),
                            settlement: Some(settlement),
                            settled: false,
                        }),
                    );
                    action = Some(SuffixAction::Keep);
                    return true;
                }
                if self.device_msg_tx.send((pid.clone(), message)).is_err() {
                    self.closed = true;
                    action = Some(SuffixAction::Discard);
                    return false;
                }
                dispatched = Some(pid.clone());
                action = Some(SuffixAction::Keep);
                true
            }
        });
        if let Some(pid) = dispatched {
            self.continue_after_dispatch(&pid);
        }
        messages
    }

    fn has_pending_mailbox_work(&self) -> bool {
        self.pending_selected_message.is_some()
    }

    fn take_pending_receive_settlement(&mut self) -> Option<SelectedFileDeviceReceiveSettlement> {
        self.pending_selected_message
            .as_mut()
            .and_then(|pending| match pending {
                PendingSelectedFileDeviceMessage::Receiving(_) => None,
                PendingSelectedFileDeviceMessage::Settling(pending) => pending.settlement.take(),
            })
    }

    fn restore_pending_receive_settlement(
        &mut self,
        settlement: SelectedFileDeviceReceiveSettlement,
    ) {
        let Some(PendingSelectedFileDeviceMessage::Settling(pending)) =
            self.pending_selected_message.as_mut()
        else {
            panic!("a file-device settlement retry retains its callback source");
        };
        assert!(pending.settlement.is_none());
        assert!(!pending.settled);
        pending.settlement = Some(settlement);
    }

    fn commit_pending_receive_settlement(&mut self) {
        let Some(PendingSelectedFileDeviceMessage::Settling(pending)) =
            self.pending_selected_message.as_mut()
        else {
            panic!("a committed file-device settlement retains its callback source");
        };
        assert!(pending.settlement.is_none());
        pending.settled = true;
    }

    fn is_closed(&self) -> bool {
        self.closed
    }
}

// ---------------------------------------------------------------------------
// DeviceObservingTx -- the spawn_local/terminate_local interceptor
// ---------------------------------------------------------------------------

/// A [`NodeSubstrate`] wrapper over a borrowed [`DreamSubstrateTx`] that
/// captures device-pid births/deaths for [`FileDeviceDriver`].
///
/// The drive task serves the host's `handle_event` / `handle_device_event`
/// through this wrapper so the operations that need scheduler-side follow-up --
/// `open_device`'s `spawn_local` (a device birth) and the device teardown's
/// `terminate_local` (a death) -- is observed and forwarded over `lifecycle_tx`.
/// Every other op delegates verbatim to the inner `DreamSubstrateTx`.
///
/// `spawn_local` is the precise discriminator: the host's own self-pid is minted
/// via `spawn_local_named` (the registered `file_server_2`), so an unnamed
/// `spawn_local` is always a device pid.
struct DeviceObservingTx<'a> {
    inner: &'a mut DreamSubstrateTx,
    lifecycle_tx: &'a StdSender<DeviceLifecycle>,
    /// Deterministic test observation after the lifecycle event is queued but
    /// before scheduler publication is acknowledged.
    #[cfg(test)]
    publication_wait_probe: Option<StdSender<DreamPid>>,
}

impl NodeSubstrate for DeviceObservingTx<'_> {
    type Mailbox = HostMailbox;
    type Error = <DreamSubstrateTx as NodeSubstrate>::Error;

    fn local_pid(&mut self) -> ErlPid {
        self.inner.local_pid()
    }

    fn local_ref(&mut self) -> ErlRef {
        self.inner.local_ref()
    }

    fn spawn_local(
        &mut self,
        options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        let (pid, mut mailbox) = self.inner.spawn_local(options)?;
        let reservation = mailbox
            .take_fresh_pid_reservation()
            .expect("a scheduler-wired file device carries its PID reservation");
        let retained_pid = self
            .inner
            .identity_domain()
            .classify_pid(pid.clone(), None)
            .expect("file device pid belongs to the substrate VM");
        let (published_tx, published_rx) = sync_channel(1);
        // A bare `spawn_local` is a device pid (the host's self-pid uses
        // `spawn_local_named`). Announce the birth so the driver gives it a
        // slot. The reservation remains move-only inside this event. There is
        // no PID-keyed side store from which it could be detached or reused.
        self.lifecycle_tx
            .send(DeviceLifecycle::Spawned {
                pid: retained_pid.clone(),
                reservation,
                published: published_tx,
            })
            .map_err(|_| dreamvm_node_substrate::SubstrateError::ChannelClosed)?;
        self.inner.prompt_scheduler();
        #[cfg(test)]
        if let Some(probe) = &self.publication_wait_probe {
            let _ = probe.send(retained_pid);
        }
        // `FileHost::open_device` constructs and emits `{ok, DevicePid}` only
        // after this trait call returns. Waiting for the scheduler-side ack
        // therefore orders every possible reply route after exact directory
        // publication and closes the first-I/O Reserved/absent-PID race.
        published_rx
            .recv()
            .map_err(|_| dreamvm_node_substrate::SubstrateError::ChannelClosed)?;
        Ok((pid, mailbox))
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        // The host's self-pid is not a device, so it is not announced.
        self.inner.spawn_local_named(name, options)
    }

    fn terminate_local(&mut self, pid: &ErlPid) {
        // A device teardown: tell the driver to stop tracking it. The inner Tx
        // queues the `HostOp::TerminateLocal` that reclaims the slot.
        if let Ok(pid) = self.inner.identity_domain().classify_pid(pid.clone(), None) {
            let _ = self.lifecycle_tx.send(DeviceLifecycle::Terminated(pid));
        }
        self.inner.terminate_local(pid);
    }

    fn send(&mut self, target: SendTarget, message: erly_etf::Term) -> Result<(), Self::Error> {
        self.inner.send(target, message)
    }

    fn monitor(&mut self, from: ErlPid, target: MonitorTarget) -> Result<ErlRef, Self::Error> {
        self.inner.monitor(from, target)
    }

    fn demonitor(&mut self, from: ErlPid, ref_: ErlRef) -> Result<(), Self::Error> {
        self.inner.demonitor(from, ref_)
    }

    fn link(&mut self, from: ErlPid, to: LinkTarget) -> Result<(), Self::Error> {
        self.inner.link(from, to)
    }

    fn unlink(&mut self, from: ErlPid, to: LinkTarget) -> Result<(), Self::Error> {
        self.inner.unlink(from, to)
    }

    fn exit(&mut self, to: ErlPid, reason: erly_etf::Term) -> Result<(), Self::Error> {
        self.inner.exit(to, reason)
    }

    fn register(&mut self, name: Atom, pid: ErlPid) -> Result<(), Self::Error> {
        self.inner.register(name, pid)
    }

    fn unregister(&mut self, name: Atom) -> Result<(), Self::Error> {
        self.inner.unregister(name)
    }

    fn whereis(&self, name: &Atom) -> Option<ErlPid> {
        self.inner.whereis(name)
    }

    fn is_process_alive(&self, pid: &ErlPid) -> bool {
        self.inner.is_process_alive(pid)
    }

    fn is_local_pid(&self, pid: &ErlPid) -> bool {
        self.inner.is_local_pid(pid)
    }

    fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: erly_etf::Term,
    ) -> Result<(), Self::Error> {
        self.inner.reply_gen_call(envelope, reply)
    }

    fn reply_spawn_request(
        &mut self,
        request_ref: &ErlRef,
        requester: &ErlPid,
        response: SpawnResponse,
    ) -> Result<(), Self::Error> {
        self.inner
            .reply_spawn_request(request_ref, requester, response)
    }

    fn request_apply(
        &mut self,
        device: ErlPid,
        token: u64,
        module: Atom,
        function: Atom,
        args: Vec<erly_etf::Term>,
    ) -> Result<(), Self::Error> {
        // The get_until VM-apply yield: delegate verbatim to the real Tx (it
        // queues a `HostOp::ApplyMfa` the scheduler drains). Not a device
        // birth/death, so no lifecycle observation.
        self.inner
            .request_apply(device, token, module, function, args)
    }
}

/// The tokio drive loop: owns the erly `FileHost` + the `DreamSubstrateTx`,
/// services each inbound `'$gen_call'` envelope AND each device-pid mailbox
/// message, and replies via the substrate.
///
/// Runs until the inbound channel closes (the supervisor dropped its sender on
/// exit). The substrate's outbound sender identity is the resident supervisor
/// pid. Construction still calls `FileHost::with_substrate`, which issues the
/// host's own `spawn_local_named("file_server_2", _)`; its duplicate registration
/// loses to the supervisor's, while `with_self_pid` prevents that setup identity
/// from replacing the sender authority.
///
/// The loop `select!`s over two scheduler -> tokio channels:
/// - `inbound_rx` -- `'$gen_call'` envelopes (whole-file ops + `{open, ...}`).
///   Served through [`DeviceObservingTx`] so an `{open, ...}` device spawn is
///   observed and forwarded to [`FileDeviceDriver`].
/// - `device_msg_rx`: `(device_pid, message)` pairs the device service drained
///   from each device pid's mailbox. Routed through
///   `FileHost::handle_device_event` (also through the observing Tx, so a
///   device teardown's `terminate_local` is observed).
#[allow(clippy::too_many_arguments)]
async fn drive(
    supervisor_pid: DreamPid,
    mut inbound_rx: UnboundedReceiver<PendingMessage<FileMailboxTerm>>,
    virtual_files: dreamvm_process::SelectedLoaderFileSource,
    mut device_msg_rx: UnboundedReceiver<(DreamPid, FileMailboxTerm)>,
    lifecycle_tx: StdSender<DeviceLifecycle>,
    host_op_tx: HostOpSender,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    root: FileRoot,
    config: FileHostConfig,
) {
    let mut tx =
        DreamSubstrateTx::with_resident_bootstrap_pid(host_op_tx, pid_gen, supervisor_pid.clone());

    // with_substrate mints its setup pid and queues its own HostOp::Register for
    // file_server_2 (which loses to the supervisor's earlier one). The seeded
    // self-pid remains the outbound sender, so every ordinary send and
    // gen-call reply retains the authoritative resident sender identity for
    // the Store-backed owner to resolve. Serve setup through the observing
    // wrapper so its spawn_local_named pid is not mistaken for a device.
    let mut host = {
        let mut obs = DeviceObservingTx {
            inner: &mut tx,
            lifecycle_tx: &lifecycle_tx,
            #[cfg(test)]
            publication_wait_probe: None,
        };
        match FileHost::with_substrate(&mut obs, root, config) {
            Ok(host) => host,
            Err(_) => return,
        }
    };

    loop {
        tokio::select! {
            envelope = inbound_rx.recv() => {
                let Some(dream_term) = envelope else {
                    // Supervisor dropped its sender: end the task. Dropping
                    // `lifecycle_tx` here disconnects the service's channel,
                    // which closes the FileDeviceDriver on its next slot.
                    return;
                };
                let dream_term = dream_term.into_inner();
                serve_gen_call(
                    &mut host,
                    &mut tx,
                    &lifecycle_tx,
                    &atom_table,
                    &virtual_files,
                    dream_term,
                );
            }
            device_msg = device_msg_rx.recv() => {
                let Some((device_pid, dream_term)) = device_msg else {
                    // The device-msg channel only closes if every sender dropped;
                    // the driver holds one, so this is shutdown. End the task.
                    return;
                };
                serve_device_message(
                    &mut host,
                    &mut tx,
                    &lifecycle_tx,
                    &atom_table,
                    &device_pid,
                    dream_term,
                );
            }
        }
    }
}

/// Decode one original gen-call, execute its file or virtual-byte admission,
/// then publish through the observing Tx so the device birth precedes reply.
fn serve_gen_call(
    host: &mut FileHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    lifecycle_tx: &StdSender<DeviceLifecycle>,
    _atom_table: &AtomTable,
    virtual_files: &dreamvm_process::SelectedLoaderFileSource,
    dream_term: FileMailboxTerm,
) {
    // Convert the DREAM mailbox term to erly's etf::Term, then decode the
    // '$gen_call' envelope. A term that does not convert, or is not a gen_call
    // shape, is dropped (the host's gen_server default clause).
    let Ok(etf_term) = file_mailbox_to_etf(dream_term) else {
        return;
    };
    let Some(envelope) = GenCallEnvelope::try_from_term(&etf_term) else {
        return;
    };
    let mut obs = DeviceObservingTx {
        inner: tx,
        lifecycle_tx,
        #[cfg(test)]
        publication_wait_probe: None,
    };
    // Keep a reply route for the one adapter-owned failure. The generic erly
    // host correctly surfaces substrate failures, but DREAM's VM-wide process
    // cap is a BEAM-visible resource result: OTP file:open/2 specifies
    // `{error, system_limit}` when file_io_server cannot create its process.
    let reply_envelope = GenCallEnvelope {
        from_pid: envelope.from_pid.clone(),
        tag: envelope.tag.clone(),
        request: erly_etf::Term::Nil,
    };
    let Some(prepared) = host.prepare_event(SubstrateEvent::GenCall { envelope }) else {
        return;
    };
    let completed =
        prepared.execute_with_virtual_file_reader(|path| virtual_files.read_virtual_file(path));
    if let Err(FileHostError::Substrate(
        dreamvm_node_substrate::SubstrateError::ProcessLimitReached,
    )) = host.complete_event(&mut obs, completed)
    {
        let system_limit = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(Atom::from_utf8(b"error").expect("static atom 'error'")),
            erly_etf::Term::Atom(
                Atom::from_utf8(b"system_limit").expect("static atom 'system_limit'"),
            ),
        ]);
        let _ = obs.reply_gen_call(&reply_envelope, system_limit);
    }
}

/// Route one device-pid mailbox message through `handle_device_event` (through
/// the observing Tx so a `close` teardown's `terminate_local` is captured).
fn serve_device_message(
    host: &mut FileHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    lifecycle_tx: &StdSender<DeviceLifecycle>,
    _atom_table: &AtomTable,
    device_pid: &DreamPid,
    dream_term: FileMailboxTerm,
) {
    // This is the mailbox source a caller sent to the device pid
    // (`{io_request, From, ReplyAs, Req}` / `{file_request, ...}`). Consume it
    // into ETF and lift it to a Message event; a non-convertible term is
    // dropped (the device's server_loop catch-all).
    let Ok(etf_term) = file_mailbox_to_etf(dream_term) else {
        return;
    };
    let mut obs = DeviceObservingTx {
        inner: tx,
        lifecycle_tx,
        #[cfg(test)]
        publication_wait_probe: None,
    };
    // handle_device_event decodes the request, serves it against the open
    // handle, `substrate.send`s the `{io_reply, ...}` / `{file_reply, ...}` back
    // to the request's From (a HostOp::Send the scheduler delivers + unparks),
    // and on close/owner-DOWN `terminate_local`s the device (captured here as a
    // Terminated lifecycle event).
    let _ = host.handle_device_event(
        &mut obs,
        &device_pid.to_erly(),
        SubstrateEvent::Message(etf_term),
    );
}

/// Consume one file mailbox owner into the substrate-neutral request tree.
///
/// Default builds keep the historical detached owner. Selected builds walk
/// the immutable semantic graph directly and never reconstruct a raw DREAM
/// term before the file callback consumes it.
fn file_mailbox_to_etf(term: FileMailboxTerm) -> Result<erly_etf::Term, dreamvm_etf::EtfError> {
    owned_to_etf(term)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use dreamvm_bif_erlang::BifTable;
    use dreamvm_process::ProcessStatus;
    use dreamvm_sched::SchedulerSet;
    use erly_node_substrate::GenCallTag;

    use super::*;

    fn test_reaper(scheduler: &Scheduler) -> DeviceReaper {
        DeviceReaper {
            host_op_tx: scheduler.host_op_sender(),
            pid_gen: scheduler.arc_pid_gen(),
        }
    }

    #[test]
    fn device_mailbox_detach_continues_before_idle_backstop() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime builds");
        let scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("test VM clock");
        let (lifecycle_tx, lifecycle_rx) = std_channel();
        let (device_msg_tx, mut device_msg_rx) = tokio_unbounded_channel();
        let (setup_tx, setup_rx) = std_channel();
        let (park_tx, park_rx) = std_channel();
        let vm = crate::scheduler_runtime::SchedulerRuntime::try_spawn_inner_with_idle_park(
            vec![scheduler],
            runtime.handle().clone(),
            None,
            crate::process_tier::DEFAULT_THREAD_CEILING,
            5_000,
            Some(park_tx),
            move |scheduler, _| {
                let supervisor = scheduler.test_admit_resident(SpawnOpts::default());
                let reaper = test_reaper(scheduler);
                setup_tx
                    .send((
                        supervisor,
                        reaper.host_op_tx.clone(),
                        reaper.pid_gen.clone(),
                    ))
                    .unwrap();
                scheduler.install_file_device_service(Box::new(FileDeviceDriver::new(
                    lifecycle_rx,
                    device_msg_tx,
                    reaper,
                )));
                Ok::<_, std::convert::Infallible>(None)
            },
        )
        .expect("scheduler starts");
        let (supervisor, host_op_tx, pid_gen) =
            setup_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        park_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("scheduler parks");
        let (probe_tx, probe_rx) = std_channel();
        let (published_tx, published_rx) = std_channel();
        let worker_lifecycle = lifecycle_tx.clone();
        let worker = std::thread::spawn(move || {
            let mut substrate = DreamSubstrateTx::with_self_pid(host_op_tx, pid_gen, supervisor);
            let mut observing = DeviceObservingTx {
                inner: &mut substrate,
                lifecycle_tx: &worker_lifecycle,
                publication_wait_probe: Some(probe_tx),
            };
            let device = observing
                .spawn_local(SpawnOptions::default())
                .expect("device publishes");
            published_tx
                .send(device)
                .expect("test observes publication");
        });
        let device_pid = probe_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("device reservation");
        let (published_pid, _mailbox) = published_rx
            .recv_timeout(Duration::from_millis(500))
            .expect("device publication wakes the idle scheduler");
        worker.join().expect("device publication completes");
        assert_eq!(published_pid, device_pid.to_erly());
        park_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("scheduler parks after publication");
        vm.node()
            .send_blocking(
                vm.node().scope_identity(device_pid.clone()),
                Atom::known("device_message"),
            )
            .expect("device message admitted");
        let (received_pid, received) = runtime
            .block_on(async {
                tokio::time::timeout(Duration::from_millis(500), device_msg_rx.recv()).await
            })
            .expect("bounded device detach completes before idle backstop")
            .expect("device message delivered");
        assert_eq!(received_pid, device_pid);
        assert_eq!(
            owned_to_etf(received).expect("device source projects"),
            erly_etf::Term::Atom(Atom::known("device_message"))
        );
        drop(vm);
        drop(lifecycle_tx);
    }

    #[test]
    fn beam_send_reaches_device_while_a_peer_remains_runnable() {
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("test VM clock");
        let (_lifecycle_tx, lifecycle_rx) = std_channel();
        let (device_msg_tx, mut device_msg_rx) = tokio_unbounded_channel();
        let device_pid = scheduler.test_admit_resident(SpawnOpts::default());
        let mut driver =
            FileDeviceDriver::new(lifecycle_rx, device_msg_tx, test_reaper(&scheduler));
        driver.devices.push(device_pid.clone());
        scheduler.install_file_device_service(Box::new(driver));

        let mut spawn_fixture = |fixture: &str, function: &str, args: &[erly_etf::Term]| {
            let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
                .expect("parse committed BEAM fixture");
            let module =
                dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
                    .expect("lower committed BEAM fixture");
            let module = scheduler
                .activate_portable_module(Arc::new(module))
                .expect("activate fixture");
            let function = scheduler.atom_table().intern(function).expect("entry atom");
            let entry = scheduler
                .prepare_selected_direct_entry(function, args)
                .expect("fixture arguments");
            scheduler.spawn_activated_module(module, entry, SpawnOpts::default())
        };
        spawn_fixture(
            "selected_send_destinations",
            "bang",
            &[
                erly_etf::Term::Pid(device_pid.to_erly()),
                erly_etf::Term::Atom(Atom::known("device_message")),
            ],
        );
        let spinner = spawn_fixture("signal_drain_sites", "spin", &[]);
        let mut received = None;
        {
            let mut drive = scheduler.drive_context();
            for _ in 0..128 {
                let _ = drive.run_one();
                if let Ok(message) = device_msg_rx.try_recv() {
                    received = Some(message);
                    break;
                }
            }
        }
        assert!(
            scheduler.is_alive(&spinner),
            "the BEAM peer remains runnable"
        );
        let (received_pid, message) =
            received.expect("local BEAM send reaches the device while busy");
        assert_eq!(received_pid, device_pid);
        assert_eq!(
            owned_to_etf(message).unwrap(),
            erly_etf::Term::Atom(Atom::known("device_message"))
        );
    }

    #[test]
    fn busy_device_yields_to_another_device_with_unread_mail() {
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("test VM clock");
        let first = scheduler.test_admit_resident(SpawnOpts::default());
        let second = scheduler.test_admit_resident(SpawnOpts::default());
        for (pid, value) in [
            (&first, "first_1"),
            (&first, "first_2"),
            (&second, "second_1"),
        ] {
            assert!(
                scheduler
                    .test_deliver_owned_message(pid, OwnedTerm::portable_atom(Atom::known(value)),)
            );
        }
        for _ in 0..128 {
            let _ = scheduler.run_one();
            let first_len = scheduler.test_with_resident(&first, |p| p.inbox.message_len());
            let second_len = scheduler.test_with_resident(&second, |p| p.inbox.message_len());
            if first_len == Some(2) && second_len == Some(1) {
                break;
            }
        }
        assert_eq!(
            scheduler.test_with_resident(&first, |p| p.inbox.message_len()),
            Some(2)
        );
        assert_eq!(
            scheduler.test_with_resident(&second, |p| p.inbox.message_len()),
            Some(1)
        );

        let (_lifecycle_tx, lifecycle_rx) = std_channel();
        let (device_msg_tx, mut device_msg_rx) = tokio_unbounded_channel();
        let mut driver =
            FileDeviceDriver::new(lifecycle_rx, device_msg_tx, test_reaper(&scheduler));
        driver.devices.extend([first.clone(), second.clone()]);
        scheduler.install_file_device_service(Box::new(driver));
        let mut delivered = Vec::new();
        for _ in 0..128 {
            let result = scheduler.run_one();
            while let Ok((pid, message)) = device_msg_rx.try_recv() {
                delivered.push((pid, owned_to_etf(message).expect("device source projects")));
            }
            if delivered.len() == 3 {
                break;
            }
            if matches!(result, dreamvm_sched::RunResult::Drained) {
                assert!(
                    scheduler.has_runnable_work(),
                    "the retained device scan keeps unread mail eligible before idle"
                );
            }
        }
        assert_eq!(
            delivered,
            vec![
                (first.clone(), erly_etf::Term::Atom(Atom::known("first_1"))),
                (second, erly_etf::Term::Atom(Atom::known("second_1"))),
                (first, erly_etf::Term::Atom(Atom::known("first_2"))),
            ]
        );
    }

    #[test]
    fn disconnected_device_service_has_no_resident_identity_and_is_reaped() {
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let (lifecycle_tx, lifecycle_rx) = std_channel::<DeviceLifecycle>();
        let (device_msg_tx, _device_msg_rx) =
            tokio_unbounded_channel::<(DreamPid, FileMailboxTerm)>();
        drop(lifecycle_tx);

        let driver = FileDeviceDriver::new(lifecycle_rx, device_msg_tx, test_reaper(&scheduler));
        let type_name = std::any::type_name::<FileDeviceDriver>();
        let resident_count = scheduler.test_resident_count();
        scheduler.install_file_device_service(Box::new(driver));

        assert_eq!(scheduler.test_resident_count(), resident_count);
        let _ = scheduler.run_one();
        assert_eq!(scheduler.test_resident_count(), resident_count);
        assert_eq!(
            scheduler
                .drive_ledger()
                .attribution(type_name)
                .expect("the service drive is attributed")
                .drives,
            1
        );

        let _ = scheduler.run_one();
        assert_eq!(
            scheduler
                .drive_ledger()
                .attribution(type_name)
                .expect("the closed service retains its diagnostic row")
                .drives,
            1,
            "a disconnected service is removed after its closing drive"
        );
    }

    #[test]
    fn device_reply_to_sibling_waits_for_exact_scheduler_publication() {
        let primary =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let mut schedulers = SchedulerSet::build(primary, 2).into_schedulers();
        let mut owner = schedulers.remove(0);
        let mut caller_home = schedulers.remove(0);

        let (supervised, _supervisor_inbound) = SupervisedFileHost::new();
        let supervisor_pid = owner
            .admit_root_rust_host(
                supervised,
                RootRustHostConfig::new(SpawnOpts::default(), "file_server"),
            )
            .expect("the real file supervisor owns its selected send attachment");
        let caller_pid = caller_home
            .try_test_admit_resident(SpawnOpts::default())
            .expect("caller process capacity");
        caller_home
            .test_with_resident_mut_rescheduled(&caller_pid, |process| {
                process.status = ProcessStatus::Waiting;
            })
            .expect("caller resident");

        let mref = owner
            .vm_identity_domain()
            .mint_ref([41, 0, 0])
            .expect("test reference")
            .to_erly();
        let envelope = GenCallEnvelope {
            from_pid: caller_pid.to_erly(),
            tag: GenCallTag::Mref(mref),
            request: erly_etf::Term::Atom(Atom::from_utf8(b"open").expect("static test atom")),
        };

        let (lifecycle_tx, lifecycle_rx) = std_channel::<DeviceLifecycle>();
        let (device_msg_tx, _device_msg_rx) =
            tokio_unbounded_channel::<(DreamPid, FileMailboxTerm)>();
        let driver = FileDeviceDriver::new(lifecycle_rx, device_msg_tx, test_reaper(&owner));
        owner.install_file_device_service(Box::new(driver));
        let (wait_probe_tx, wait_probe_rx) = std_channel::<DreamPid>();
        let (finished_tx, finished_rx) = std_channel::<ErlPid>();

        let host_op_tx = owner.host_op_sender();
        let pid_gen = owner.arc_pid_gen();
        let worker = std::thread::spawn(move || {
            let mut substrate =
                DreamSubstrateTx::with_self_pid(host_op_tx, pid_gen, supervisor_pid);
            let mut observing = DeviceObservingTx {
                inner: &mut substrate,
                lifecycle_tx: &lifecycle_tx,
                publication_wait_probe: Some(wait_probe_tx),
            };
            let (device_pid, _mailbox) = observing
                .spawn_local(SpawnOptions::default())
                .expect("scheduler publishes the file device");
            observing
                .reply_gen_call(
                    &envelope,
                    erly_etf::Term::Tuple(vec![
                        erly_etf::Term::Atom(Atom::from_utf8(b"ok").expect("static test atom")),
                        erly_etf::Term::Pid(device_pid.clone()),
                    ]),
                )
                .expect("published device reply queues");
            finished_tx
                .send(device_pid)
                .expect("test observes reply production");
        });

        // The probe fires after the move-only reservation has entered the
        // lifecycle channel and immediately before `spawn_local` waits for the
        // scheduler ack. This deterministically reaches the old race window.
        let device_pid = wait_probe_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("device spawn reaches its publication wait");
        assert!(!owner.test_contains_resident(&device_pid));
        assert_eq!(
            owner.test_resident_generation(&device_pid),
            None,
            "the reservation is not yet a published directory generation"
        );

        // A sibling slot cannot observe `{ok, DevicePid}` before the owner
        // scheduler drives the service and publishes the reserved mailbox.
        let _ = caller_home.run_one();
        assert!(
            caller_home
                .test_with_resident(&caller_pid, |process| process.inbox.message_is_empty())
                .expect("caller resident"),
            "the sibling caller cannot observe a pre-publication reply"
        );

        let _ = owner.run_one();
        let replied_pid = finished_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("ack releases reply production");
        assert_eq!(replied_pid, device_pid.to_erly());
        worker.join().expect("device spawn worker");
        assert!(owner.test_contains_resident(&device_pid));
        assert!(
            owner.test_resident_generation(&device_pid).is_some(),
            "the exact directory record precedes the reply"
        );

        // Drain the reply at its source, then at the sibling home. The routed
        // reply can become observable only after the assertions above hold.
        for _ in 0..100 {
            let _ = owner.run_one();
            let _ = caller_home.run_one();
            if caller_home
                .test_with_resident(&caller_pid, |process| process.inbox.message_len())
                .expect("caller resident")
                == 1
            {
                break;
            }
        }
        assert_eq!(
            caller_home
                .test_with_resident(&caller_pid, |process| process.inbox.message_len())
                .expect("caller resident"),
            1,
            "the admitted reply reaches the sibling only after device publication"
        );
    }
}
