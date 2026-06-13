//! The `file_server_2` drive task + supervisor (ADR 0015 C3).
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
//!   which pushes `HostOp::Reply { to: from_pid, msg: {Tag, Reply} }` onto the
//!   scheduler's `HostOp` channel. C2's `drain_host_ops` delivers `{Tag, Reply}`
//!   into the caller's mailbox and unparks it; the parked
//!   `receive {Tag, Reply}` re-runs.
//!
//! # Why an inbound channel and not the scheduler reading the host's mailbox
//!
//! `ProcessTable` is owned by the scheduler thread by value (ADR 0014); the
//! tokio task cannot hold `&mut ProcessTable`, so it cannot read a mailbox.
//! The inbound envelope therefore crosses scheduler -> tokio over a
//! `tokio::sync::mpsc` the drive loop `recv().await`s -- the mirror of the
//! outbound `HostOp` `std::sync::mpsc` the scheduler drains. The supervisor's
//! `RustProcess::handle_message` is the scheduler-side push end of that bridge.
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
//!    pushes a `HostOp::Register { file_server_2 -> supervisor_pid }`, and
//!    spawns the tokio drive task.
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
use std::sync::mpsc::Sender as StdSender;

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::dream_to_etf;
use dreamvm_node_substrate::{DreamSubstrateTx, HostOp};
use dreamvm_process::{PidGenerator, SpawnOpts};
use dreamvm_rust_process::spawn_rust_process;
use dreamvm_sched::Scheduler;
use dreamvm_term::Term as DreamTerm;
use erly_file_host_core::{FileHost, FileHostConfig, FileRoot};
use erly_node_substrate::{GenCallEnvelope, SubstrateEvent};
use erly_symbols::{Atom, Pid as ErlPid};
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// The `RustProcess` that supervises the `file_server_2` drive task.
///
/// Its `ProcessTable` pid is the identity `file_server_2` is registered to, so
/// inbound `'$gen_call'` envelopes land in this process's mailbox; the
/// scheduler drives them through [`Self::handle_message`], which forwards each
/// to the tokio task. Its lifecycle owns the task's: on exit, `Drop` closes the
/// inbound channel and the drive loop ends.
///
/// Built in two steps -- [`Self::new`] (before `spawn_rust_process`, to obtain
/// the supervisor pid) then [`Self::start`] (after, to register the name and
/// launch the drive task). See the module doc on construction order.
pub struct SupervisedFileHost {
    /// The inbound bridge to the drive task: each mailbox message (a
    /// `'$gen_call'` envelope, as a DREAM term) is forwarded here.
    inbound_tx: UnboundedSender<DreamTerm>,
}

/// The receiver half of the inbound bridge, returned by
/// [`SupervisedFileHost::new`] and consumed by [`SupervisedFileHost::start`].
///
/// Held by the caller across the `spawn_rust_process` call (which moves the
/// [`SupervisedFileHost`] into the process table) so the drive task can be
/// launched once the supervisor pid is known.
pub struct FileHostInbound {
    rx: UnboundedReceiver<DreamTerm>,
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
    pub host_op_tx: StdSender<HostOp>,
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
        let (inbound_tx, rx) = unbounded_channel::<DreamTerm>();
        (Self { inbound_tx }, FileHostInbound { rx })
    }

    /// Register `file_server_2 -> supervisor_pid` and launch the drive task.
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
    pub fn start(
        supervisor_pid: ErlPid,
        inbound: FileHostInbound,
        wiring: SubstrateWiring,
        root: FileRoot,
        config: FileHostConfig,
        runtime: &Handle,
    ) {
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
            pid: supervisor_pid,
        });

        runtime.spawn(drive(
            inbound.rx, host_op_tx, pid_gen, atom_table, root, config,
        ));
    }
}

/// Boot `file_server_2` into a live [`Scheduler`] end-to-end (ADR 0015 host seam).
///
/// Performs the full `SupervisedFileHost::new` -> `spawn_rust_process` ->
/// [`SupervisedFileHost::start`] -> `Scheduler::install_rust_host` sequence so a
/// booted scheduler has a `file_server_2` that actually serves
/// `gen_server:call(file_server_2, Req)` under the normal `run_one` loop. The
/// scheduler drives the supervisor's mailbox each slot (its `drive_rust_hosts`
/// pass), forwarding each inbound `'$gen_call'` envelope to the drive task,
/// which serves the request against `root` and replies via the `HostOp::Reply`
/// channel the scheduler drains.
///
/// This closes the Chain-A `file_server_2` gate at the boot level: before it,
/// the host adapter existed and round-tripped in a hand-driven test, but nothing
/// wired it into a scheduler's per-slot drive, so OTP code reaching
/// `file_server_2` raised `noproc` (the name was never registered).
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
/// # Request surface (and the open follow-on)
///
/// The erly `FileHost` serves the direct `file_server_2` ops -- `read_file`,
/// `read_file_info`, `read_link_info`, `read_link`, `list_dir`, `get_cwd`,
/// `write_file`, `delete`, `rename`, `make_dir`, `del_dir`, the link ops. It
/// does **not** yet serve `{open, Name, Modes}` (the `file_io_server` Pid-device
/// streaming path): an `{open, ...}` request decodes to no `FileRequest`, and
/// OTP's `gen_server` default returns `{noreply, State}` -- so a caller that
/// needs streaming I/O (`file:path_consult/2`, `file:open/2` -> Pid) would hang.
/// That is a separate, larger arc tracked in the Chain-A backlog entry.
pub fn install_file_server_2(
    sched: &mut Scheduler,
    root: FileRoot,
    config: FileHostConfig,
    runtime: &Handle,
) -> ErlPid {
    let (supervised, inbound) = SupervisedFileHost::new();
    let (supervisor_pid, host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut());

    SupervisedFileHost::start(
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

    sched.install_rust_host(Box::new(host));
    supervisor_pid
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
        let _ = self.inbound_tx.send(msg);
        Vec::new()
    }
}

/// The tokio drive loop: owns the erly `FileHost` + the `DreamSubstrateTx`,
/// services each inbound `'$gen_call'` envelope, and replies via the substrate.
///
/// Runs until the inbound channel closes (the supervisor dropped its sender on
/// exit). Construction calls `FileHost::with_substrate`, which issues the host's
/// own `spawn_local_named("file_server_2", _)` (the duplicate registration that
/// loses to the supervisor's -- see the module doc).
async fn drive(
    mut inbound_rx: UnboundedReceiver<DreamTerm>,
    host_op_tx: StdSender<HostOp>,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    root: FileRoot,
    config: FileHostConfig,
) {
    let mut tx = DreamSubstrateTx::new(host_op_tx, pid_gen, Arc::clone(&atom_table));

    // with_substrate mints the host's self-pid and queues its own
    // HostOp::Register for file_server_2 (which loses to the supervisor's
    // earlier one). If construction fails (only on a closed HostOp channel),
    // there is nothing to drive; end the task.
    let mut host = match FileHost::with_substrate(&mut tx, root, config) {
        Ok(host) => host,
        Err(_) => return,
    };

    while let Some(dream_term) = inbound_rx.recv().await {
        // Convert the DREAM mailbox term to erly's etf::Term, then decode the
        // '$gen_call' envelope. A term that does not convert, or is not a
        // gen_call shape, is dropped (the host's gen_server default clause: a
        // non-call info message gets no reply).
        let Ok(etf_term) = dream_to_etf(&dream_term, &atom_table) else {
            continue;
        };
        let Some(envelope) = GenCallEnvelope::try_from_term(&etf_term) else {
            continue;
        };

        // Serve the fs op on this tokio task and reply via the substrate.
        // handle_event encodes the OTP wire reply and calls
        // tx.reply_gen_call -> HostOp::Reply, which C2 delivers into the
        // caller's mailbox. An Err here is only a closed HostOp channel
        // (scheduler gone); the next recv() will then also fail and end the
        // loop, so we simply continue.
        let _ = host.handle_event(&mut tx, SubstrateEvent::GenCall { envelope });
    }
}
