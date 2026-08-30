//! VM-local host for incoming `erpc` spawn requests.
//!
//! A remote `erpc:call(Node, M, F, A)` arrives as a distribution
//! `DOP_SPAWN_REQUEST` for `erpc:execute_call/4`. [`ErpcHostHandle`] forwards
//! that typed request to a Tokio drive task backed by
//! [`erly_erpc_host_tokio::ErpcHost`]. The host validates the request, creates a
//! node-valid work pid, runs the configured async handler, and returns the OTP
//! spawn-request result through [`DreamSubstrateTx`].
//!
//! The spawn reply retains the pid of the process that issued the request; the
//! correlation reference alone is not enough to route OTP's
//! `DOP_SPAWN_REPLY`. After acceptance, the requester monitors the work pid.
//! Completion exits that pid with `{Ref, return, Value}` or the corresponding
//! error tuple, which `erpc:call` decodes from the monitor result.
//!
//! [`SupervisedErpcHost`] owns lifecycle only; `erpc` has no singleton
//! gen-server name. Dropping the supervisor closes the request channel and ends
//! the drive task. The task drains completions after each request and on a short
//! periodic tick so a result does not wait for another inbound call.
//!
//! The standard installer does not replace DREAM's complete BEAM-native
//! `erpc:execute_call/4` path with a partial Rust handler. Requests reach this
//! host only when a caller explicitly forwards them through [`ErpcHostHandle`].

use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_node_substrate::{DreamSubstrateTx, HostOpSender};
use dreamvm_process::{PidGenerator, SpawnOpts};
use dreamvm_sched::{RootRustHostConfig, Scheduler};
use dreamvm_term::Pid as DreamPid;
use erly_erpc_host_tokio::ErpcHost;
use erly_etf::Term as EtfTerm;
use erly_node_substrate::{SpawnRequest, SubstrateEvent};
use erly_symbols::NodeName;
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
    inbound_tx: UnboundedSender<InboundSpawnRequest>,
}

struct InboundSpawnRequest {
    peer_node: NodeName,
    request: SpawnRequest,
}

impl ErpcHostHandle {
    /// Forward an inbound erpc [`SpawnRequest`] to the drive task.
    ///
    /// `peer_node` is the admitted distribution connection that carried the
    /// request. It is retained independently of `request.from`, which is the
    /// semantic requester placed in the reply frame.
    ///
    /// Returns `false` if the drive task has already ended (every handle and the
    /// supervisor dropped); the request is then discarded -- the correct degraded
    /// behaviour when the host is shutting down.
    pub fn forward(&self, peer_node: NodeName, request: SpawnRequest) -> bool {
        self.inbound_tx
            .send(InboundSpawnRequest { peer_node, request })
            .is_ok()
    }
}

/// The `RustProcess` that supervises the erpc host drive task.
///
/// It holds the inbound sender; its lifecycle owns the drive task's. On exit,
/// `Drop` closes the inbound channel (when the last [`ErpcHostHandle`] is also
/// gone) so the drive loop ends. It registers no name and has no mailbox
/// protocol -- erpc requests arrive on the typed channel, not the mailbox.
///
/// Built in two steps: [`Self::new`] returns the host and bridge, then
/// [`Self::start`] receives the pid assigned by typed scheduler admission and
/// launches the task. Erpc needs no name registration, so the supervisor pid
/// is used only for the `RustProcess` slot.
pub struct SupervisedErpcHost {
    /// Kept alive for the process's lifetime so the channel stays open while the
    /// supervisor lives; dropped on exit to (with any handles) close it.
    _inbound_keepalive: UnboundedSender<InboundSpawnRequest>,
}

/// The receiver half of the inbound bridge, returned by [`SupervisedErpcHost::new`]
/// and consumed by [`SupervisedErpcHost::start`].
pub struct ErpcHostInbound {
    rx: UnboundedReceiver<InboundSpawnRequest>,
}

impl SupervisedErpcHost {
    /// Build the inbound bridge and return the supervisor `RustProcess`, the
    /// inbound receiver, and a producer [`ErpcHostHandle`].
    ///
    /// No tokio task runs yet. Call [`Self::start`] with the supervisor pid from
    /// typed scheduler admission and the returned [`ErpcHostInbound`] to launch
    /// the drive task. The [`ErpcHostHandle`] is given to whoever forwards inbound
    /// erpc spawn requests (the scheduler dist drain, or the test driver).
    #[must_use]
    pub fn new() -> (Self, ErpcHostInbound, ErpcHostHandle) {
        let (inbound_tx, rx) = unbounded_channel::<InboundSpawnRequest>();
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
    /// `supervisor_pid` is the pid assigned by scheduler admission; the watcher
    /// exits it abnormally on a panic (P2
    /// exit-to-peers). `inbound` is the receiver half from [`Self::new`].
    /// `wiring` bundles the scheduler-side inputs; the erpc host is push-only (it
    /// never gates on an authoritative arbitrary-pid read), so `wiring.query_tx`
    /// is unused. `handler` is the async `erpc:execute_call` body -- it receives
    /// the decoded [`ErpcCall`] and returns the result `Term`. `runtime` is the
    /// tokio handle the drive task is spawned onto.
    pub fn start<F, Fut>(
        supervisor_pid: DreamPid,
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

        let drive_pid = supervisor_pid.clone();
        // P2 exit-to-peers: the supervisor pid was minted before this task
        // starts, so the watcher can exit it abnormally on a panic.
        let exit_route = Some(crate::supervise::HostExitRoute::terminal_producer(
            supervisor_pid,
            host_op_tx.clone(),
        ));
        crate::supervise::spawn_supervised(
            runtime,
            "erpc",
            exit_route,
            drive(
                inbound.rx,
                host_op_tx,
                pid_gen,
                atom_table,
                drive_pid,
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_message(&mut self, _msg: dreamvm_term::Term) -> Vec<dreamvm_term::Term> {
        Vec::new()
    }

    /// Consume selected mailbox ownership even though erpc has no mailbox
    /// protocol. The typed request channel remains the only request ingress.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn handle_message_owned(
        &mut self,
        _msg: dreamvm_term::OwnedTerm,
    ) -> Vec<dreamvm_term::OwnedTerm> {
        Vec::new()
    }
}

/// Install the optional erpc host without replacing BEAM-native dispatch.
///
/// # Dispatch contract
///
/// An inbound cluster `erpc:call(Node, M, F, A)` lowers to a
/// `DOP_SPAWN_REQUEST` of `erpc:execute_call/4`. DREAM already serves that
/// request BEAM-natively: the scheduler's inbound-`DOP_SPAWN_REQUEST` drain
/// applies the MFA as ordinary loaded bytecode, so the full `erpc`/`rpc`
/// surface (every `M:F(A)`) round-trips correctly today
/// (`crates/dreamvm-acceptance/tests/rpc_erpc_surface_diff.rs`).
///
/// This install therefore does not intercept inbound spawn requests. It spawns
/// the [`SupervisedErpcHost`] as a driven `RustProcess` and returns the
/// [`ErpcHostHandle`], but does not wire that handle into the distribution
/// drain.
/// With no producer forwarding inbound `erpc:execute_call` spawn requests onto
/// the handle, the BEAM-native path stays the front door for every MFA -- the
/// host can only ever serve what is explicitly forwarded to it, and nothing is.
///
/// A partial handler would turn otherwise valid calls into `{badrpc, undef}`.
/// Keeping forwarding explicit preserves the complete BEAM-native behavior
/// until a Rust handler can cover the same request surface.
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
/// Returns a process-admission-capacity error when the VM cannot seat the host.
///
/// # Panics
///
/// Panics if the literal `undef` byte string fails `Atom::from_utf8`
/// (invalid UTF-8 or over the 255-character OTP atom cap). Neither holds
/// for this compiled-in literal, so the panic is unreachable in practice.
pub fn install_erpc_host(
    sched: &mut Scheduler,
    runtime: &Handle,
) -> Result<(DreamPid, ErpcHostHandle), dreamvm_process::SpawnLimitError> {
    let (supervised, inbound, handle) = SupervisedErpcHost::new();
    let supervisor_pid = sched
        .admit_root_rust_host(
            supervised,
            RootRustHostConfig::new(SpawnOpts::default(), "erpc"),
        )
        .map_err(crate::unnamed_root_host_error)?;

    // The inert handler: nothing forwards inbound spawn requests onto the
    // handle, so this is never invoked. It returns an `undef`-shaped erpc error
    // term so that IF a future scheduler-side forward routes an MFA here before
    // the host implements it, the result is a defined error value rather than a
    // panic. erpc decodes `{Ref, error, Reason, Stack}` via the monitor-down
    // path; an inert handler returning a bare term is never reached today.
    crate::finish_root_host_start(sched, &supervisor_pid, |sched| {
        SupervisedErpcHost::start(
            supervisor_pid.clone(),
            inbound,
            SubstrateWiring {
                host_op_tx: sched.host_op_sender(),
                pid_gen: sched.arc_pid_gen(),
                atom_table: sched.arc_atom_table(),
                // This host sends effects but does not query scheduler-owned state.
                query_tx: None,
            },
            |_call: ErpcCall| async move {
                EtfTerm::Atom(erly_symbols::Atom::from_utf8(b"undef").expect("static atom 'undef'"))
            },
            runtime,
        );
    });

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
    mut inbound_rx: UnboundedReceiver<InboundSpawnRequest>,
    host_op_tx: HostOpSender,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    supervisor_pid: DreamPid,
    mut host: ErpcHost,
) {
    let mut tx = DreamSubstrateTx::with_self_pid(
        host_op_tx,
        pid_gen,
        Arc::clone(&atom_table),
        supervisor_pid.clone(),
    );
    let mut tick = tokio::time::interval(RESULT_DRAIN_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            inbound = inbound_rx.recv() => {
                let Some(InboundSpawnRequest { peer_node, request }) = inbound else {
                    // Channel closed: supervisor + handles gone. Drain any final
                    // results, then end the loop.
                    let _ = host.drain_results(&mut tx);
                    break;
                };
                // handle_event decodes the erpc MFA, allocates the work pid,
                // dispatches the handler via tokio::spawn, and replies
                // Accepted or Refused through a SpawnReply operation carrying
                // the real requester pid. An error is a closed host-operation channel (scheduler
                // gone); the next recv() then also ends the loop.
                let request_ref = request.ref_.clone();
                tx.remember_spawn_request_peer(request_ref.clone(), peer_node);
                if host.handle_event(&mut tx, SubstrateEvent::SpawnRequest { request: Box::new(request) }).is_err() {
                    tx.forget_spawn_request_peer(&request_ref);
                    break;
                }
                tx.forget_spawn_request_peer(&request_ref);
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
