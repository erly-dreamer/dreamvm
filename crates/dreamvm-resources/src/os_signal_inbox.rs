//! OS-signal delivery inbox for `os:set_signal/2`.
//!
//! # What this is
//!
//! A process-global MPSC buffer that OS-signal watcher tasks (spawned by the
//! `os:set_signal/2` BIF when `handle` is requested) push signal name strings
//! onto, and the scheduler drains at slot entry to deliver `{notify, SignalAtom}`
//! to the `erl_signal_server` named process.
//!
//! # Why it lives here (layer placement)
//!
//! The producer is a tokio task spawned inside `dreamvm-bif-erlang` (layer 6)
//! when `os:set_signal(Signal, handle)` is called. The consumer is the scheduler
//! (`dreamvm-sched`, layer 7). Both sides already depend on `dreamvm-resources`
//! (layer 5); placing this module here avoids any inverted edge, matching the
//! same rationale as [`crate::inet_async_inbox`] and [`crate::socket_delivery`].
//!
//! # Sans-IO
//!
//! No async, no I/O. Only `std::sync::Mutex` and `OnceLock`. Per ADR 0002
//! the layer-5 crates are foundation tier and must stay sans-IO. The tokio
//! watcher task that feeds the inbox lives in `dreamvm-bif-erlang`.
//!
//! # OTP shape
//!
//! OTP's `erts_set_signal` (unix/sys.c) with type `handle` installs a
//! `generic_signal_handler` that calls `smp_sig_notify`. The notifier enqueues
//! `{notify, SignalAtom}` into the `erl_signal_server` process mailbox via
//! `signal_notify_requested`. DREAM replicates the same message shape:
//! `{notify, sigwinch}`, `{notify, sigcont}`, etc.
//!
//! OTP source: `erts/emulator/sys/unix/sys.c` `signal_notify_requested`.

use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

/// One OS-signal delivery event pending routing to `erl_signal_server`.
#[derive(Debug, Clone)]
pub struct OsSignalEvent {
    /// The Erlang atom name for the signal, e.g. `"sigwinch"`, `"sigcont"`.
    ///
    /// Stored as a `String` (not `AtomIndex`) because this module is at
    /// layer 5 and must not carry atom-interner state. The scheduler's drain
    /// path interns it via its `AtomTable` when building the delivery term.
    pub signal_name: String,
}

/// Process-global inbox backed by `Mutex<Vec>`.
fn inbox() -> &'static Mutex<Vec<OsSignalEvent>> {
    static INBOX: OnceLock<Mutex<Vec<OsSignalEvent>>> = OnceLock::new();
    INBOX.get_or_init(|| Mutex::new(Vec::new()))
}

fn queued() -> &'static AtomicUsize {
    static QUEUED: AtomicUsize = AtomicUsize::new(0);
    &QUEUED
}

/// Push one OS-signal event.
///
/// Called from a tokio watcher task (in `dreamvm-bif-erlang`) after the OS
/// signal fires. Never blocks beyond the time to acquire the mutex (no I/O,
/// no `.await`).
pub fn push(signal_name: String) {
    let depth = {
        let mut inbox = inbox().lock().expect("os_signal_inbox poisoned");
        inbox.push(OsSignalEvent { signal_name });
        inbox.len()
    };
    queued().store(depth, Ordering::Relaxed);
}

/// Drain all pending OS-signal events in one lock acquisition.
///
/// Returns the full buffer (empty `Vec` if nothing is queued). Called by
/// the scheduler at slot entry, never in async context.
pub fn drain() -> Vec<OsSignalEvent> {
    if queued().load(Ordering::Relaxed) == 0 {
        return Vec::new();
    }
    let mut inbox = inbox().lock().expect("os_signal_inbox poisoned");
    let drained = std::mem::take(&mut *inbox);
    queued().store(inbox.len(), Ordering::Relaxed);
    drained
}

/// Whether an OS-signal event is queued for delivery.
#[inline]
pub fn has_pending() -> bool {
    queued().load(Ordering::Relaxed) != 0
}
