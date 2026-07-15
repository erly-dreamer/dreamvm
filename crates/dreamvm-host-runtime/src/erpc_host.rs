//! The `erpc` spawn-request host drive task + supervisor (ADR 0015 C9).
//!
//! This is the C9 leg of the `NodeSubstrate`-over-`ProcessTable` seam: it wires
//! erly's [`erly_erpc_host_tokio::ErpcHost`] (the substrate-generic
//! `erpc:execute_call/4` spawn-request handler) onto DREAM's
//! [`dreamvm_node_substrate::DreamSubstrateTx`] so an inbound cluster
//! `erpc:call(Node, M, F, A)` -- which lowers to a `DOP_SPAWN_REQUEST` of
//! `erpc:execute_call/4` -- is accepted, run, and answered with the OTP erpc
//! wire result the requester's `erpc:call` unwraps.
//!
//! # The seam capability C9 forces: the real-requester SPAWN_REPLY (Decision 2b)
//!
//! OTP's spawn-reply control frame is `{DOP_SPAWN_REPLY, Ref, To, Flags, From}`,
//! where `To` is the pid that issued the `spawn_request` and is now parked in
//! `receive {spawn_reply, Ref, ...}` (`erpc.erl:308`). `To` is NOT recoverable
//! from the correlation `Ref` alone, so the host threads it through erly's
//! widened `NodeSubstrate::reply_spawn_request(request_ref, requester, response)`
//! (erly ADR 0035), which DREAM's `DreamSubstrateTx` forwards into the widened
//! [`HostOp::SpawnReply { requester, .. }`](dreamvm_node_substrate::HostOp).
//! C2's drain fills `PendingDistSpawnReply.to` with that real requester pid (its
//! `peer_node` is the requester's node), so the reply routes back to the parked
//! requester instead of the node-local sentinel the C2-reserved seam stood in --
//! the exact hang Decision 2b kills on the cluster path.
//!
//! # The result delivery: `exit(work_pid, {Ref, return, V})`
//!
//! erpc accepts with a freshly-minted work-result pid (`local_pid`, Decision 1's
//! shared `PidGenerator` so the pid is node-valid and collision-free), which the
//! requester monitors. When the call completes the host signals
//! `exit(work_pid, {Ref, return, V})` (or `{Ref, error, Reason, Stack}` on a
//! panic) -- the OTP monitor-down delivery (`erpc.erl:1262,1271`) the requester's
//! `erpc:call` decodes as the return value. DREAM routes that through
//! [`HostOp::Exit`](dreamvm_node_substrate::HostOp), the C2 `Signal::Exit` path.
//!
//! # The shape (mirrors `SupervisedNetKernelHost`, C11)
//!
//! The erly `ErpcHost` is NOT a [`dreamvm_rust_process::RustProcess`]; its
//! SUPERVISOR is. Unlike the gen_call hosts, an erpc spawn request is a
//! dist-protocol *event*, not a mailbox message -- so the inbound is a typed
//! [`SpawnRequest`] channel (the [`ErpcHostHandle`] producer), not the
//! `RustProcess` mailbox. The scheduler's inbound-`DOP_SPAWN_REQUEST` drain, on
//! seeing an `erpc:execute_call/4` MFA, forwards the request onto this channel
//! instead of applying it BEAM-natively (the same producer/consumer split C11
//! uses for node events). Wiring that scheduler-side forward into the daemon's
//! dist drain is the follow-on the design doc records; the host + the seam it
//! drives land here, proven end-to-end by the roundtrip test against a real
//! `Scheduler`.
//!
//! - [`SupervisedErpcHost`] -- a `RustProcess` whose only job is lifecycle: on
//!   exit, `Drop` closes the inbound channel so the drive loop ends. It owns no
//!   registered name (erpc has no singleton gen_server; it is a per-request
//!   spawn handler).
//!
//! - The tokio drive task ([`drive`], private) -- owns the erly `ErpcHost` + a
//!   [`DreamSubstrateTx`]. It `recv().await`s each inbound [`SpawnRequest`],
//!   feeds it to `ErpcHost::handle_event` (which decodes the erpc MFA, allocates
//!   the work pid, dispatches the consumer's async handler via `tokio::spawn`,
//!   and replies `Accepted`/`Refused` via `reply_spawn_request`), then drains any
//!   completed results via `ErpcHost::drain_results` (-> `exit(work_pid, ...)`).
//!   A periodic drain also fires on a short tick so a result that completes
//!   between inbound events is still delivered promptly.

use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_node_substrate::{DreamSubstrateTx, HostOpSender};
use dreamvm_process::{PidGenerator, SpawnOpts};
use dreamvm_rust_process::spawn_rust_process;
use dreamvm_sched::Scheduler;
use erly_erpc_host_tokio::ErpcHost;
use erly_etf::Term as EtfTerm;
use erly_node_substrate::{SpawnRequest, SubstrateEvent};
use erly_symbols::Pid as ErlPid;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::SubstrateWiring;

/// How often the drive loop drains completed erpc results when no inbound spawn
/// request is arriving. A result that completes between inbound events is held
/// in the `ErpcHost`'s bounded channel until the next `drain_results`; this tick
/// bounds that latency without busy-spinning. Inbound events drain eagerly, so
/// this only matters for the gap between an accept and the handler finishing.
const RESULT_DRAIN_TICK: Duration = Duration::from_millis(5);

/// The async handler an `erpc:execute_call(Ref, M, F, A)` dispatches to.
///
/// Mirrors erly's `ErpcHost::build` handler bound: it receives the decoded
/// [`ErpcCall`](erly_erpc_host_tokio::ErpcCall) and returns the result `Term`
/// the requester's `erpc:call` unwraps as the return value. A panic (at the
/// closure or future level) is caught and translated to the OTP erpc error
/// reply, so a handler that crashes does not take down the drive task.
pub use erly_erpc_host_tokio::ErpcCall;

/// The producer half that feeds inbound erpc [`SpawnRequest`]s to the host.
///
/// Held by the scheduler-side forward (or, in the roundtrip test, the test
/// driver). Cloneable so multiple producers (e.g. a future per-connection
/// inbound) can push onto the one host. When every clone drops, the drive loop's
/// `recv().await` returns `None` and the loop ends.
#[derive(Clone)]
pub struct ErpcHostHandle {
    inbound_tx: UnboundedSender<SpawnRequest>,
}

impl ErpcHostHandle {
    /// Forward an inbound erpc [`SpawnRequest`] to the drive task.
    ///
    /// Returns `false` if the drive task has already ended (every handle and the
    /// supervisor dropped); the request is then discarded -- the correct degraded
    /// behaviour when the host is shutting down.
    pub fn forward(&self, request: SpawnRequest) -> bool {
        self.inbound_tx.send(request).is_ok()
    }
}

/// The `RustProcess` that supervises the erpc host drive task.
///
/// It holds the inbound sender; its lifecycle owns the drive task's. On exit,
/// `Drop` closes the inbound channel (when the last [`ErpcHostHandle`] is also
/// gone) so the drive loop ends. It registers no name and has no mailbox
/// protocol -- erpc requests arrive on the typed channel, not the mailbox.
///
/// Built in two steps -- [`Self::new`] (before `spawn_rust_process`) then
/// [`Self::start`] (after, to launch the drive task) -- matching the sibling
/// hosts' construction order, though erpc needs no name registration so the
/// supervisor pid is used only for the `RustProcess` slot.
pub struct SupervisedErpcHost {
    /// Kept alive for the process's lifetime so the channel stays open while the
    /// supervisor lives; dropped on exit to (with any handles) close it.
    _inbound_keepalive: UnboundedSender<SpawnRequest>,
}

/// The receiver half of the inbound bridge, returned by [`SupervisedErpcHost::new`]
/// and consumed by [`SupervisedErpcHost::start`].
pub struct ErpcHostInbound {
    rx: UnboundedReceiver<SpawnRequest>,
}

impl SupervisedErpcHost {
    /// Build the inbound bridge and return the supervisor `RustProcess`, the
    /// inbound receiver, and a producer [`ErpcHostHandle`].
    ///
    /// No tokio task runs yet. Call [`Self::start`] with the supervisor pid (from
    /// `spawn_rust_process`) + the returned [`ErpcHostInbound`] to launch the
    /// drive task. The [`ErpcHostHandle`] is given to whoever forwards inbound
    /// erpc spawn requests (the scheduler dist drain, or the test driver).
    #[must_use]
    pub fn new() -> (Self, ErpcHostInbound, ErpcHostHandle) {
        let (inbound_tx, rx) = unbounded_channel::<SpawnRequest>();
        (
            Self {
                _inbound_keepalive: inbound_tx.clone(),
            },
            ErpcHostInbound { rx },
            ErpcHostHandle { inbound_tx },
        )
    }

    /// Launch the drive task with the consumer's async call handler.
    ///
    /// `supervisor_pid` is the pid `spawn_rust_process` registered the
    /// `RustProcess` under; the watcher exits it abnormally on a panic (P2
    /// exit-to-peers). `inbound` is the receiver half from [`Self::new`].
    /// `wiring` bundles the scheduler-side inputs; the erpc host is push-only (it
    /// never gates on an authoritative arbitrary-pid read), so `wiring.query_tx`
    /// is unused. `handler` is the async `erpc:execute_call` body -- it receives
    /// the decoded [`ErpcCall`] and returns the result `Term`. `runtime` is the
    /// tokio handle the drive task is spawned onto.
    pub fn start<F, Fut>(
        supervisor_pid: ErlPid,
        inbound: ErpcHostInbound,
        wiring: SubstrateWiring,
        handler: F,
        runtime: &Handle,
    ) where
        F: Fn(ErpcCall) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = EtfTerm> + Send + 'static,
    {
        let SubstrateWiring {
            host_op_tx,
            pid_gen,
            atom_table,
            // The erpc host is push-only (no authoritative-read hatch).
            query_tx: _,
        } = wiring;

        // P2 exit-to-peers: the supervisor pid was minted before this task
        // starts, so the watcher can exit it abnormally on a panic.
        let exit_route = Some(crate::supervise::HostExitRoute {
            pid: supervisor_pid,
            host_op_tx: host_op_tx.clone(),
        });
        crate::supervise::spawn_supervised(
            runtime,
            "erpc",
            exit_route,
            drive(
                inbound.rx,
                host_op_tx,
                pid_gen,
                atom_table,
                ErpcHost::build(handler),
            ),
        );
    }
}

impl Drop for SupervisedErpcHost {
    /// On process exit, drop the keepalive sender. The drive loop ends once this
    /// AND every [`ErpcHostHandle`] are gone (the channel then closes and
    /// `recv().await` returns `None`).
    fn drop(&mut self) {
        // Dropping `_inbound_keepalive` is the supervisor's half of the signal.
    }
}

impl dreamvm_rust_process::RustProcess for SupervisedErpcHost {
    /// erpc requests arrive on the typed inbound channel, not the mailbox, so a
    /// mailbox message to the supervisor is not part of the protocol; drop it
    /// without reply (an info message). Returns no inline replies: the reply path
    /// is the `HostOp` channel.
    fn handle_message(&mut self, _msg: dreamvm_term::Term) -> Vec<dreamvm_term::Term> {
        Vec::new()
    }
}

/// Boot the erpc host into a live [`Scheduler`] as an INERT, registered presence
/// (ADR 0015 C9; K-C C-1).
///
/// # The fall-through contract (why this install is deliberately inert)
///
/// An inbound cluster `erpc:call(Node, M, F, A)` lowers to a
/// `DOP_SPAWN_REQUEST` of `erpc:execute_call/4`. DREAM already serves that
/// request BEAM-natively: the scheduler's inbound-`DOP_SPAWN_REQUEST` drain
/// applies the MFA as ordinary loaded bytecode, so the full `erpc`/`rpc`
/// surface (every `M:F(A)`) round-trips correctly today
/// (`crates/dreamvm-acceptance/tests/rpc_erpc_surface_diff.rs`).
///
/// This install therefore does NOT intercept the inbound spawn request: it
/// spawns the [`SupervisedErpcHost`] as a driven `RustProcess` (so the host is
/// present + supervised + its drive task is live) and returns the
/// [`ErpcHostHandle`], but it wires NOTHING onto the scheduler's dist drain.
/// With no producer forwarding inbound `erpc:execute_call` spawn requests onto
/// the handle, the BEAM-native path stays the front door for every MFA -- the
/// host can only ever serve what is explicitly forwarded to it, and nothing is.
///
/// This is the safe shape the K-C re-dispatch mandates: a PARTIAL host that
/// forks `erpc:execute_call/4` to a handler answering only a subset returns
/// `{badrpc, undef}` for everything else, regressing the surface diff. An inert
/// presence cannot regress: the host is installed/registered/available for a
/// future scheduler-side forward to consume, while the working BEAM-native
/// dispatch is untouched.
///
/// The `RESULT_DRAIN_TICK` self-heals an empty drive loop (no inbound, no
/// results), so the task idles cheaply until the supervisor drops.
///
/// Returns the supervisor pid (for `whereis`/liveness proofs) and the
/// [`ErpcHostHandle`] (kept by the caller so a future dist-drain forward has a
/// producer). The caller must run at least one scheduler slot after this for the
/// `RustProcess` spawn to settle.
///
/// `runtime` is the tokio handle the drive task runs on; it must outlive the
/// scheduler and be multi-threaded so the host task makes progress concurrently
/// with the synchronous `run_one` driver.
///
/// # Errors
///
/// Returns a process-limit error when the VM has no slot for the host.
pub fn install_erpc_host(
    sched: &mut Scheduler,
    runtime: &Handle,
) -> Result<(ErlPid, ErpcHostHandle), dreamvm_process::SpawnLimitError> {
    let (supervised, inbound, handle) = SupervisedErpcHost::new();
    let (supervisor_pid, host) =
        spawn_rust_process(supervised, SpawnOpts::default(), sched.process_table_mut())?;

    // The inert handler: nothing forwards inbound spawn requests onto the
    // handle, so this is never invoked. It returns an `undef`-shaped erpc error
    // term so that IF a future scheduler-side forward routes an MFA here before
    // the host implements it, the result is a defined error value rather than a
    // panic. erpc decodes `{Ref, error, Reason, Stack}` via the monitor-down
    // path; an inert handler returning a bare term is never reached today.
    SupervisedErpcHost::start(
        supervisor_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            // Push-only host; no authoritative-read hatch (ADR 0015 C10).
            query_tx: None,
        },
        |_call: ErpcCall| async move {
            EtfTerm::Atom(erly_symbols::Atom::from_utf8(b"undef").expect("static atom 'undef'"))
        },
        runtime,
    );

    sched.install_rust_host(Box::new(host), "erpc");
    Ok((supervisor_pid, handle))
}

/// The tokio drive loop: owns the erly `ErpcHost` + the `DreamSubstrateTx`,
/// dispatches each inbound spawn request, and drains completed results.
///
/// Runs until the inbound channel closes (the supervisor + every handle dropped).
/// On each inbound [`SpawnRequest`] it calls `ErpcHost::handle_event` then
/// `drain_results`; a `RESULT_DRAIN_TICK` timer also drains so a result that
/// completes between inbound events is delivered without waiting for the next.
async fn drive(
    mut inbound_rx: UnboundedReceiver<SpawnRequest>,
    host_op_tx: HostOpSender,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    mut host: ErpcHost,
) {
    let mut tx = DreamSubstrateTx::new(host_op_tx, pid_gen, Arc::clone(&atom_table));
    let mut tick = tokio::time::interval(RESULT_DRAIN_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            inbound = inbound_rx.recv() => {
                let Some(request) = inbound else {
                    // Channel closed: supervisor + handles gone. Drain any final
                    // results, then end the loop.
                    let _ = host.drain_results(&mut tx);
                    break;
                };
                // handle_event decodes the erpc MFA, allocates the work pid,
                // dispatches the handler via tokio::spawn, and replies
                // Accepted/Refused via reply_spawn_request -> HostOp::SpawnReply
                // { requester } -> C2's drain (PendingDistSpawnReply with the real
                // requester `to`). An Err is a closed HostOp channel (scheduler
                // gone); the next recv() then also ends the loop.
                if host.handle_event(&mut tx, SubstrateEvent::SpawnRequest { request: Box::new(request) }).is_err() {
                    break;
                }
                // Eagerly drain in case a handler already completed.
                let _ = host.drain_results(&mut tx);
            }
            _ = tick.tick() => {
                // Deliver any results that completed since the last drain.
                if host.drain_results(&mut tx).is_err() {
                    break;
                }
            }
        }
    }
}
