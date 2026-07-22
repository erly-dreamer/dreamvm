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
//! The incarnation reported with those stats belongs to the VM. It advances
//! when this supervised body restarts, but a separate `Vm` in the same host
//! starts its own sequence at one.

use std::sync::Arc;
use std::time::Duration;

use dreamvm_host_runtime::{ExitReason, Fiber, NativeFiber, Node};
use dreamvm_messaging::{Delivery, Request};
use dreamvm_nif::{Decode, Encode};
use dreamvm_term::{OffHeapTerm, Term as DreamTerm};
use erly_etf::Term as EtfTerm;

/// How long the body blocks on its mailbox before waking to sweep. Short enough
/// that a dashboard render a few seconds after boot always sees a non-zero sweep
/// count, long enough that an idle daemon is not spinning.
pub const SWEEP_MS: u64 = 250;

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
    fn run(fib: &mut Fiber<'_>, _node: Node, init_args: EtfTerm) -> Result<(), ExitReason> {
        let (_application_args, incarnation) = decode_registered_init(init_args)
            .expect("doc_watcher is started only by its private VM-aware factory");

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
                        WatchCall::Stats => {
                            WatchReply::Stats(docs_seen, bytes_seen, sweeps, incarnation)
                        }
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

const REGISTERED_INIT_TAG: &str = "$dreamvm_tokenboard_doc_watcher_init";

fn registered_init(application_args: OffHeapTerm, incarnation: i64) -> OffHeapTerm {
    OffHeapTerm::detach(&DreamTerm::tuple(vec![
        DreamTerm::atom(erly_symbols::Atom::known(REGISTERED_INIT_TAG)),
        application_args.into_term(),
        DreamTerm::binary(incarnation.to_be_bytes().to_vec()),
    ]))
}

fn decode_registered_init(mut init: EtfTerm) -> Option<(EtfTerm, i64)> {
    let mut fields = match &mut init {
        EtfTerm::Tuple(fields) => std::mem::take(fields),
        _ => return None,
    };
    if fields.len() != 3
        || !matches!(&fields[0], EtfTerm::Atom(tag) if tag.as_str() == REGISTERED_INIT_TAG)
    {
        return None;
    }
    let mut incarnation = fields.pop()?;
    let bytes = match &mut incarnation {
        EtfTerm::Binary(bytes) => std::mem::take(bytes),
        _ => return None,
    };
    let bytes: [u8; 8] = bytes.try_into().ok()?;
    let application_args = fields.pop()?;
    Some((application_args, i64::from_be_bytes(bytes)))
}

// Reserve from the VM-owned sequence immediately before the named fiber spawn.
// A failed registration restores the reservation; a successful body receives
// the value through a private init envelope and keeps the ordinary public
// `dreamvm:spawn_native` child-spec protocol unchanged.
inventory::submit! {
    dreamvm_host_runtime::NativeChildType {
        name: "doc_watcher",
        factory: |sched, name, init_args, runtime| {
            let table = Arc::clone(&sched.arc_environment().persistent_term_table);
            let incarnation =
                crate::incarnation::next(&table, crate::incarnation::Service::DocWatcher);
            let result = dreamvm_host_runtime::spawn_native_fiber::<DocWatcher>(
                sched,
                name,
                registered_init(init_args, incarnation),
                runtime,
            );
            if result.is_err() {
                crate::incarnation::rollback(
                    &table,
                    crate::incarnation::Service::DocWatcher,
                    incarnation,
                );
            }
            result
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_init_preserves_application_args_and_incarnation() {
        let init = registered_init(OffHeapTerm::detach(&DreamTerm::nil()), 42);
        let dreamvm_term::ReprView::Tuple(fields) = init.as_term().view() else {
            panic!("registered init must be a tuple")
        };
        assert_eq!(fields[1], DreamTerm::nil());
        assert_eq!(fields[2].as_binary(), Some(42_i64.to_be_bytes().as_slice()));

        let raw = EtfTerm::Tuple(vec![
            EtfTerm::Atom(erly_symbols::Atom::known(REGISTERED_INIT_TAG)),
            EtfTerm::Nil,
            EtfTerm::Binary(42_i64.to_be_bytes().to_vec()),
        ]);
        assert_eq!(decode_registered_init(raw), Some((EtfTerm::Nil, 42)));
    }
}
