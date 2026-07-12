//! The `group_leader` / standard_io device host drive task + supervisor
//! (ADR 0015 C8).
//!
//! This is the C8 leg of the `NodeSubstrate`-over-`ProcessTable` seam: it wires
//! erly's [`erly_io_host_core::IoHost`] (the substrate-generic io_protocol
//! group-leader device host) onto DREAM's
//! [`dreamvm_node_substrate::DreamSubstrateTx`] so a process whose group leader
//! points at the device sends `{io_request, From, MRef, Request}` to the device
//! pid, the device renders the chardata to a consumer-supplied [`IoSink`], and
//! the `{io_reply, MRef, Reply}` round-trips back into the caller's mailbox.
//!
//! # The one seam delta: `HostOp::Send { from }` (ADR 0015 Decision 2a)
//!
//! Unlike the file (C3) and code (C7) hosts, the io device does NOT reply over
//! `reply_gen_call`: the io protocol is a plain `!` message, not a
//! `'$gen_call'`. The reply `{io_reply, MRef, Reply}` is a SEND back to the
//! `From` pid the inbound `{io_request, From, MRef, _}` named. The host sends it
//! AS itself, so `HostOp::Send` carries `from: Pid` filled with the host's own
//! (group_leader) pid -- a pure DREAM widening, no erly change (the trait's
//! `send(target, message)` is correctly senderless; the reply target is the
//! `From` *inside the payload*, and the dist `From` of a cross-node reply frame
//! is the host process itself). See `dreamvm_node_substrate::HostOp::Send` and
//! the C2 drain's `apply_host_send`.
//!
//! # The shape (mirrors `SupervisedCodeHost`, C7)
//!
//! The erly `IoHost` is NOT a [`dreamvm_rust_process::RustProcess`]; its
//! SUPERVISOR is. The split is identical to the code / file hosts:
//!
//! - [`SupervisedIoHost`] -- a `RustProcess` whose `ProcessTable` pid is the one
//!   `group_leader` resolves to (the device pid). A process whose group leader
//!   is set to this pid does `io:put_chars`/`io:format`, which
//!   `ProcessTable::send`s the `{io_request, From, MRef, Request}` term into
//!   this process's mailbox; the scheduler drives the mailbox through
//!   `RustProcessHost::drive` -> [`SupervisedIoHost::handle_message`], which
//!   forwards the raw mailbox term to the tokio drive task. On exit, `Drop`
//!   closes the inbound channel so the task ends.
//!
//! - The tokio drive task ([`drive`], private) -- owns the erly `IoHost` and a
//!   [`DreamSubstrateTx`]. It `recv().await`s each inbound mailbox term,
//!   converts it to `erly_etf::Term`, and lifts it to a
//!   `SubstrateEvent::Message` (the io protocol is a plain message; there is no
//!   gen_call decode). `IoHost::handle_event` decodes the `{io_request, ...}`
//!   envelope, dispatches the request to the [`IoSink`], and replies via
//!   `tx.send` (-> `HostOp::Send { from: device_pid, ... }`). C2's
//!   `drain_host_ops` delivers `{io_reply, MRef, Reply}` into the caller's
//!   mailbox and unparks it.
//!
//! Rendering chardata is pure in-memory work (no `std::fs`), so the tokio task
//! placement is for uniformity with the seam, not offload. A sink that itself
//! blocks (writing to a slow fd) would stall the executor thread -- keep sinks
//! non-blocking, exactly as the erly `IoSink` doc warns.
//!
//! # prim_tty reconciliation (additive device front door)
//!
//! DREAM already writes `io:format` output two ways (`dreamvm-bif-erlang`'s
//! `io_format` module): a fast path that writes directly to host stdout/stderr
//! for processes with no custom group leader, and a "custom GL path" that sends
//! `{io_request, From, From, {put_chars, ...}}` to a custom group-leader
//! process best-effort (no `{io_reply, ...}` round-trip wait -- a documented
//! divergence in that module). The interactive shell's `prim_tty` NIF surface
//! is the *terminal device* backend, unchanged by this chunk.
//!
//! This host is the **device front door** for the OTP group_leader I/O
//! *protocol*: a process whose group leader resolves to this device pid now has
//! its `{io_request, ...}` decoded by the real erly io host and answered with a
//! real `{io_reply, ...}`, closing the best-effort divergence for processes
//! pointed at this device. It is ADDITIVE -- the existing BIF fast path for
//! group-leader-less processes is untouched, so there are not two conflicting
//! output paths; the BIF fast path is the no-custom-GL shortcut, this host is
//! the protocol device a custom GL routes through. Migrating the BIF custom-GL
//! send to *await* this device's `{io_reply, ...}` (the synchronous round-trip
//! the `io_format` doc defers) is a follow-on: it needs the BIF to trap
//! (`NativeOutcome::Trap`) on the reply, the same scheduler-callback shape C9/C10
//! sequence. C8 wires the device + records the migration, exactly as C7 wired
//! the code query host alongside the existing ADR-0010 dynamic-load front door.
//!
//! # Construction order
//!
//! Identical to the code host's mint-then-Register window: `group_leader`'s
//! name binds to the SUPERVISOR's pid (the one with the driven mailbox), so
//! [`SupervisedIoHost::new`] returns the `RustProcess` + a [`IoHostInbound`]
//! receiver, `spawn_rust_process` yields the supervisor pid, and
//! [`SupervisedIoHost::start`] pushes the authoritative
//! `HostOp::Register { group_leader -> supervisor_pid }` (which wins the race
//! against the host's own `register("group_leader", _)`, queued later inside
//! the drive task) and launches the drive task.

use std::sync::Arc;
use std::sync::mpsc::Sender as StdSender;

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::dream_to_etf;
use dreamvm_node_substrate::{DreamSubstrateTx, HostOp};
use dreamvm_process::{PidGenerator, SpawnOpts};
use dreamvm_rust_process::spawn_rust_process;
use dreamvm_sched::Scheduler;
use dreamvm_term::Term as DreamTerm;
use erly_io_host_core::{IoHost, IoRequest, IoSink};
use erly_node_substrate::SubstrateEvent;
use erly_symbols::{Atom, Pid as ErlPid};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::SubstrateWiring;

/// A sink that renders nothing: it discards every [`IoRequest`] without writing
/// to any host fd.
///
/// This is the sink the ADDITIVE boot install uses (K-C C-2). The io device is
/// installed as a PRESENT, supervised group-leader protocol device, but it must
/// NOT become a second output path that competes with the daemon's existing
/// `user`/logger routing. A discard sink guarantees that: even if a process is
/// later pointed at this device's pid and renders to it, no bytes reach host
/// stdout/stderr, so the daemon's default output (and the logger formatter diff)
/// is untouched. A consumer that genuinely wants device output supplies its own
/// writing sink via [`SupervisedIoHost::start`] directly.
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
/// Its `ProcessTable` pid is the identity `group_leader` is registered to (the
/// device pid), so inbound `{io_request, ...}` terms land in this process's
/// mailbox; the scheduler drives them through [`Self::handle_message`], which
/// forwards each to the tokio task. Its lifecycle owns the task's: on exit,
/// `Drop` closes the inbound channel and the drive loop ends.
///
/// Built in two steps -- [`Self::new`] (before `spawn_rust_process`, to obtain
/// the supervisor pid) then [`Self::start`] (after, to register the name and
/// launch the drive task). See the module doc on construction order.
pub struct SupervisedIoHost {
    /// The inbound bridge to the drive task: each mailbox message (an
    /// `{io_request, ...}` term) is forwarded here.
    inbound_tx: UnboundedSender<DreamTerm>,
}

/// The receiver half of the inbound bridge, returned by
/// [`SupervisedIoHost::new`] and consumed by [`SupervisedIoHost::start`].
///
/// Held by the caller across the `spawn_rust_process` call (which moves the
/// [`SupervisedIoHost`] into the process table) so the drive task can be
/// launched once the supervisor pid is known.
pub struct IoHostInbound {
    rx: UnboundedReceiver<DreamTerm>,
}

impl SupervisedIoHost {
    /// Build the inbound bridge and return the supervisor `RustProcess` plus
    /// the inbound receiver.
    ///
    /// No tokio task runs yet: the supervisor pid is not known until
    /// `spawn_rust_process` registers the returned `RustProcess`. Call
    /// [`Self::start`] with that pid + the returned [`IoHostInbound`] to launch
    /// the drive task.
    #[must_use]
    pub fn new() -> (Self, IoHostInbound) {
        let (inbound_tx, rx) = unbounded_channel::<DreamTerm>();
        (Self { inbound_tx }, IoHostInbound { rx })
    }

    /// Register `group_leader -> supervisor_pid` and launch the drive task.
    ///
    /// `supervisor_pid` is the pid `spawn_rust_process` registered the
    /// `RustProcess` under -- the one with the driven mailbox, so the name binds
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
    pub fn start(
        supervisor_pid: ErlPid,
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

        // P2 exit-to-peers: the supervisor pid was minted before this task
        // starts, so the watcher can exit it abnormally on a panic.
        let exit_route = Some(crate::supervise::HostExitRoute {
            pid: supervisor_pid,
            host_op_tx: host_op_tx.clone(),
        });
        crate::supervise::spawn_supervised(
            runtime,
            "group_leader",
            exit_route,
            drive(inbound.rx, host_op_tx, pid_gen, atom_table, sink),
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
    /// Forward an inbound `{io_request, ...}` term to the drive task.
    ///
    /// We do NOT decode here: decoding + the etf conversion belong on the tokio
    /// task, next to the host, so the scheduler thread does the least work. A
    /// send failure means the drive task already ended (the host is shutting
    /// down), so the message is dropped. Returns no inline replies: the reply
    /// path is the `HostOp::Send` channel, not a `handle_message` return.
    fn handle_message(&mut self, msg: DreamTerm) -> Vec<DreamTerm> {
        let _ = self.inbound_tx.send(msg);
        Vec::new()
    }
}

/// Boot the group-leader io device into a live [`Scheduler`] as an ADDITIVE,
/// non-output-rerouting presence (ADR 0015 C8; K-C C-2).
///
/// # The additive contract (why this does not touch the daemon's output)
///
/// DREAM already routes default output two ways that this install MUST leave
/// untouched: the `dreamvm-bif-erlang` `io_format` fast path (direct host
/// stdout/stderr for a group-leader-less process) and the kernel IO tree's
/// `user`/`standard_error` registered io_servers (`register_kernel_io_processes`).
/// The logger writes through those (`standard_io` aliases the caller's
/// per-process `group_leader()` PID; `user` is a registered name), NOT through
/// the registered atom-name `group_leader`.
///
/// This install:
/// - spawns the [`SupervisedIoHost`] as a driven `RustProcess`, present + supervised;
/// - registers `group_leader -> supervisor_pid` -- a DISCOVERY-ONLY name binding
///   (erly `IoHost` doc: it does NOT route any process's I/O; OTP resolves I/O
///   through the per-process `group_leader()` BIF, not this registered name). No
///   process's group-leader field is changed, so the default-output / logger
///   path is untouched;
/// - uses a [`DiscardSink`], so even if a process is later explicitly pointed at
///   this device pid, it renders NO bytes to any host fd -- the device cannot
///   become a second, competing output stream (the exact regression the K-C
///   re-dispatch forbids: a StdoutSink that reroutes logger output).
///
/// A consumer that genuinely needs device output (distributed `io:format`,
/// rpc-output capture, eunit io) supplies its own writing sink by calling
/// [`SupervisedIoHost::start`] directly; this boot installer is the inert,
/// additive presence.
///
/// Returns the supervisor pid `group_leader` is registered to (for
/// `whereis`/liveness proofs). The caller must run at least one scheduler slot
/// after this for the `HostOp::Register` to drain and the name to resolve via
/// `whereis_name`.
///
/// `runtime` is the tokio handle the drive task runs on; it must outlive the
/// scheduler and be multi-threaded so the host task makes progress concurrently
/// with the synchronous `run_one` driver.
pub fn install_io_host(sched: &mut Scheduler, runtime: &Handle) -> ErlPid {
    let (supervised, inbound) = SupervisedIoHost::new();
    let (supervisor_pid, host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut());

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

    sched.install_rust_host(Box::new(host), "io_server");
    supervisor_pid
}

/// The tokio drive loop: owns the erly `IoHost` + the `DreamSubstrateTx`,
/// renders each inbound `{io_request, ...}` to the sink, and replies via the
/// substrate.
///
/// Runs until the inbound channel closes (the supervisor dropped its sender on
/// exit). Construction calls `IoHost::with_substrate`, which spawns the host's
/// self-pid (recorded by the Tx as the `HostOp::Send` dist `From`) and issues
/// the host's own `register("group_leader", _)` (the duplicate registration
/// that loses to the supervisor's earlier one -- see the module doc).
async fn drive(
    mut inbound_rx: UnboundedReceiver<DreamTerm>,
    host_op_tx: StdSender<HostOp>,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    sink: Box<dyn IoSink>,
) {
    let mut tx = DreamSubstrateTx::new(host_op_tx, pid_gen, Arc::clone(&atom_table));

    // with_substrate spawns the host's self-pid (so the Tx records it for the
    // HostOp::Send dist From) and queues its own register("group_leader", _)
    // (which loses to the supervisor's earlier one). If construction fails (a
    // closed HostOp channel, or the name already taken), there is nothing to
    // drive; end the task.
    let mut host = match IoHost::<_, BoxedSink>::with_substrate(&mut tx, BoxedSink(sink)) {
        Ok(host) => host,
        Err(_) => return,
    };

    while let Some(dream_term) = inbound_rx.recv().await {
        // Convert the DREAM mailbox term to erly's etf::Term. A term that does
        // not convert is dropped (a non-io_request info message gets no reply).
        let Ok(etf_term) = dream_to_etf(&dream_term, &atom_table) else {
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
