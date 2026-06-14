//! Async-accept completion inbox for `prim_inet:async_accept/2`.
//!
//! # What this is
//!
//! A process-global MPSC buffer that async accept tasks push
//! `{inet_async, ListenSocket, Ref, Result}` completions onto, and the
//! scheduler drains at slot entry to deliver them to the waiting caller's
//! mailbox.
//!
//! The mechanism is shape-agnostic (a `(Pid, Term)` pair delivered
//! verbatim), and `prim_tty`'s select watcher (`dreamvm-bif-erlang::
//! prim_tty::arm_select_watcher`) rides the same channel for its
//! `{select, TTY, Ref, ready_input}` notifications -- the `enif_select`
//! equivalent. If a third non-inet producer appears, rename this module
//! to reflect the generic task-to-mailbox delivery role.
//!
//! # Why it lives here (layer placement)
//!
//! The producer is a tokio task spawned inside `dreamvm-bif-inet` (layer 6)
//! when `prim_inet:async_accept/2` is called. The consumer is the scheduler
//! (`dreamvm-sched`, layer 7). Both sides already depend on
//! `dreamvm-resources` (layer 5); placing this module here avoids any
//! inverted edge, matching the same rationale as [`crate::socket_delivery`]
//! and [`crate::dist_inbox`].
//!
//! # Sans-IO
//!
//! No async, no I/O. Only `std::sync::Mutex` and `Arc`. Per ADR 0002 the
//! layer-5 crates are foundation tier.
//!
//! # OTP shape
//!
//! `prim_inet:async_accept/2` calls `ctl_cmd(L, ?INET_REQ_ACCEPT, ...)`.
//! The C driver posts `{inet_async, ListenSocket, Ref, {ok, AcceptedSocket}}`
//! (on success) or `{inet_async, ListenSocket, Ref, {error, Reason}}` (on
//! failure) to the caller's mailbox (`async_reply` in `inet_drv.c`).
//!
//! OTP source: `erts/emulator/drivers/common/inet_drv.c` `async_reply`;
//! `erts/preloaded/src/prim_inet.erl` `async_accept/2`.

use std::sync::Mutex;
use std::sync::OnceLock;

use dreamvm_term::{Pid, Term};

/// One completed `async_accept` result pending delivery to the caller.
#[derive(Debug, Clone)]
pub struct InetAsyncCompletion {
    /// The process that called `prim_inet:async_accept/2` and awaits the
    /// `{inet_async, ...}` message.
    pub to: Pid,
    /// The fully-formed `{inet_async, ListenSocket, Ref, Result}` term ready
    /// for insertion into the caller's mailbox.
    pub msg: Term,
}

/// Process-global inbox backed by `Arc<Mutex<Vec>>`.
fn inbox() -> &'static Mutex<Vec<InetAsyncCompletion>> {
    static INBOX: OnceLock<Mutex<Vec<InetAsyncCompletion>>> = OnceLock::new();
    INBOX.get_or_init(|| Mutex::new(Vec::new()))
}

/// Push one completed `async_accept` result.
///
/// Called from a tokio worker task after the accept future resolves.
/// Never blocks beyond the time to acquire the mutex (no I/O, no `.await`).
pub fn push(to: Pid, msg: Term) {
    inbox()
        .lock()
        .expect("inet_async_inbox poisoned")
        .push(InetAsyncCompletion { to, msg });
}

/// Drain all pending completions in one lock acquisition.
///
/// Returns the full buffer (empty `Vec` if nothing is queued). Called by
/// the scheduler at slot entry, never in async context.
pub fn drain() -> Vec<InetAsyncCompletion> {
    std::mem::take(&mut inbox().lock().expect("inet_async_inbox poisoned"))
}

/// Drain only the completions whose destination process satisfies `keep`,
/// leaving the rest queued for another scheduler's slot.
///
/// # Why the destination filter exists (multi-scheduler correctness)
///
/// This inbox is process-global (one buffer shared by the `N` scheduler
/// threads), but the `prim_inet:async_accept/2` caller awaiting an
/// `{inet_async, ...}` reply lives in exactly one scheduler's process table.
/// A scheduler that drained a completion for a process it does not own would
/// find the destination absent from its local table and drop the message --
/// the accepted connection's reply is lost and the acceptor hangs.
///
/// `keep` lets each scheduler take only its own completions
/// (`ProcessTable::home_is_local`), leaving every other completion queued for
/// the owning scheduler. At `N == 1` the call site passes `|_| true`, so the
/// behaviour is byte-identical to [`drain`].
pub fn drain_where(keep: impl Fn(&Pid) -> bool) -> Vec<InetAsyncCompletion> {
    let mut buf = inbox().lock().expect("inet_async_inbox poisoned");
    // Partition in place: matching completions move to `taken`, the rest stay
    // (order-preserving for both partitions, so per-destination FIFO holds).
    let mut taken = Vec::new();
    let mut remain = Vec::with_capacity(buf.len());
    for c in std::mem::take(&mut *buf) {
        if keep(&c.to) {
            taken.push(c);
        } else {
            remain.push(c);
        }
    }
    *buf = remain;
    taken
}
