//! The `file_server_2` drive task + supervisor (ADR 0015 C3) and the
//! `file_io_server` streaming-device drive (Chain-A).
//!
//! This is the C3 half of the `NodeSubstrate`-over-`ProcessTable` seam: it
//! wires erly's [`erly_file_host_core::FileHost`] (the substrate-generic
//! `file_server_2` host) onto DREAM's [`dreamvm_node_substrate::DreamSubstrateTx`]
//! so a DREAM-local `gen_server:call(file_server_2, Req)` round-trips.
//!
//! # The shape (and why)
//!
//! The erly `FileHost` is NOT a [`dreamvm_rust_process::RustProcess`]; its
//! SUPERVISOR is. The split mirrors `SupervisedPgHost`:
//!
//! - [`SupervisedFileHost`] -- a `RustProcess` whose `ProcessTable` pid is the
//!   one `file_server_2` resolves to. A DREAM caller's
//!   `gen_server:call(file_server_2, Req)` resolves the name via
//!   `whereis_name` to this pid and `ProcessTable::send`s the
//!   `{'$gen_call', {From, Tag}, Req}` envelope into this process's mailbox.
//!   The scheduler drives the mailbox through `RustProcessHost::drive`, which
//!   calls [`SupervisedFileHost::handle_message`]; that forwards the raw
//!   envelope term to the tokio drive task. On exit, `Drop` closes the inbound
//!   channel so the task ends (lifecycle tie, exactly as `SupervisedPgHost`).
//!
//! - The tokio drive task ([`drive`], private) -- owns the erly `FileHost` and
//!   a [`DreamSubstrateTx`]. It `recv().await`s each inbound envelope term,
//!   decodes it with `erly_node_substrate::GenCallEnvelope::try_from_term`
//!   (handling BOTH the bare-`Mref` and `[alias | Mref]` tag shapes -- never
//!   hand-rolled), lifts it to `SubstrateEvent::GenCall`, and calls
//!   `FileHost::handle_event(&mut tx, ev)`. The host serves the fs op on this
//!   tokio task (so the `std::fs` call never blocks the scheduler thread, the
//!   `Handle::block_on` ban) and calls `tx.reply_gen_call(envelope, reply)`,
//!   which pushes `HostOp::Reply { from: server_pid, to: caller_pid, ... }` onto the
//!   scheduler's `HostOp` channel. C2's `drain_host_ops` delivers `{Tag, Reply}`
//!   into the caller's mailbox and unparks it; the parked
//!   `receive {Tag, Reply}` re-runs.
//!
//! # The streaming device (Chain-A): `{open, Name, Modes}` -> a device pid
//!
//! OTP's `file_server_2` answers `{open, Name, ModeList}` by spawning a
//! `file_io_server` process (a distinct pid that owns one open file handle) and
//! replying `{ok, DevicePid}`; the caller (`file:read/2`, `file:read_line/1`,
//! `io:get_line/2`, the `file:path_consult/2` / `file:consult/1` stack) then
//! drives that pid with `{io_request, From, ReplyAs, Req}` /
//! `{file_request, ...}` and matches `{io_reply, ReplyAs, Reply}`.
//!
//! In erly's sans-io substrate model the device is a *normal local pid* and the
//! [`FileHost`] owns the device state behind it; the host has no per-process
//! driver of its own, so the consumer's drive loop must read each device pid's
//! mailbox and route the messages back through
//! [`FileHost::handle_device_event`]. That routing is the DREAM-side gap this
//! module closes, and the reason `{open, ...}` previously hung.
//!
//! The shape:
//!
//! - `open_device` (inside the host's `handle_event`) mints the device pid via
//!   `substrate.spawn_local()`. In DREAM that mints a node-valid pid from the
//!   shared [`PidGenerator`] but allocates **no** `ProcessTable` slot -- so a
//!   caller's `{io_request, ...}` to the bare pid would be dropped. The drive
//!   task therefore serves `handle_event` through a [`DeviceObservingTx`]
//!   wrapper that delegates every op to the real [`DreamSubstrateTx`] but
//!   captures each `spawn_local` (device birth) and each `terminate_local`
//!   (device death) onto a lifecycle channel.
//!
//! - [`FileDeviceDriver`] -- a second installed [`DriveRustProcess`] that runs
//!   each scheduler slot under `&mut ProcessTable`. It (1) drains the lifecycle
//!   channel and creates a real mailbox slot at each new device pid
//!   (`ProcessTable::install_migrated` with a fresh [`Process`]), so caller
//!   `{io_request, ...}` sends land; (2) drains each live device pid's mailbox
//!   and ships every message to the tokio drive task over `device_msg_tx`; (3)
//!   forgets device pids the table no longer owns (the host's `terminate_local`
//!   already reclaimed the slot via `HostOp::TerminateLocal`).
//!
//! - Back on the tokio task, each `(device_pid, message)` is converted to
//!   `erly_etf` and routed through `host.handle_device_event(&mut tx,
//!   &device_pid, SubstrateEvent::Message(msg))`. The host serves the
//!   `io_request` / `file_request` against the open handle and `substrate.send`s
//!   `{io_reply, ...}` / `{file_reply, ...}` back to the request's `From` (a
//!   `HostOp::Send` the scheduler's `drain_host_ops` delivers + unparks). On
//!   `close` / owner-DOWN the host `terminate_local`s the device pid; the driver
//!   then forgets it on the next slot.
//!
//! ## Ordering (why the slot exists before the caller sends)
//!
//! `open_device` runs `spawn_local` (birth announced) *before* the host's
//! `reply_gen_call` queues the `{ok, DevicePid}` `HostOp::Reply`. Both land in
//! their channels in that order on the tokio task. In the scheduler slot that
//! drains the reply (unparking the caller), `drive_rust_hosts` runs immediately
//! after `drain_host_ops` and before `pool.dequeue`, so [`FileDeviceDriver`]
//! creates the device slot in the same slot prologue -- before the unparked
//! caller runs and sends its first `{io_request, ...}`.
//!
//! # Why an inbound channel and not the scheduler reading the host's mailbox
//!
//! `ProcessTable` is owned by the scheduler thread by value (ADR 0014); the
//! tokio task cannot hold `&mut ProcessTable`, so it cannot read a mailbox.
//! The inbound envelope therefore crosses scheduler -> tokio over a
//! `tokio::sync::mpsc` the drive loop `recv().await`s -- the mirror of the
//! outbound `HostOp` `std::sync::mpsc` the scheduler drains. The supervisor's
//! `RustProcess::handle_message` is the scheduler-side push end of that bridge.
//! The device mailbox messages cross the same way, over a second
//! scheduler -> tokio channel the drive loop selects on alongside the envelopes.
//!
//! # Construction order + the mint-then-Register window
//!
//! `file_server_2`'s name must be bound to the SUPERVISOR's pid (the one with
//! the driven mailbox), not the host's internally-minted self-pid. The
//! supervisor pid is only known after `dreamvm_rust_process::spawn_rust_process`
//! registers the process, so construction is two steps:
//!
//! 1. [`SupervisedFileHost::new`] builds the inbound channel and returns the
//!    `RustProcess` plus a [`FileHostInbound`] (the receiver half). Pass the
//!    `RustProcess` to `spawn_rust_process` to get the supervisor pid.
//! 2. [`SupervisedFileHost::start`] takes that pid + the [`FileHostInbound`],
//!    pushes a `HostOp::Register { file_server_2 -> supervisor_pid }`, spawns
//!    the tokio drive task, and returns the [`FileDeviceDriver`] the caller
//!    installs into the scheduler.
//!
//! Inside `start`, the drive task's `FileHost::with_substrate` issues the
//! host's OWN `spawn_local_named("file_server_2", _)`, which queues a SECOND
//! `HostOp::Register` to the host's minted self-pid. That one loses: it is
//! pushed AFTER `start`'s register, so C2's `register_name` returns
//! `Err(AlreadyRegistered)` for the duplicate and `apply_host_op` drops it.
//! The name stays bound to the supervisor. Both registers drain at the next
//! slot boundary, after the supervisor pid already exists in the table, so a
//! caller send that beats the drain simply finds the name unregistered (the
//! `gen_server` monitor fires `noproc`, BEAM-faithful); once the drain runs,
//! every subsequent call resolves the name to the live supervisor pid. Boot
//! registers the host before user code runs, so the register drains first in
//! practice.

use std::sync::Arc;
use std::sync::mpsc::{
    Receiver as StdReceiver, Sender as StdSender, TryRecvError, channel as std_channel,
};

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::dream_to_etf;
use dreamvm_node_substrate::{DreamSubstrateTx, HostMailbox, HostOp, HostOpSender};
use dreamvm_process::{
    PendingMessage, PendingMessageTracker, PidGenerator, Process, ProcessTable, SpawnOpts,
};
use dreamvm_rust_process::{DriveRustProcess, spawn_rust_process, take_native_message};
use dreamvm_sched::Scheduler;
use dreamvm_term::Term as DreamTerm;
use erly_file_host_core::{FileHost, FileHostConfig, FileRoot};
use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions, SpawnResponse,
    SubstrateEvent,
};
use erly_symbols::{Atom, MonitorTarget, Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{
    UnboundedReceiver, UnboundedSender, unbounded_channel as tokio_unbounded_channel,
};

/// The `RustProcess` that supervises the `file_server_2` drive task.
///
/// Its `ProcessTable` pid is the identity `file_server_2` is registered to, so
/// inbound `'$gen_call'` envelopes land in this process's mailbox; the
/// `RustProcess` implementation forwards each message to the Tokio task. Its
/// lifecycle owns the task's: on exit, `Drop` closes the
/// inbound channel and the drive loop ends.
///
/// Built in two steps -- [`Self::new`] (before `spawn_rust_process`, to obtain
/// the supervisor pid) then [`Self::start`] (after, to register the name and
/// launch the drive task). See the module doc on construction order.
pub struct SupervisedFileHost {
    /// The inbound bridge to the drive task: each mailbox message (a
    /// `'$gen_call'` envelope, as a DREAM term) is forwarded here.
    inbound_tx: UnboundedSender<PendingMessage<dreamvm_term::OffHeapTerm>>,
    pending: PendingMessageTracker,
}

/// The receiver half of the inbound bridge, returned by
/// [`SupervisedFileHost::new`] and consumed by [`SupervisedFileHost::start`].
///
/// Held by the caller across the `spawn_rust_process` call (which moves the
/// [`SupervisedFileHost`] into the process table) so the drive task can be
/// launched once the supervisor pid is known.
pub struct FileHostInbound {
    rx: UnboundedReceiver<PendingMessage<dreamvm_term::OffHeapTerm>>,
}

/// The scheduler-side wiring a [`SupervisedFileHost`] needs to talk to the
/// `ProcessTable`: the three inputs `DreamSubstrateTx::new` takes, in one
/// bundle. The drive task builds its `DreamSubstrateTx` from these, and
/// [`SupervisedFileHost::start`] reuses `host_op_tx` to push the authoritative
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
    /// The scheduler's authoritative-read query sender (ADR 0015 C10), or `None`
    /// for a push-only host.
    ///
    /// `Some(sched.substrate_query_sender())` for the global host: its
    /// `DreamSubstrateTx` is built with `with_query` so `is_process_alive` /
    /// `whereis` round-trip to the scheduler drain for an authoritative answer.
    /// `None` for the file / code / io hosts, which answer reads from the Tx's
    /// own-name snapshot (the push-only path).
    pub query_tx: Option<StdSender<dreamvm_node_substrate::SubstrateQuery>>,
}

impl SupervisedFileHost {
    /// Build the inbound bridge and return the supervisor `RustProcess` plus
    /// the inbound receiver.
    ///
    /// No tokio task runs yet: the supervisor pid is not known until
    /// `spawn_rust_process` registers the returned `RustProcess`. Call
    /// [`Self::start`] with that pid + the returned [`FileHostInbound`] to
    /// launch the drive task.
    #[must_use]
    pub fn new() -> (Self, FileHostInbound) {
        let (inbound_tx, rx) = tokio_unbounded_channel();
        (
            Self {
                inbound_tx,
                pending: PendingMessageTracker::new(),
            },
            FileHostInbound { rx },
        )
    }

    /// Register `file_server_2 -> supervisor_pid`, launch the drive task, and
    /// return the [`FileDeviceDriver`] to install into the scheduler.
    ///
    /// `supervisor_pid` is the pid `spawn_rust_process` registered the
    /// `RustProcess` under -- the one with the driven mailbox, so the name
    /// binds to where inbound envelopes actually land (see the module doc on
    /// the mint-then-Register window). `inbound` is the receiver half from
    /// [`Self::new`].
    ///
    /// `wiring` bundles the three scheduler-side inputs (`host_op_tx` /
    /// `pid_gen` / `atom_table`); the drive task builds its `DreamSubstrateTx`
    /// from them and this fn reuses `host_op_tx` for the authoritative name
    /// registration. `root` is the sandbox the host serves files from; `config`
    /// gates writes (`FileHostConfig::default()` is read-only). `runtime` is the
    /// tokio handle the drive task is spawned onto.
    ///
    /// The returned [`FileDeviceDriver`] MUST be installed into the same
    /// scheduler (`Scheduler::install_rust_host`) for the `{open, ...}`
    /// streaming-device path to work: it is the per-slot driver that gives each
    /// spawned device pid a `ProcessTable` mailbox and routes its
    /// `io_request`s back to the host. Without it the whole-file ops still work
    /// but a `file:open/2` -> device-pid caller hangs.
    #[must_use]
    pub fn start(
        supervisor_pid: ErlPid,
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
            // The file host is push-only: it answers reads from the Tx snapshot,
            // so the authoritative-read query channel (ADR 0015 C10) is ignored.
            query_tx: _,
        } = wiring;

        // Bind file_server_2 -> the supervisor's (real, mailbox-backed) pid
        // FIRST, so it wins the registration race against the host's own
        // spawn_local_named (queued later, inside the drive task). A closed
        // channel here means the scheduler is already gone; the host is then
        // inert, the correct degraded behaviour.
        let name = Atom::from_utf8(b"file_server_2").expect("static atom 'file_server_2'");
        let _ = host_op_tx.send(HostOp::Register {
            name,
            pid: supervisor_pid.clone(),
        });

        // The two device-drive bridges (see the module doc on the streaming
        // device): births/deaths flow scheduler-bound over a std mpsc the driver
        // drains; device mailbox messages flow tokio-bound over an unbounded
        // tokio channel the drive task selects on alongside the envelopes.
        let (lifecycle_tx, lifecycle_rx) = std_channel::<DeviceLifecycle>();
        let (device_msg_tx, device_msg_rx) =
            tokio_unbounded_channel::<(ErlPid, dreamvm_term::OffHeapTerm)>();

        // P2 exit-to-peers: the supervisor pid was minted (spawn_rust_process)
        // before this task starts, so the watcher can exit it abnormally on a
        // panic. Clone the pid + host-op channel for the route before both are
        // moved into `drive` / the device driver below.
        let exit_route = Some(crate::supervise::HostExitRoute {
            pid: supervisor_pid.clone(),
            host_op_tx: host_op_tx.clone(),
        });
        crate::supervise::spawn_supervised(
            runtime,
            "file_server_2",
            exit_route,
            drive(
                inbound.rx,
                device_msg_rx,
                lifecycle_tx,
                host_op_tx,
                pid_gen,
                atom_table,
                root,
                config,
            ),
        );

        FileDeviceDriver::new(supervisor_pid, lifecycle_rx, device_msg_tx)
    }
}

/// Boot `file_server_2` into a live [`Scheduler`] end-to-end (ADR 0015 host seam).
///
/// Performs the full `SupervisedFileHost::new` -> `spawn_rust_process` ->
/// [`SupervisedFileHost::start`] -> `Scheduler::install_rust_host` sequence so a
/// booted scheduler has a `file_server_2` that actually serves
/// `gen_server:call(file_server_2, Req)` under the normal `run_one` loop, AND
/// installs the [`FileDeviceDriver`] so the `{open, ...}` streaming-device path
/// works (a `file:open/2` -> device-pid caller can `file:read/2` /
/// `file:read_line/1` / `io:get_line/2` against the returned pid). The
/// scheduler drives the supervisor's mailbox each slot (its `drive_rust_hosts`
/// pass), forwarding each inbound `'$gen_call'` envelope to the drive task, and
/// drives the device driver each slot, which gives each spawned device pid a
/// mailbox and routes its `io_request`s to the host.
///
/// This closes the Chain-A `file_server_2` gate end-to-end: before it, the host
/// adapter existed and round-tripped whole-file ops, but `{open, ...}` decoded
/// to a device pid the caller could not drive.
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
/// Returns a process-limit error when the VM has no slot for the host.
pub fn install_file_server_2(
    sched: &mut Scheduler,
    root: FileRoot,
    config: FileHostConfig,
    runtime: &Handle,
) -> Result<ErlPid, dreamvm_process::SpawnLimitError> {
    let (supervised, inbound) = SupervisedFileHost::new();
    let (supervisor_pid, host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut())?;

    let device_driver = SupervisedFileHost::start(
        supervisor_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            // Push-only host: answers reads from the Tx snapshot (ADR 0015 C10).
            query_tx: None,
        },
        root,
        config,
        runtime,
    );

    sched.install_rust_host(Box::new(host), "file_server");
    // The device driver runs each slot alongside the supervisor: it owns the
    // device-pid mailbox creation + io_request routing the streaming path needs.
    sched.install_rust_host(Box::new(device_driver), "device_driver");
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

    /// Forward an inbound `'$gen_call'` envelope to the drive task.
    ///
    /// `msg` is the raw mailbox term a DREAM caller's `gen_server:call`
    /// delivered (`{'$gen_call', {From, Tag}, Request}`). We do NOT decode it
    /// here: decoding (and the etf conversion) belongs on the tokio task, next
    /// to the host, so the scheduler thread does the least work. A send failure
    /// means the drive task already ended (the host is shutting down), so the
    /// message is dropped -- BEAM-faithful (`gen_server:call` to a dead server
    /// fires the caller's monitor `noproc`). Returns no inline replies: the
    /// reply path is the `HostOp::Reply` channel, not a `handle_message` return.
    fn handle_message(&mut self, msg: DreamTerm) -> Vec<DreamTerm> {
        let _ = self
            .inbound_tx
            .send(self.pending.track(dreamvm_term::OffHeapTerm::detach(&msg)));
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// Streaming-device drive (Chain-A)
// ---------------------------------------------------------------------------

/// A device-pid lifecycle event captured by [`DeviceObservingTx`] and replayed
/// to [`FileDeviceDriver`] over the lifecycle channel.
///
/// The driver creates a `ProcessTable` mailbox slot for a `Spawned` pid (so
/// caller `{io_request, ...}` sends land) and stops tracking a `Terminated` pid
/// (the host's `terminate_local` already queued the slot reclamation via
/// `HostOp::TerminateLocal`).
enum DeviceLifecycle {
    /// A device pid was just `spawn_local`'d by `open_device`.
    Spawned(ErlPid),
    /// A device pid was just `terminate_local`'d (close / owner-DOWN).
    Terminated(ErlPid),
}

/// The per-slot driver for `file_io_server` streaming devices.
///
/// Installed into the scheduler alongside the [`SupervisedFileHost`] supervisor
/// (`Scheduler::install_rust_host`), it runs each `run_one` slot under
/// `&mut ProcessTable` and:
///
/// 1. Drains the lifecycle channel: each newly `spawn_local`'d device pid gets a
///    real mailbox slot via [`ProcessTable::install_migrated`] (a bare
///    [`Process`]), so a caller's `{io_request, From, ReplyAs, Req}` to the
///    device pid is enqueued rather than dropped. A `Terminated` event removes
///    the pid from the tracked set.
/// 2. Drains every tracked device pid's mailbox and ships each message to the
///    tokio drive task over `device_msg_tx`, where `handle_device_event` serves
///    it against the open handle.
/// 3. Forgets any tracked pid the table no longer owns (the host's
///    `terminate_local` reclaimed the slot through `HostOp::TerminateLocal`).
///
/// Unlike a `RustProcessHost`, this driver has no process identity of its own;
/// its [`DriveRustProcess::pid`] reports the supervisor pid (a stable,
/// non-load-bearing identity -- the scheduler's `drive_rust_hosts` never reads
/// it). Its [`DriveRustProcess::is_closed`] tracks the drive task: when the
/// supervisor exits and the task ends, the task drops its lifecycle sender, the
/// channel disconnects, and the driver reports closed (the scheduler then reaps
/// it; any straggler device slots were already reclaimed by the host's
/// `terminate_local`s).
pub struct FileDeviceDriver {
    /// The supervisor pid, reported as this driver's identity (non-load-bearing).
    supervisor_pid: ErlPid,
    /// Device births/deaths from the tokio drive task's [`DeviceObservingTx`].
    lifecycle_rx: StdReceiver<DeviceLifecycle>,
    /// The tokio-bound channel device mailbox messages are shipped on.
    device_msg_tx: UnboundedSender<(ErlPid, dreamvm_term::OffHeapTerm)>,
    /// The device pids with a live mailbox slot this driver drains each slot.
    devices: Vec<ErlPid>,
    /// Set once the lifecycle channel disconnects (the drive task ended).
    closed: bool,
}

impl FileDeviceDriver {
    fn new(
        supervisor_pid: ErlPid,
        lifecycle_rx: StdReceiver<DeviceLifecycle>,
        device_msg_tx: UnboundedSender<(ErlPid, dreamvm_term::OffHeapTerm)>,
    ) -> Self {
        Self {
            supervisor_pid,
            lifecycle_rx,
            device_msg_tx,
            devices: Vec::new(),
            closed: false,
        }
    }

    /// Drain any pending births/deaths into the tracked device set, creating a
    /// mailbox slot for each new device pid.
    fn apply_lifecycle(&mut self, table: &mut ProcessTable) {
        loop {
            match self.lifecycle_rx.try_recv() {
                Ok(DeviceLifecycle::Spawned(pid)) => {
                    // Give the host-minted device pid a real mailbox slot so a
                    // caller's `{io_request, ...}` lands. The pid came from the
                    // SAME `PidGenerator` the table spawns from (ADR 0015 C6), so
                    // it is unique and node-valid; `install_migrated` seats a
                    // bare `Process` at exactly that pid.
                    if !table.owns(&pid) {
                        let defaults = table.spawn_defaults().get();
                        let process = Process::new_with_defaults(
                            dreamvm_term::Pid::new(pid.clone()),
                            SpawnOpts::default(),
                            &defaults,
                        );
                        table.install_migrated(pid.clone(), process);
                    }
                    if !self.devices.contains(&pid) {
                        self.devices.push(pid);
                    }
                }
                Ok(DeviceLifecycle::Terminated(pid)) => {
                    self.devices.retain(|p| p != &pid);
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

impl DriveRustProcess for FileDeviceDriver {
    fn pid(&self) -> &ErlPid {
        &self.supervisor_pid
    }

    fn type_name(&self) -> &'static str {
        // Diagnostic type key for the R3 drive ledger (`DriveRustProcess::type_name`).
        std::any::type_name::<Self>()
    }

    fn drive(&mut self, table: &mut ProcessTable) -> dreamvm_rust_process::DriveOutcome {
        self.apply_lifecycle(table);

        // Drain each live device pid's mailbox and ship every message to the
        // tokio drive task, where `handle_device_event` serves it. Forget a pid
        // the table no longer owns (the host `terminate_local`'d it on close /
        // owner-DOWN and the scheduler reclaimed the slot). Count each forwarded
        // message as the driver's reduction work for the R3 ledger.
        let mut messages: u32 = 0;
        let mut still_live = Vec::with_capacity(self.devices.len());
        for pid in std::mem::take(&mut self.devices) {
            if table.get(&pid).is_none() {
                // Slot gone (terminated): drop the pid.
                continue;
            }
            while let Some(msg) = take_native_message(table, &pid) {
                // A closed device_msg channel means the drive task ended; stop
                // draining (the next slot's apply_lifecycle sees the disconnect
                // and marks us closed).
                if self
                    .device_msg_tx
                    .send((pid.clone(), dreamvm_term::OffHeapTerm::detach(&msg)))
                    .is_err()
                {
                    self.closed = true;
                    break;
                }
                messages = messages.saturating_add(1);
            }
            still_live.push(pid);
        }
        self.devices = still_live;
        dreamvm_rust_process::DriveOutcome {
            messages,
            fatal_exit: None,
        }
    }

    fn exit(&mut self, _reason: DreamTerm) -> dreamvm_rust_process::ExitDisposition {
        // The gen_server host carrying the same supervisor pid owns callback
        // reason delivery. Reap this companion device driver with it; dropping
        // the boxed driver closes its tokio-bound sender.
        self.closed = true;
        dreamvm_rust_process::ExitDisposition::Immediate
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
/// through this wrapper so the ONE op that needs scheduler-side follow-up --
/// `open_device`'s `spawn_local` (a device birth) and the device teardown's
/// `terminate_local` (a death) -- is observed and forwarded over `lifecycle_tx`.
/// Every other op delegates verbatim to the inner `DreamSubstrateTx`.
///
/// `spawn_local` is the precise discriminator: the host's OWN self-pid is minted
/// via `spawn_local_named` (the registered `file_server_2`), so an unnamed
/// `spawn_local` is always a device pid.
struct DeviceObservingTx<'a> {
    inner: &'a mut DreamSubstrateTx,
    lifecycle_tx: StdSender<DeviceLifecycle>,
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
        let (pid, mailbox) = self.inner.spawn_local(options)?;
        // A bare `spawn_local` is a device pid (the host's self-pid uses
        // `spawn_local_named`). Announce the birth so the driver gives it a slot.
        let _ = self
            .lifecycle_tx
            .send(DeviceLifecycle::Spawned(pid.clone()));
        Ok((pid, mailbox))
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        // The host's self-pid: NOT a device, so it is not announced.
        self.inner.spawn_local_named(name, options)
    }

    fn terminate_local(&mut self, pid: &ErlPid) {
        // A device teardown: tell the driver to stop tracking it. The inner Tx
        // queues the `HostOp::TerminateLocal` that reclaims the slot.
        let _ = self
            .lifecycle_tx
            .send(DeviceLifecycle::Terminated(pid.clone()));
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
/// exit). Construction calls `FileHost::with_substrate`, which issues the host's
/// own `spawn_local_named("file_server_2", _)` (the duplicate registration that
/// loses to the supervisor's -- see the module doc).
///
/// The loop `select!`s over two scheduler -> tokio channels:
/// - `inbound_rx` -- `'$gen_call'` envelopes (whole-file ops + `{open, ...}`).
///   Served through [`DeviceObservingTx`] so an `{open, ...}` device spawn is
///   observed and forwarded to [`FileDeviceDriver`].
/// - `device_msg_rx` -- `(device_pid, message)` pairs the device driver drained
///   from each device pid's mailbox. Routed through
///   `FileHost::handle_device_event` (also through the observing Tx, so a
///   device teardown's `terminate_local` is observed).
#[allow(clippy::too_many_arguments)]
async fn drive(
    mut inbound_rx: UnboundedReceiver<PendingMessage<dreamvm_term::OffHeapTerm>>,
    mut device_msg_rx: UnboundedReceiver<(ErlPid, dreamvm_term::OffHeapTerm)>,
    lifecycle_tx: StdSender<DeviceLifecycle>,
    host_op_tx: HostOpSender,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    root: FileRoot,
    config: FileHostConfig,
) {
    let mut tx = DreamSubstrateTx::new(host_op_tx, pid_gen, Arc::clone(&atom_table));

    // with_substrate mints the host's self-pid and queues its own
    // HostOp::Register for file_server_2 (which loses to the supervisor's
    // earlier one). Served through the observing wrapper so the host's
    // self-pid (a spawn_local_named, NOT a device) is not mistaken for a device.
    let mut host = {
        let mut obs = DeviceObservingTx {
            inner: &mut tx,
            lifecycle_tx: lifecycle_tx.clone(),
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
                    // `lifecycle_tx` here disconnects the driver's channel,
                    // which marks the FileDeviceDriver closed on its next slot.
                    return;
                };
                let dream_term = dream_term.into_inner();
                serve_gen_call(
                    &mut host,
                    &mut tx,
                    &lifecycle_tx,
                    &atom_table,
                    dream_term.as_term(),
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
                    dream_term.as_term(),
                );
            }
        }
    }
}

/// Decode one `'$gen_call'` envelope and serve it via `handle_event` (through
/// the observing Tx so an `{open, ...}` device spawn is captured).
fn serve_gen_call(
    host: &mut FileHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    lifecycle_tx: &StdSender<DeviceLifecycle>,
    atom_table: &AtomTable,
    dream_term: &DreamTerm,
) {
    // Convert the DREAM mailbox term to erly's etf::Term, then decode the
    // '$gen_call' envelope. A term that does not convert, or is not a gen_call
    // shape, is dropped (the host's gen_server default clause).
    let Ok(etf_term) = dream_to_etf(dream_term, atom_table) else {
        return;
    };
    let Some(envelope) = GenCallEnvelope::try_from_term(&etf_term) else {
        return;
    };
    let mut obs = DeviceObservingTx {
        inner: tx,
        lifecycle_tx: lifecycle_tx.clone(),
    };
    // handle_event serves the op (whole-file directly, `{open, ...}` by spawning
    // a device pid + replying `{ok, DevicePid}`). An Err is only a closed HostOp
    // channel (scheduler gone); the next recv() will also fail and end the loop.
    let _ = host.handle_event(&mut obs, SubstrateEvent::GenCall { envelope });
}

/// Route one device-pid mailbox message through `handle_device_event` (through
/// the observing Tx so a `close` teardown's `terminate_local` is captured).
fn serve_device_message(
    host: &mut FileHost<HostMailbox>,
    tx: &mut DreamSubstrateTx,
    lifecycle_tx: &StdSender<DeviceLifecycle>,
    atom_table: &AtomTable,
    device_pid: &ErlPid,
    dream_term: &DreamTerm,
) {
    // The message is a raw mailbox term a caller sent to the device pid
    // (`{io_request, From, ReplyAs, Req}` / `{file_request, ...}`). Convert to
    // etf and lift to a Message event; a non-convertible term is dropped (the
    // device's server_loop catch-all).
    let Ok(etf_term) = dream_to_etf(dream_term, atom_table) else {
        return;
    };
    let mut obs = DeviceObservingTx {
        inner: tx,
        lifecycle_tx: lifecycle_tx.clone(),
    };
    // handle_device_event decodes the request, serves it against the open
    // handle, `substrate.send`s the `{io_reply, ...}` / `{file_reply, ...}` back
    // to the request's From (a HostOp::Send the scheduler delivers + unparks),
    // and on close/owner-DOWN `terminate_local`s the device (captured here as a
    // Terminated lifecycle event).
    let _ = host.handle_device_event(&mut obs, device_pid, SubstrateEvent::Message(etf_term));
}
