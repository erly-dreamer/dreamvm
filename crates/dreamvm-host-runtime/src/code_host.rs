//! The `code_server` query-host drive task + supervisor (ADR 0015 C7).
//!
//! This is the C7 leg of the `NodeSubstrate`-over-`ProcessTable` seam: it wires
//! erly's [`erly_code_host_core::CodeHost`] (the substrate-generic, **read-only**
//! `code_server` query host) onto DREAM's
//! [`dreamvm_node_substrate::DreamSubstrateTx`] so a DREAM-local (or peer
//! `rpc:call`) `gen_server:call(code_server, Req)` round-trips for the
//! query-protocol requests `get_object_code` / `all_loaded`, and the internal
//! `{code_call, Pid, Req}` protocol.
//!
//! # What this host serves (and what it deliberately does not)
//!
//! The erly `CodeHost` is the *query* half of OTP's `code_server`: it answers
//! `get_object_code/{Module}` (`{Module, Binary, Filename}` | `error`) and the
//! bare-atom `all_loaded` (`[{Module, Filename}]`) over both the internal
//! `{code_call, CallerPid, Req}` protocol (reply `{code_server, Reply}`) and a
//! `gen_server:call` `'$gen_call'` envelope (reply via `reply_gen_call`).
//! `is_loaded/{Module}` is intentionally NOT served over either protocol: in OTP
//! it is a direct ETS lookup (`code.erl:755` -> `code_server.erl:75-79`), so the
//! gen_call/code_call paths fall through to the catch-all with no reply
//! (`code_server.erl:373-375`). The host stays byte-faithful to that.
//!
//! Crucially the erly `CodeHost` is **read-only**: it serves a `Vec<ModuleEntry>`
//! snapshot and does NOT implement dynamic loading (`load_binary` /
//! `load_module` / `ensure_loaded` / `delete` / `purge`). That is deliberate in
//! erly (`erly-code-host-core.md` "Deferred: dynamic loading / unloading;
//! trigger: a consumer needing hot-load via a custom protocol") and it is the
//! right split for DREAM too -- see "Why the dynamic-load front door stays
//! scheduler-side" below.
//!
//! # The shape (mirrors `SupervisedFileHost`, C3)
//!
//! The erly `CodeHost` is NOT a [`dreamvm_rust_process::RustProcess`]; its
//! SUPERVISOR is. The split is identical to [`crate::SupervisedFileHost`]:
//!
//! - [`SupervisedCodeHost`] -- a `RustProcess` whose `ProcessTable` pid is the
//!   one `code_server` resolves to. A caller's `gen_server:call(code_server,
//!   Req)` resolves the name via `whereis_name` to this pid and
//!   `ProcessTable::send`s the `{'$gen_call', {From, Tag}, Req}` envelope into
//!   this process's mailbox; the scheduler drives the mailbox through
//!   `RustProcessHost::drive` -> [`SupervisedCodeHost::handle_message`], which
//!   forwards the raw mailbox term to the tokio drive task. On exit, `Drop`
//!   closes the inbound channel so the task ends.
//!
//! - The tokio drive task ([`drive`], private) -- owns the erly `CodeHost` and a
//!   [`DreamSubstrateTx`]. It `recv().await`s each inbound mailbox term, converts
//!   it to `erly_etf::Term`, and lifts it to a [`SubstrateEvent`]: a
//!   `{'$gen_call', ...}` envelope decodes via `GenCallEnvelope::try_from_term`
//!   to `SubstrateEvent::GenCall`; anything else is fed as
//!   `SubstrateEvent::Message` (so the `{code_call, Pid, Req}` internal protocol
//!   is served too). `CodeHost::handle_event` dispatches against the snapshot
//!   table and replies via `tx.reply_gen_call` (-> `HostOp::Reply`) for gen_call
//!   or `tx.send` (-> `HostOp::Send`) for the `{code_server, Reply}` code_call
//!   reply. C2's `drain_host_ops` delivers either into the caller's mailbox and
//!   unparks it.
//!
//! Unlike the file host, the code host's work is pure in-memory table lookup
//! (no `std::fs`), so there is no blocking concern on the drive task at all; the
//! tokio task placement is for uniformity with the seam, not offload.
//!
//! # Why the dynamic-load front door stays scheduler-side (ADR 0010 reconciled)
//!
//! DREAM already has a full dynamic-load front door: the scheduler-owned
//! `Arc<Mutex<dreamvm_code_server::CodeServer>>` (ADR 0010), reached by the
//! `code:*` BIFs and the boot path. Its `load_module` / `ensure_loaded` /
//! `soft_purge` / `hard_purge` / on_load machinery is irreducibly
//! scheduler-thread work: it needs the atom table, the BIF resolver,
//! `dreamvm_ir::lower`, the dispatch-table `register_module`, and the on_load
//! run-loop driving -- all requiring `&mut Scheduler` (ADR 0014: `ProcessTable`
//! and the run loop are owned by-value, never off-thread). A push-only tokio
//! drive task cannot do any of it.
//!
//! So the front-door split is, by design:
//!
//! - **Dynamic loading + purge stay on the existing scheduler-side `CodeServer`
//!   path (ADR 0010), reached BIF-side.** This host does NOT duplicate or
//!   replace it.
//! - **This host is the gen_server/`code_call` *query* front door** for the OTP
//!   `code_server` protocol (`get_object_code` / `all_loaded`), reading from a
//!   `ModuleEntry` snapshot the consumer projects out of the authoritative
//!   `CodeServer`. The `CodeServer` is the backend; the host is the protocol
//!   facade. No second code-loading path is introduced.
//!
//! Serving `load_binary` / `ensure_loaded` / `delete` over THIS host (so meck /
//! cover / a hot-loaded escript could drive loading through `gen_server:call`
//! rather than a BIF) is genuinely blocked on two things outside C7's "Tier 1,
//! no new seam" envelope, and both are flagged rather than faked:
//!
//! 1. **erly's read-only core host has no dynamic ops** -- adding them is an
//!    erly-pool change (the documented "consumer needing hot-load" trigger), not
//!    a DREAM edit.
//! 2. **A loading op must run on the scheduler thread** -- it needs the
//!    `SubstrateQuery` request/`oneshot` scheduler-callback escape hatch the
//!    design sequences for **C10 (global)**, so the drive task can ask the
//!    scheduler to lower + register under `&mut`. The push-only `HostOp` channel
//!    cannot carry a synchronous load result back.
//!
//! Until those land, the dynamic-load API surface (`code:load_binary/3`,
//! `code:ensure_loaded/1`, `code:delete/1`) remains served by the existing
//! BIF-side `CodeServer` front door, which is correct and complete for those
//! calls today. This host adds the *peer/`rpc:call` query protocol* DREAM
//! previously had no `code_server` process to answer.
//!
//! # soft_purge / check_process_code -> O4d
//!
//! The erly `CodeHost` exposes no purge op, so this host wires no purge path.
//! When the dynamic-load surface is eventually moved onto the substrate (per the
//! C10 hatch above), the live-frame-correct `soft_purge` /
//! `check_process_code/2,3` scan it depends on is **O4d** (the introspection
//! substrate), not this chunk: today's `CodeServer::soft_purge` uses a
//! known-non-conservative `spawn_intent` proxy (`registry.rs` module doc). C7
//! introduces no purge call, so it neither regresses nor relies on that proxy.
//!
//! # Construction order
//!
//! Identical to the file host's mint-then-Register window: `code_server`'s name
//! binds to the SUPERVISOR's pid (the one with the driven mailbox), so
//! [`SupervisedCodeHost::new`] returns the `RustProcess` + a [`CodeHostInbound`]
//! receiver, `spawn_rust_process` yields the supervisor pid, and
//! [`SupervisedCodeHost::start`] pushes the authoritative
//! `HostOp::Register { code_server -> supervisor_pid }` (which wins the race
//! against the host's own `spawn_local_named("code_server", _)`, queued later
//! inside the drive task) and launches the drive task.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::dream_to_etf;
use dreamvm_node_substrate::{DreamSubstrateTx, HostOp, HostOpSender};
use dreamvm_process::{PendingMessage, PendingMessageTracker, PidGenerator, SpawnOpts};
use dreamvm_rust_process::spawn_rust_process;
use dreamvm_sched::Scheduler;
use dreamvm_term::Term as DreamTerm;
use erly_code_host_core::{CodeHost, ModuleEntry};
use erly_node_substrate::{GenCallEnvelope, SubstrateEvent};
use erly_symbols::{Atom, Pid as ErlPid};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::SubstrateWiring;

/// The `RustProcess` that supervises the `code_server` query-host drive task.
///
/// Its `ProcessTable` pid is the identity `code_server` is registered to, so
/// inbound `'$gen_call'` / `{code_call, ...}` terms land in this process's
/// mailbox; its `RustProcess` implementation forwards each message to the
/// Tokio task. Its lifecycle owns the task's: on exit,
/// `Drop` closes the inbound channel and the drive loop ends.
///
/// Built in two steps -- [`Self::new`] (before `spawn_rust_process`, to obtain
/// the supervisor pid) then [`Self::start`] (after, to register the name and
/// launch the drive task). See the module doc on construction order.
pub struct SupervisedCodeHost {
    /// The inbound bridge to the drive task: each mailbox message (a
    /// `'$gen_call'` envelope or a `{code_call, ...}` term) is forwarded here.
    inbound_tx: UnboundedSender<PendingMessage<dreamvm_term::OffHeapTerm>>,
    pending: PendingMessageTracker,
}

/// The receiver half of the inbound bridge, returned by
/// [`SupervisedCodeHost::new`] and consumed by [`SupervisedCodeHost::start`].
///
/// Held by the caller across the `spawn_rust_process` call (which moves the
/// [`SupervisedCodeHost`] into the process table) so the drive task can be
/// launched once the supervisor pid is known.
pub struct CodeHostInbound {
    rx: UnboundedReceiver<PendingMessage<dreamvm_term::OffHeapTerm>>,
}

impl SupervisedCodeHost {
    /// Build the inbound bridge and return the supervisor `RustProcess` plus
    /// the inbound receiver.
    ///
    /// No tokio task runs yet: the supervisor pid is not known until
    /// `spawn_rust_process` registers the returned `RustProcess`. Call
    /// [`Self::start`] with that pid + the returned [`CodeHostInbound`] to launch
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
    /// `supervisor_pid` is the pid `spawn_rust_process` registered the
    /// `RustProcess` under -- the one with the driven mailbox, so the name binds
    /// where inbound terms actually land (see the module doc on the
    /// mint-then-Register window). `inbound` is the receiver half from
    /// [`Self::new`].
    ///
    /// `wiring` bundles the three scheduler-side inputs (`host_op_tx` /
    /// `pid_gen` / `atom_table`); the drive task builds its `DreamSubstrateTx`
    /// from them and this fn reuses `host_op_tx` for the authoritative name
    /// registration. `modules` is the read-only snapshot table the host answers
    /// `get_object_code` / `all_loaded` from (projected out of DREAM's
    /// authoritative `CodeServer` by the caller; empty is valid). `runtime` is
    /// the tokio handle the drive task is spawned onto.
    pub fn start(
        supervisor_pid: ErlPid,
        inbound: CodeHostInbound,
        wiring: SubstrateWiring,
        modules: Vec<ModuleEntry>,
        runtime: &Handle,
    ) {
        let SubstrateWiring {
            host_op_tx,
            pid_gen,
            atom_table,
            // The code query host is push-only (ADR 0015 C10 query hatch unused).
            query_tx: _,
        } = wiring;

        // Bind code_server -> the supervisor's (real, mailbox-backed) pid FIRST,
        // so it wins the registration race against the host's own
        // spawn_local_named (queued later, inside the drive task). A closed
        // channel here means the scheduler is already gone; the host is then
        // inert, the correct degraded behaviour.
        let name = Atom::from_utf8(b"code_server").expect("static atom 'code_server'");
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
            "code_server",
            exit_route,
            drive(inbound.rx, host_op_tx, pid_gen, atom_table, modules),
        );
    }
}

impl Drop for SupervisedCodeHost {
    /// On process exit, drop the inbound sender so the drive task's
    /// `recv().await` returns `None` and the loop ends -- tying the host task's
    /// lifetime to this process (exactly as `SupervisedFileHost`).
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
    /// We do NOT decode here: decoding + the etf conversion belong on the tokio
    /// task, next to the host, so the scheduler thread does the least work. A
    /// send failure means the drive task already ended (the host is shutting
    /// down), so the message is dropped -- BEAM-faithful (`gen_server:call` to a
    /// dead server fires the caller's monitor `noproc`). Returns no inline
    /// replies: the reply path is the `HostOp` channel, not a `handle_message`
    /// return.
    fn handle_message(&mut self, msg: DreamTerm) -> Vec<DreamTerm> {
        let _ = self
            .inbound_tx
            .send(self.pending.track(dreamvm_term::OffHeapTerm::detach(&msg)));
        Vec::new()
    }
}

/// Install the `code_server` query host (K-C C-4) and return the supervisor pid.
///
/// Snapshots the currently-loaded modules from `sched.code_server()` and builds
/// a point-in-time [`ModuleEntry`] table for the host. For each module entry
/// that has a `source_path` pointing to a real file, the raw `.beam` bytes are
/// read from disk and included in the snapshot; entries without a path
/// (`preloaded` / `cover_compiled` atoms) are omitted -- consistent with OTP's
/// `get_object_code` returning `error` for those.
///
/// The snapshot is frozen at install time: modules loaded AFTER this call are
/// not visible to the host. The existing BIF-side `CodeServer` (ADR 0010)
/// remains the authoritative front door for dynamic loading; this host is the
/// gen_server *query* facade for `get_object_code` / `all_loaded`.
///
/// It uses the same construction order as the other runtime hosts: create the
/// bridge, spawn its process, start the task, then let the scheduler settle.
///
/// # Errors
///
/// Returns a process-limit error when the VM has no slot for the host.
pub fn install_code_host(
    sched: &mut Scheduler,
    runtime: &Handle,
) -> Result<ErlPid, dreamvm_process::SpawnLimitError> {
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
    let (supervisor_pid, host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut())?;

    SupervisedCodeHost::start(
        supervisor_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            // The code query host is push-only (no authoritative-read hatch;
            // ADR 0015 C10 gated query path is unused here).
            query_tx: None,
        },
        modules,
        runtime,
    );

    sched.install_rust_host(Box::new(host), "code_server");
    Ok(supervisor_pid)
}

/// The tokio drive loop: owns the erly `CodeHost` + the `DreamSubstrateTx`,
/// services each inbound `code_server` request, and replies via the substrate.
///
/// Runs until the inbound channel closes (the supervisor dropped its sender on
/// exit). Construction calls `CodeHost::with_substrate`, which issues the host's
/// own `spawn_local_named("code_server", _)` (the duplicate registration that
/// loses to the supervisor's -- see the module doc) and sets `trap_exit: true`
/// (OTP `code_server.erl:92-93`).
async fn drive(
    mut inbound_rx: UnboundedReceiver<PendingMessage<dreamvm_term::OffHeapTerm>>,
    host_op_tx: HostOpSender,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    modules: Vec<ModuleEntry>,
) {
    let mut tx = DreamSubstrateTx::new(host_op_tx, pid_gen, Arc::clone(&atom_table));

    // with_substrate mints the host's self-pid and queues its own
    // HostOp::Register for code_server (which loses to the supervisor's earlier
    // one). If construction fails (only on a closed HostOp channel), there is
    // nothing to drive; end the task.
    let mut host = match CodeHost::with_substrate(&mut tx, modules) {
        Ok(host) => host,
        Err(_) => return,
    };

    while let Some(dream_term) = inbound_rx.recv().await {
        let dream_term = dream_term.into_inner();
        // Convert the DREAM mailbox term to erly's etf::Term. A term that does
        // not convert is dropped (the host's gen_server default clause: an
        // undecodable info message gets no reply).
        let Ok(etf_term) = dream_to_etf(dream_term.as_term(), &atom_table) else {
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
        // C2 delivers into the caller's mailbox. An Err here is only a closed
        // HostOp channel (scheduler gone); the next recv() will then also fail
        // and end the loop, so we simply continue.
        let _ = host.handle_event(&mut tx, event);
    }
}
