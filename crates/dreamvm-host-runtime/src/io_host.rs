//! A supervised OTP group-leader I/O device.
//!
//! Processes send `{io_request, From, ReplyAs, Request}` messages to the device
//! pid. The host decodes each request, passes it to an [`IoSink`], and sends the
//! corresponding `{io_reply, ReplyAs, Reply}` to the caller. The sink runs on
//! the host's Tokio task and should not block.
//! Formatter output crosses the same unicode chardata validation seam as
//! OTP's group leader: `io_lib` can preserve a non-scalar integer from `~tc`,
//! but the device rejects it with `{error, format}` before the sink observes
//! any part of the request.
//!
//! [`SupervisedIoHost::new`] creates the mailbox bridge before a pid is known.
//! After the process is inserted into the scheduler,
//! [`SupervisedIoHost::start`] registers the device and launches its drive task.
//! The task ends when the supervising process exits and closes the bridge.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_etf::dream_to_etf;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_etf::owned_to_etf;
use dreamvm_node_substrate::{DreamSubstrateTx, HostOp, HostOpSender};
use dreamvm_process::{PendingMessage, PendingMessageTracker, PidGenerator, SpawnOpts};
use dreamvm_sched::{RootRustHostConfig, Scheduler};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
use dreamvm_term::Pid as DreamPid;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{OffHeapTerm, Term as DreamTerm};
use erly_io_host_core::{IoHost, IoRequest, IoSink};
use erly_node_substrate::SubstrateEvent;
use erly_symbols::Atom;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::SubstrateWiring;

/// A sink that renders nothing: it discards every [`IoRequest`] without writing
/// to any host fd.
///
/// The default boot path uses this sink so installing the protocol device does
/// not create a second stdout or stderr route. Embedders which want device
/// output can pass their own sink to [`SupervisedIoHost::start`].
pub struct DiscardSink;

impl IoSink for DiscardSink {
    fn handle(&mut self, _req: &IoRequest) {
        // Intentionally empty: the additive device renders nothing.
    }
}

/// A `Box<dyn IoSink>` wrapper that itself implements [`IoSink`] by delegating.
///
/// The erly `IoHost<M, S: IoSink>` is generic over a concrete sink `S`; to let
/// the consumer pass any sink as a trait object (`Box<dyn IoSink>`), we wrap it
/// in this newtype that satisfies the `S: IoSink` bound by forwarding `handle`
/// to the inner boxed sink. (`Box<dyn IoSink>` does not auto-implement
/// `IoSink`, so the bound needs a concrete delegating type.)
struct BoxedSink(Box<dyn IoSink>);

impl IoSink for BoxedSink {
    fn handle(&mut self, req: &IoRequest) {
        self.0.handle(req);
    }
}

/// The `RustProcess` that supervises the `group_leader` io-device drive task.
///
/// Its resident pid is the identity `group_leader` is registered to (the
/// device pid), so inbound `{io_request, ...}` terms land in this process's
/// mailbox; its `RustProcess` implementation forwards each message to the
/// Tokio task. Its lifecycle owns the task's: on exit,
/// `Drop` closes the inbound channel and the drive loop ends.
///
/// Built in two steps: [`Self::new`] returns the host and bridge, then
/// [`Self::start`] receives the pid assigned by typed scheduler admission and
/// launches the drive task.
pub struct SupervisedIoHost {
    /// The inbound bridge to the drive task: each mailbox message (an
    /// `{io_request, ...}` term) is forwarded here.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    inbound_tx: UnboundedSender<PendingMessage<OffHeapTerm>>,
    /// The selected inbound bridge retains the exact mailbox owner until the
    /// drive task consumes it for ETF conversion.
    #[cfg(feature = "term-heap-kernel-migration")]
    inbound_tx: UnboundedSender<PendingMessage<OwnedTerm>>,
    pending: PendingMessageTracker,
}

/// The receiver half of the inbound bridge, returned by
/// [`SupervisedIoHost::new`] and consumed by [`SupervisedIoHost::start`].
///
/// Held by the caller across typed scheduler admission, which moves the
/// [`SupervisedIoHost`] into runtime ownership, so the drive task can launch
/// once the supervisor pid is known.
pub struct IoHostInbound {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    rx: UnboundedReceiver<PendingMessage<OffHeapTerm>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    rx: UnboundedReceiver<PendingMessage<OwnedTerm>>,
}

impl SupervisedIoHost {
    /// Build the inbound bridge and return the supervisor `RustProcess` plus
    /// the inbound receiver.
    ///
    /// No tokio task runs yet: the supervisor pid is not known until typed
    /// scheduler admission publishes the returned `RustProcess`. Call
    /// [`Self::start`] with that pid + the returned [`IoHostInbound`] to launch
    /// the drive task.
    #[must_use]
    pub fn new() -> (Self, IoHostInbound) {
        let (inbound_tx, rx) = unbounded_channel();
        (
            Self {
                inbound_tx,
                pending: PendingMessageTracker::new(),
            },
            IoHostInbound { rx },
        )
    }

    /// Register `group_leader -> supervisor_pid` and launch the drive task.
    ///
    /// `supervisor_pid` is the pid assigned by scheduler admission, the one
    /// with the driven mailbox, so the name binds
    /// where inbound `{io_request, ...}` terms actually land (see the module doc
    /// on the mint-then-Register window). `inbound` is the receiver half from
    /// [`Self::new`].
    ///
    /// `wiring` bundles the three scheduler-side inputs (`host_op_tx` /
    /// `pid_gen` / `atom_table`); the drive task builds its `DreamSubstrateTx`
    /// from them and this fn reuses `host_op_tx` for the authoritative name
    /// registration. `sink` is the consumer's device backend -- the renderer
    /// each decoded io request is handed to (e.g. a stdout writer in production,
    /// a capturing buffer in tests). `runtime` is the tokio handle the drive
    /// task is spawned onto.
    ///
    /// # Panics
    ///
    /// Panics if the literal `group_leader` byte string fails
    /// `Atom::from_utf8` (invalid UTF-8 or over the 255-character OTP atom
    /// cap). Neither holds for this compiled-in literal, so the panic is
    /// unreachable in practice.
    pub fn start(
        supervisor_pid: DreamPid,
        inbound: IoHostInbound,
        wiring: SubstrateWiring,
        sink: Box<dyn IoSink>,
        runtime: &Handle,
    ) {
        let SubstrateWiring {
            host_op_tx,
            pid_gen,
            atom_table,
            // The io device host is push-only (ADR 0015 C10 query hatch unused).
            query_tx: _,
        } = wiring;

        // Bind group_leader -> the supervisor's (real, mailbox-backed) pid
        // FIRST, so it wins the registration race against the host's own
        // register("group_leader", _) (queued later, inside the drive task). A
        // closed channel here means the scheduler is already gone; the host is
        // then inert, the correct degraded behaviour.
        let name = Atom::from_utf8(b"group_leader").expect("static atom 'group_leader'");
        let _ = host_op_tx.send(HostOp::Register {
            name,
            pid: supervisor_pid.clone(),
        });

        let drive_pid = supervisor_pid.clone();
        // P2 exit-to-peers: the supervisor pid was minted before this task
        // starts, so the watcher can exit it abnormally on a panic.
        let exit_route = Some(crate::supervise::HostExitRoute::terminal_producer(
            supervisor_pid,
            host_op_tx.clone(),
        ));
        crate::supervise::spawn_supervised(
            runtime,
            "group_leader",
            exit_route,
            drive(inbound.rx, host_op_tx, pid_gen, atom_table, drive_pid, sink),
        );
    }
}

impl Drop for SupervisedIoHost {
    /// On process exit, drop the inbound sender so the drive task's
    /// `recv().await` returns `None` and the loop ends -- tying the host task's
    /// lifetime to this process (exactly as the code / file hosts).
    fn drop(&mut self) {
        // Dropping `inbound_tx` is the signal; the struct holds the only sender,
        // so this closes the channel.
    }
}

impl dreamvm_rust_process::RustProcess for SupervisedIoHost {
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        Some(self.pending.clone())
    }

    /// Forward an inbound `{io_request, ...}` term to the drive task.
    ///
    /// We do NOT decode here: decoding + the etf conversion belong on the tokio
    /// task, next to the host, so the scheduler thread does the least work. A
    /// send failure means the drive task already ended (the host is shutting
    /// down), so the message is dropped. Returns no inline replies: the reply
    /// path is the `HostOp::Send` channel, not a `handle_message` return.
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

/// Install a supervised group-leader device without changing existing process
/// group leaders or default output routing.
///
/// The device is registered under `group_leader` and uses [`DiscardSink`]. To
/// capture or render device output, construct a [`SupervisedIoHost`] and call
/// [`SupervisedIoHost::start`] with a custom sink instead.
///
/// The returned pid is the device's supervising process. Run at least one
/// scheduler slot after installation to apply the pending name registration.
///
/// `runtime` is the tokio handle the drive task runs on; it must outlive the
/// scheduler and be multi-threaded so the host task makes progress concurrently
/// with the synchronous `run_one` driver.
///
/// # Errors
///
/// Returns a process-admission-capacity error when the VM cannot seat the host.
pub fn install_io_host(
    sched: &mut Scheduler,
    runtime: &Handle,
) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
    let (supervised, inbound) = SupervisedIoHost::new();
    let supervisor_pid = sched
        .admit_root_rust_host(
            supervised,
            RootRustHostConfig::new(SpawnOpts::default(), "io_server"),
        )
        .map_err(crate::unnamed_root_host_error)?;

    crate::finish_root_host_start(sched, &supervisor_pid, |sched| {
        SupervisedIoHost::start(
            supervisor_pid.clone(),
            inbound,
            SubstrateWiring {
                host_op_tx: sched.host_op_sender(),
                pid_gen: sched.arc_pid_gen(),
                atom_table: sched.arc_atom_table(),
                // Push-only device; no authoritative-read hatch (ADR 0015 C10).
                query_tx: None,
            },
            Box::new(DiscardSink),
            runtime,
        );
    });

    Ok(supervisor_pid)
}

/// The tokio drive loop: owns the erly `IoHost` + the `DreamSubstrateTx`,
/// renders each inbound `{io_request, ...}` to the sink, and replies via the
/// substrate.
///
/// Runs until the inbound channel closes (the supervisor dropped its sender on
/// exit). The transmitter is bound to the resident supervisor pid before
/// `IoHost::with_substrate` creates its erly-side identity and issues the host's
/// own `register("group_leader", _)` (the duplicate registration that loses to
/// the supervisor's earlier one -- see the module doc).
async fn drive(
    #[cfg(not(feature = "term-heap-kernel-migration"))] mut inbound_rx: UnboundedReceiver<
        PendingMessage<OffHeapTerm>,
    >,
    #[cfg(feature = "term-heap-kernel-migration")] mut inbound_rx: UnboundedReceiver<
        PendingMessage<OwnedTerm>,
    >,
    host_op_tx: HostOpSender,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    supervisor_pid: DreamPid,
    sink: Box<dyn IoSink>,
) {
    let mut tx = DreamSubstrateTx::with_resident_bootstrap_pid(
        host_op_tx,
        pid_gen,
        Arc::clone(&atom_table),
        supervisor_pid,
    );

    // with_substrate binds the existing resident supervisor pid and queues its
    // own idempotent register("group_leader", _). The transmitter remains
    // bound to the resident supervisor pid, so
    // outbound io replies pass the scheduler's ordinary-sender liveness check.
    // If construction fails (a closed HostOp channel, or the name already
    // taken), there is nothing to drive; end the task.
    let mut host = match IoHost::<_, BoxedSink>::with_substrate(&mut tx, BoxedSink(sink)) {
        Ok(host) => host,
        Err(_) => return,
    };

    while let Some(dream_term) = inbound_rx.recv().await {
        let dream_term = dream_term.into_inner();
        // Convert the DREAM mailbox term to erly's etf::Term. A term that does
        // not convert is dropped (a non-io_request info message gets no reply).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let Ok(etf_term) = dream_to_etf(dream_term.as_term()) else {
            continue;
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        let Ok(etf_term) = owned_to_etf(dream_term) else {
            continue;
        };

        // The io protocol is a plain `!` message: feed it as
        // SubstrateEvent::Message. handle_event decodes the {io_request, ...}
        // envelope, renders to the sink, and calls tx.send -> HostOp::Send
        // { from: device_pid }, which C2 delivers {io_reply, MRef, Reply} into
        // the caller's mailbox. An Err here is only a closed HostOp channel
        // (scheduler gone); the next recv() will then also fail and end the
        // loop, so we simply continue.
        let _ = host.handle_event(&mut tx, SubstrateEvent::Message(etf_term));
    }
}
