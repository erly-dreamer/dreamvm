//! Tokenboard's native fiber process.
//!
//! ## What this is, and why it is not a gen_server
//!
//! The Elixir supervision tree starts this process with the same MFA child-spec
//! shape as the Rust gen_server next door:
//!
//! ```elixir
//! %{id: :doc_watcher,
//!   start: {:dreamvm, :spawn_native, [:doc_watcher, [], :doc_watcher]},
//!   restart: :permanent}
//! ```
//!
//! From Elixir, `GenServer.call(:doc_watcher, :stats)` works just like
//! `GenServer.call(:pool_manager, :stats)`. The caller does not need to know
//! which native process style implements the service.
//!
//! The Rust implementations do differ. A gen_server is a callback table: it
//! hands control back to the VM between messages, so any state that must survive
//! a message lives in an explicit state struct. This body is straight-line code
//! on a VM-owned coroutine stack: a `loop` with a receive that suspends, local
//! variables that live across the block, and a timeout arm. It reads like a
//! thread without parking an OS thread; the scheduler polls the suspended
//! coroutine as a BEAM process.
//!
//! ## Periodic sweeps
//!
//! [`SWEEP_MS`] gives the receive a deadline, and each timeout increments the
//! sweep count returned by [`WatchReply::Stats`]. The dashboard can use that
//! count to show that the scheduler continues to resume the fiber over time.

use std::sync::atomic::{AtomicI64, Ordering};

use dreamvm_host_runtime::{Deadline, ExitReason, Fiber, NativeFiber, Node};
use dreamvm_messaging::{Delivery, Request};
use dreamvm_nif::{Decode, Encode};
use erly_etf::Term as EtfTerm;

/// How long the body blocks on its mailbox before waking to sweep. Short enough
/// that a dashboard render a few seconds after boot always sees a non-zero sweep
/// count, long enough that an idle daemon is not spinning.
pub const SWEEP_MS: u64 = 250;

/// How many `doc_watcher` bodies have started in this host process.
///
/// The counter outlives individual fibers so a restart is observable. It is
/// shared by all VMs in the host process.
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
    /// `sweeps` increases as the scheduler resumes the coroutine after receive
    /// timeouts.
    Stats(i64, i64, i64, i64),
}

/// The fiber. Its state is three locals on the coroutine stack; there is
/// no `State` struct, because there is no callback boundary to carry state
/// across.
pub struct DocWatcher;

impl NativeFiber for DocWatcher {
    fn run(fib: &mut Fiber<'_>, _node: Node, _init_args: EtfTerm) -> Result<(), ExitReason> {
        let incarnation = INCARNATIONS.fetch_add(1, Ordering::SeqCst) + 1;

        // On a gen_server these three values would be fields threaded through
        // every callback.
        let mut docs_seen: i64 = 0;
        let mut bytes_seen: i64 = 0;
        let mut sweeps: i64 = 0;

        loop {
            // This receive suspends the coroutine without blocking an OS
            // thread. The deadline provides the periodic sweep above.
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
                    let _ = fib.reply(from, &reply);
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

// Register the fiber in the same link-time registry used by native gen_servers,
// keeping `dreamvm:spawn_native` independent of the implementation style.
dreamvm_host_runtime::register_native_fiber!(doc_watcher, DocWatcher);
