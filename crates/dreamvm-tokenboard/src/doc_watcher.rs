//! `doc_watcher` -- the Tokenboard demo's FIBER-tier process (v0.8, acceptance
//! element 8).
//!
//! ## What this is, and why it is not a gen_server
//!
//! A process in the Elixir supervision tree, spawned by the same boring MFA
//! child spec as the Rust gen_server next door:
//!
//! ```elixir
//! %{id: :doc_watcher,
//!   start: {:dreamvm, :spawn_native, [:doc_watcher, [], :doc_watcher]},
//!   restart: :permanent}
//! ```
//!
//! From Elixir the two are indistinguishable -- `GenServer.call(:doc_watcher,
//! :stats)` answers exactly as `GenServer.call(:pool_manager, :stats)` does.
//! That IS element 8: from BEAM, you cannot tell which tier a native process
//! runs on.
//!
//! What differs is the Rust. A gen_server is a callback table: it hands control
//! back to the VM between messages, so any state that must survive a message
//! lives in an explicit `State` struct. This body is **straight-line blocking
//! code** on a VM-owned coroutine stack -- a `loop` with a receive that BLOCKS,
//! local variables that live across the block, and a timeout arm. It reads like
//! a thread and costs like a BEAM process, because the "block" is a coroutine
//! suspend polled by the scheduler, not an OS-thread park.
//!
//! ## The sweep is the liveness witness
//!
//! [`SWEEP_MS`] gives the receive a deadline; each timeout bumps a sweep count.
//! So the fiber's body is not just *reachable*, it is REPEATEDLY RESUMED by the
//! scheduler over wall-clock time, and the dashboard can see that from outside.
//! That matters here more than it would elsewhere: the bug that held element 8
//! back for a milestone (a boot-spawned fiber pinning to the boot thread, then
//! being resumed from the run-loop thread) is precisely a bug in *who resumes
//! this body*. A sweep count that climbs is the observable that says the fix
//! holds in a real daemon -- and on a DEBUG daemon, a wrong-thread resume aborts
//! rather than lying (`dreamvm_fiber::FiberFuture`, ADR 0033).
//!
//! ## The boot phase's one stated deviation
//!
//! This service is spawned while the daemon deliberately defers fiber polls
//! until its scheduler reaches the final OS thread. In that phase
//! `dreamvm:spawn_native` answers `{ok, Pid}` after pid/name/link creation; a
//! body failure before its first receive therefore arrives later as an EXIT.
//! Runtime-phase fiber spawns wait off-scheduler for the body init ack and fail
//! the start instead. The boot exception is documented in
//! `docs/rust-interop/known-issues.md`; the tier is experimental and element 8
//! does not gate.

use std::sync::atomic::{AtomicI64, Ordering};

use dreamvm_host_runtime::{Deadline, ExitReason, Fiber, NativeFiber, Node};
use dreamvm_messaging::{Delivery, Request};
use dreamvm_nif::{Decode, Encode};
use erly_etf::Term as EtfTerm;

/// How long the body blocks on its mailbox before waking to sweep. Short enough
/// that a dashboard render a few seconds after boot always sees a non-zero sweep
/// count, long enough that an idle daemon is not spinning.
pub const SWEEP_MS: u64 = 250;

/// How many times a `doc_watcher` body has STARTED in this VM -- the restart
/// witness, exactly as `pool_manager`'s incarnation counter is. Process-global
/// on purpose: it has to outlive the fiber to say anything about the fiber being
/// restarted.
static INCARNATIONS: AtomicI64 = AtomicI64::new(0);

/// The request protocol. Wire shapes are what an Elixir caller writes:
///
/// - `{:note, bytes}` -- record that a document of `bytes` was seen.
/// - `:stats` -- read the counters.
#[derive(Encode, Decode, Request, Clone)]
#[reply(WatchReply)]
pub enum WatchCall {
    /// Record a document of this many bytes.
    Note(i64),
    /// Read the counters.
    Stats,
}

/// The reply protocol.
#[derive(Encode, Decode, Clone)]
pub enum WatchReply {
    /// `{:noted, docs_seen}` -- the document was recorded.
    Noted(i64),
    /// `{:stats, docs_seen, bytes_seen, sweeps, incarnation}`.
    ///
    /// `sweeps` is the liveness witness: it climbs only if the scheduler keeps
    /// resuming the coroutine.
    Stats(i64, i64, i64, i64),
}

/// The fiber. Its whole state is three locals on the coroutine stack -- there is
/// no `State` struct, because there is no callback boundary to carry state
/// across. That is the ergonomic claim the tier exists to make.
pub struct DocWatcher;

impl NativeFiber for DocWatcher {
    fn run(fib: &mut Fiber<'_>, node: Node, _init_args: EtfTerm) -> Result<(), ExitReason> {
        let incarnation = INCARNATIONS.fetch_add(1, Ordering::SeqCst) + 1;

        // Straight-line state. On a gen_server these three would be fields on a
        // State struct threaded through every callback.
        let mut docs_seen: i64 = 0;
        let mut bytes_seen: i64 = 0;
        let mut sweeps: i64 = 0;

        loop {
            // The BLOCK. Reads like a thread; is a coroutine suspend the
            // scheduler polls. The timeout arm is what makes this shape awkward
            // to write as a gen_server (`{:noreply, state, timeout}` sugar,
            // re-armed on every callback) and natural here.
            let Ok(delivery) = fib.recv_for::<WatchCall>(Deadline::ms(SWEEP_MS)) else {
                sweeps += 1;
                continue;
            };

            match delivery {
                Delivery::Call { msg, from } => {
                    let reply = match msg {
                        WatchCall::Note(bytes) => {
                            docs_seen += 1;
                            bytes_seen += bytes.max(0);
                            WatchReply::Noted(docs_seen)
                        }
                        WatchCall::Stats => {
                            WatchReply::Stats(docs_seen, bytes_seen, sweeps, incarnation)
                        }
                    };
                    // A fiber has no `Env`, so it answers off-`Node` -- a
                    // non-blocking `try_send` onto the scheduler ingress, which
                    // is what makes it legal from a body running ON the
                    // scheduler thread.
                    let _ = from.reply_via(&node, &reply);
                }
                // A cast or a plain message: record it and carry on. A supervised
                // service must not die because something unexpected arrived --
                // the same open-world choice `pool_manager`'s `handle_foreign`
                // makes.
                Delivery::Cast(WatchCall::Note(bytes)) | Delivery::Info(WatchCall::Note(bytes)) => {
                    docs_seen += 1;
                    bytes_seen += bytes.max(0);
                }
                _ => {}
            }
        }
    }
}

// The one line that makes the fiber spawnable from BEAM -- the SAME link-time
// registry the gen_server arm uses, which is what makes `dreamvm:spawn_native`
// tier-agnostic.
dreamvm_host_runtime::register_native_fiber!(doc_watcher, DocWatcher);
