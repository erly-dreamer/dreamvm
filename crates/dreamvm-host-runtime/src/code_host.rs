//! VM-local query host for OTP's registered `code_server` process.
//!
//! [`SupervisedCodeHost`] forwards scheduler-owned mailbox messages to a Tokio
//! drive task backed by [`erly_code_host_core::CodeHost`]. The host answers
//! `get_object_code` and `all_loaded` through both gen-server calls and OTP's
//! internal `{code_call, Caller, Request}` protocol. Its data is a snapshot of
//! DREAM's authoritative code server, so these operations are in-memory reads.
//!
//! # Loading stays scheduler-owned
//!
//! This host does not create a second module-loading path. `load_binary`,
//! `ensure_loaded`, deletion, purge, `on_load`, lowering, and dispatch-table
//! publication remain in the scheduler-owned code service. Those operations
//! require mutable VM state and are already exposed through the ordinary
//! `code:*` implementation. Likewise, OTP's `is_loaded` path is a direct table
//! lookup rather than a `code_server` request, so it is not decoded here.
//!
//! Dropping the registered host closes its inbound channel and ends the drive
//! task. Replies return through the normal host-operation lane and wake the
//! original caller.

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
use erly_code_host_core::{CodeHost, ModuleEntry};
use erly_node_substrate::{GenCallEnvelope, SubstrateEvent};
use erly_symbols::Atom;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::SubstrateWiring;

/// The `RustProcess` that supervises the `code_server` query-host drive task.
///
/// Its resident pid is the identity `code_server` is registered to, so
/// inbound `'$gen_call'` / `{code_call, ...}` terms land in this process's
/// mailbox; its `RustProcess` implementation forwards each message to the
/// Tokio task. Its lifecycle owns the task's: on exit,
/// `Drop` closes the inbound channel and the drive loop ends.
///
/// Built in two steps: [`Self::new`] returns the host and bridge, then
/// [`Self::start`] receives the pid assigned by typed scheduler admission and
/// launches the drive task.
pub struct SupervisedCodeHost {
    /// The inbound bridge to the drive task: each mailbox message (a
    /// `'$gen_call'` envelope or a `{code_call, ...}` term) is forwarded here.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    inbound_tx: UnboundedSender<PendingMessage<OffHeapTerm>>,
    /// The selected inbound bridge retains the exact mailbox owner until the
    /// drive task consumes it for ETF conversion.
    #[cfg(feature = "term-heap-kernel-migration")]
    inbound_tx: UnboundedSender<PendingMessage<OwnedTerm>>,
    pending: PendingMessageTracker,
}

/// The receiver half of the inbound bridge, returned by
/// [`SupervisedCodeHost::new`] and consumed by [`SupervisedCodeHost::start`].
///
/// Held by the caller across typed scheduler admission, which moves the
/// [`SupervisedCodeHost`] into runtime ownership, so the drive task can launch
/// once the supervisor pid is known.
pub struct CodeHostInbound {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    rx: UnboundedReceiver<PendingMessage<OffHeapTerm>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    rx: UnboundedReceiver<PendingMessage<OwnedTerm>>,
}

impl SupervisedCodeHost {
    /// Build the inbound bridge and return the supervisor `RustProcess` plus
    /// the inbound receiver.
    ///
    /// No tokio task runs yet: the supervisor pid is not known until typed
    /// scheduler admission publishes the returned `RustProcess`. Call
    /// [`Self::start`] with that pid and the returned [`CodeHostInbound`] to launch
    /// the drive task.
    #[must_use]
    pub fn new() -> (Self, CodeHostInbound) {
        let (inbound_tx, rx) = unbounded_channel();
        (
            Self {
                inbound_tx,
                pending: PendingMessageTracker::new(),
            },
            CodeHostInbound { rx },
        )
    }

    /// Register `code_server -> supervisor_pid` and launch the drive task.
    ///
    /// `supervisor_pid` is the pid assigned by scheduler admission, which is
    /// the process whose mailbox receives inbound terms. `inbound` is the
    /// receiver half from [`Self::new`].
    ///
    /// The drive task builds its `DreamSubstrateTx` from `wiring` and uses the
    /// same host-operation sender for name registration. `modules` is the
    /// read-only snapshot table the host answers
    /// `get_object_code` / `all_loaded` from (projected out of DREAM's
    /// authoritative `CodeServer` by the caller; empty is valid). `runtime` is
    /// the tokio handle the drive task is spawned onto.
    ///
    /// # Panics
    ///
    /// Panics if the literal `code_server` byte string fails
    /// `Atom::from_utf8` (invalid UTF-8 or over the 255-character OTP atom
    /// cap). Neither holds for this compiled-in literal, so the panic is
    /// unreachable in practice.
    pub fn start(
        supervisor_pid: DreamPid,
        inbound: CodeHostInbound,
        wiring: SubstrateWiring,
        modules: Vec<ModuleEntry>,
        runtime: &Handle,
    ) {
        let SubstrateWiring {
            host_op_tx,
            pid_gen,
            atom_table,
            // The code query host answers from its supplied snapshot.
            query_tx: _,
        } = wiring;

        // Bind code_server to the real mailbox-backed pid before the drive task
        // performs its internal setup. A closed
        // channel here means the scheduler is already gone; the host is then
        // inert, the correct degraded behaviour.
        let name = Atom::from_utf8(b"code_server").expect("static atom 'code_server'");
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
            "code_server",
            exit_route,
            drive(
                inbound.rx, host_op_tx, pid_gen, atom_table, drive_pid, modules,
            ),
        );
    }
}

impl Drop for SupervisedCodeHost {
    /// Dropping the process-side sender ends the drive task.
    fn drop(&mut self) {
        // Dropping `inbound_tx` is the signal; the struct holds the only sender,
        // so this closes the channel.
    }
}

impl dreamvm_rust_process::RustProcess for SupervisedCodeHost {
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        Some(self.pending.clone())
    }

    /// Forward an inbound `'$gen_call'` / `{code_call, ...}` term to the drive
    /// task.
    ///
    /// Decoding and ETF conversion stay on the Tokio task so the scheduler does
    /// minimal work. A send failure means the drive task has ended, so the
    /// message is dropped. Replies return through the host-operation channel.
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

/// Install the `code_server` query host and return its supervisor pid.
///
/// Snapshots the currently-loaded modules from `sched.code_server()` and builds
/// a point-in-time [`ModuleEntry`] table for the host. For each module entry
/// that has a `source_path` pointing to a real file, the raw `.beam` bytes are
/// read from disk and included in the snapshot; entries without a path
/// (`preloaded` / `cover_compiled` atoms) are omitted -- consistent with OTP's
/// `get_object_code` returning `error` for those.
///
/// The snapshot is frozen at install time: modules loaded after this call are
/// not visible to the host. The BIF-side `CodeServer` remains the
/// authoritative front door for dynamic loading; this host is the
/// gen_server *query* facade for `get_object_code` / `all_loaded`.
///
/// It uses the same construction order as the other runtime hosts: create the
/// bridge, admit the process and attachment together, start the task, then let
/// the scheduler settle.
///
/// # Errors
///
/// Returns a process-admission-capacity error when the VM cannot seat the host.
pub fn install_code_host(
    sched: &mut Scheduler,
    runtime: &Handle,
) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
    use dreamvm_code_server::LoadedFilename;
    use std::path::PathBuf;

    // Snapshot the module table: for each entry with a real file path, read the
    // raw bytes and build an erly ModuleEntry. Entries without a path (preloaded
    // / cover_compiled) are omitted -- OTP's code_server returns `error` for
    // those on `get_object_code` too. Reading the file here (once, at boot) is
    // acceptable: this is outside any hot path, and the point-in-time snapshot
    // semantics are documented above.
    let modules: Vec<ModuleEntry> = sched
        .code_server()
        .iter()
        .filter_map(|(name, entry)| {
            let LoadedFilename::Path(path) = entry.source_path.as_ref()? else {
                return None;
            };
            let object_code = std::fs::read(path).ok()?;
            Some(ModuleEntry {
                module: name.clone(),
                object_code,
                source_path: PathBuf::from(path),
            })
        })
        .collect();

    let (supervised, inbound) = SupervisedCodeHost::new();
    let supervisor_pid = sched
        .admit_root_rust_host(
            supervised,
            RootRustHostConfig::new(SpawnOpts::default(), "code_server"),
        )
        .map_err(crate::unnamed_root_host_error)?;

    crate::finish_root_host_start(sched, &supervisor_pid, |sched| {
        SupervisedCodeHost::start(
            supervisor_pid.clone(),
            inbound,
            SubstrateWiring {
                host_op_tx: sched.host_op_sender(),
                pid_gen: sched.arc_pid_gen(),
                atom_table: sched.arc_atom_table(),
                // The code query host answers from its supplied snapshot.
                query_tx: None,
            },
            modules,
            runtime,
        );
    });

    Ok(supervisor_pid)
}

/// The tokio drive loop: owns the erly `CodeHost` + the `DreamSubstrateTx`,
/// services each inbound `code_server` request, and replies via the substrate.
///
/// Runs until the inbound channel closes (the supervisor dropped its sender on
/// exit). Construction calls `CodeHost::with_substrate`, which issues the host's
/// own `spawn_local_named("code_server", _)` (the duplicate registration that
/// loses to the supervisor's; see the module doc) and sets `trap_exit: true`
/// (matching OTP's `code_server` init).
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
    modules: Vec<ModuleEntry>,
) {
    let mut tx = DreamSubstrateTx::with_resident_bootstrap_pid(
        host_op_tx,
        pid_gen,
        Arc::clone(&atom_table),
        supervisor_pid.clone(),
    );

    // with_substrate binds the existing resident supervisor pid and queues its
    // own idempotent HostOp::Register for code_server. The transmitter remains
    // bound to that resident pid, so outbound replies pass the scheduler's
    // ordinary-sender liveness check. If
    // construction fails (only on a closed HostOp channel), there is nothing
    // to drive; end the task.
    let mut host = match CodeHost::with_substrate(&mut tx, modules) {
        Ok(host) => host,
        Err(_) => return,
    };

    while let Some(dream_term) = inbound_rx.recv().await {
        let dream_term = dream_term.into_inner();
        // Convert the DREAM mailbox term to erly's etf::Term. A term that does
        // not convert is dropped (the host's gen_server default clause: an
        // undecodable info message gets no reply).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let Ok(etf_term) = dream_to_etf(dream_term.as_term()) else {
            continue;
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        let Ok(etf_term) = owned_to_etf(dream_term) else {
            continue;
        };

        // A `{'$gen_call', {From, Tag}, Req}` decodes to a GenCall envelope; any
        // other shape (notably the internal `{code_call, CallerPid, Req}`
        // protocol) is fed as a Message so the host's code_call path serves it.
        let event = match GenCallEnvelope::try_from_term(&etf_term) {
            Some(envelope) => SubstrateEvent::GenCall { envelope },
            None => SubstrateEvent::Message(etf_term),
        };

        // Dispatch against the snapshot table and reply via the substrate.
        // handle_event encodes the OTP wire reply and calls tx.reply_gen_call ->
        // HostOp::Reply (gen_call) or tx.send -> HostOp::Send (code_call), which
        // the scheduler delivers into the caller's mailbox. An error here is only a closed
        // HostOp channel (scheduler gone); the next recv() will then also fail
        // and end the loop, so we simply continue.
        let _ = host.handle_event(&mut tx, event);
    }
}
