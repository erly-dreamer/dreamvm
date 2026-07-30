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
//!
use std::time::Duration;

use dreamvm_native::codec::{Bytes, Decode, Encode, OwnedTerm};
use dreamvm_native::messaging::{Delivery, Request};
use dreamvm_native::process::raw::{EtfTerm, NativeFiber, register_native_fiber};
use dreamvm_native::process::{ExitReason, Fiber, FiberCallError, FiberTimeout, Node, atom};

use crate::{ConfigCall, ConfigDeadline};

/// How long the body blocks on its mailbox before waking to sweep. Short enough
/// that a dashboard render a few seconds after boot always sees a non-zero sweep
/// count, long enough that an idle daemon is not spinning.
pub const SWEEP_MS: u64 = 250;

/// The request protocol, with the wire shapes an Elixir caller writes:
///
/// - `{:note, bytes}`: record that a document of `bytes` was seen.
/// - `:stats`: read the counters.
#[derive(Encode, Decode, Request, Clone)]
#[reply(WatchReply)]
pub enum WatchCall {
    /// Record a document of this many bytes.
    Note(i64),
    /// Read the counters.
    Stats,
    /// Fetch one value from the ordinary Elixir config server.
    ConfigFetch(Bytes, ConfigDeadline),
}

/// The reply protocol.
#[derive(Encode, Decode, Clone)]
pub enum WatchReply {
    /// `{:noted, docs_seen}`: the document was recorded.
    Noted(i64),
    /// `{:stats, docs_seen, bytes_seen, sweeps}`.
    ///
    /// `sweeps` increases as the scheduler resumes the coroutine after receive
    /// timeouts.
    Stats(i64, i64, i64),
    /// `{:config_ok, value}`.
    ConfigOk(i64),
    /// `:config_timeout`.
    ConfigTimeout,
    /// `{:config_error, reason}`.
    ConfigError(OwnedTerm),
}

/// The fiber. Its state is three locals on the coroutine stack; there is
/// no `State` struct, because there is no callback boundary to carry state
/// across.
pub struct DocWatcher;

impl NativeFiber for DocWatcher {
    fn run(fib: &mut Fiber<'_>, _node: Node, _init_args: EtfTerm) -> Result<(), ExitReason> {
        // On a gen_server these three values would be fields threaded through
        // every callback.
        let mut docs_seen: i64 = 0;
        let mut bytes_seen: i64 = 0;
        let mut sweeps: i64 = 0;

        loop {
            // This receive suspends the coroutine without blocking an OS
            // thread. The deadline provides the periodic sweep above.
            let Ok(delivery) = fib.recv_timeout::<WatchCall>(Duration::from_millis(SWEEP_MS))
            else {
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
                        WatchCall::Stats => WatchReply::Stats(docs_seen, bytes_seen, sweeps),
                        WatchCall::ConfigFetch(key, deadline) => fetch_config(fib, key, deadline),
                    };
                    let _ = fib.reply(from, &reply);
                }
                // A cast or a plain message: record it and carry on. A supervised
                // service need not die because an unexpected asynchronous
                // message arrived. The pool manager makes the same choice for
                // casts and info through the typed service defaults.
                Delivery::Cast(WatchCall::Note(bytes)) | Delivery::Info(WatchCall::Note(bytes)) => {
                    docs_seen += 1;
                    bytes_seen += bytes.max(0);
                }
                _ => {}
            }
        }
    }
}

fn fetch_config(fib: &mut Fiber<'_>, key: Bytes, deadline: ConfigDeadline) -> WatchReply {
    let result = match deadline {
        ConfigDeadline::Finite(milliseconds) => fib.call(
            atom("config_server"),
            ConfigCall::Get(key),
            Duration::from_millis(milliseconds),
        ),
        ConfigDeadline::Infinity => fib.call(
            atom("config_server"),
            ConfigCall::Get(key),
            FiberTimeout::infinity(),
        ),
    };

    match result {
        Ok(value) => WatchReply::ConfigOk(value),
        Err(FiberCallError::Timeout) => WatchReply::ConfigTimeout,
        Err(FiberCallError::ServerDown(reason)) => WatchReply::ConfigError(reason),
        Err(FiberCallError::Unroutable(_)) => {
            WatchReply::ConfigError(OwnedTerm::encode(&atom("noproc")))
        }
        Err(FiberCallError::Decode(_) | FiberCallError::InvalidReply) => {
            WatchReply::ConfigError(OwnedTerm::encode(&atom("bad_reply")))
        }
    }
}

register_native_fiber!(doc_watcher, DocWatcher);
