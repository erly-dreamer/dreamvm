//! Cooperative cancellation for offloaded native closures.
//!
//! # The problem
//!
//! A blocking BIF offloads its work to a worker and parks the calling process
//! on a trap (`NativeOutcome::Trap`, held in `Process.pending_trap`). When the
//! process is killed (an `exit(Pid, kill)`, a `max_heap_size` kill, or a
//! supervisor shutdown routed through `interrupt_trap_with_exit_signal`) the
//! scheduler drops `pending_trap`. Dropping the trap future detaches its worker,
//! but a closure that has already begun still runs to its natural completion:
//! dropping a Tokio task or fallback-task handle does not interrupt it. A
//! short file syscall usually finishes quickly, but a long dirty-CPU closure
//! can occupy a worker for its whole duration after its owner is already dead.
//! Enough abandoned work can exhaust the pool and delay later native or file
//! operations.
//!
//! # The mechanism
//!
//! Cancellation is necessarily cooperative: there is no safe way to abort a
//! running native closure mid-flight, so a checkpointable dirty closure polls a
//! shared flag and returns early when it is set. [`CancelToken`] is
//! that flag ([`Arc`]-shared `AtomicBool`). [`CancelOnDrop`] is the opt-in RAII
//! half: a caller that arms its closure has the parking trap future own a
//! guard, so dropping the trap future sets the flag. The existing teardown
//! (`pending_trap = None`) carries the signal for an armed guard with no new
//! scheduler wiring; the drop that already fires on kill is the trigger.
//!
//! ```text
//! process killed  ->  pending_trap = None  ->  trap future dropped
//!                 ->  CancelOnDrop::drop (armed callers)
//!                                           ->  token flag = true
//!                 ->  closure sees is_cancelled() at its next checkpoint  ->  bails
//! ```
//!
//! # The limit
//!
//! A purely CPU-bound closure that never checks the token cannot be
//! interrupted; it still runs to completion. The token narrows the worker-use window
//! to one checkpoint interval; it does not eliminate it for a non-cooperating
//! closure. Author-visible dirty closures are expected to checkpoint; the
//! kill-storm correctness gate uses checkpointing closures.
//!
//! # Stance
//!
//! std-only (an `Arc<AtomicBool>` and a `Drop` impl). No Tokio, no async: this
//! crate stays sans-I/O. The offload owners at the BIF tier do their own
//! glue, where runtime-specific work is permitted: a cancellable entry takes
//! a token parameter (for example `dreamvm-bif-io`'s
//! `disksup::enumerate_local_disks_cancellable`). Arming is opt-in: an owner
//! that wants cancellation drops a [`CancelOnDrop`] guard when the parking
//! trap future dies, while the current in-tree routes hand
//! [`CancelToken::never`] and install a guard only in their tests.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A cooperative cancellation flag shared between an offloaded closure and the
/// scheduler that parked it.
///
/// Clone-shares the underlying flag: the [`CancelOnDrop`] guard of a caller
/// that armed cancellation and the closure running on the pool hold clones of
/// the same token. The closure polls [`is_cancelled`](Self::is_cancelled) at
/// checkpoints; the guard flips the flag when it drops. See the module docs
/// for the full lifecycle.
#[derive(Clone, Debug)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
}

impl CancelToken {
    /// A fresh, not-yet-cancelled token.
    pub fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    /// A token for a closure that runs without a cancellation owner: its flag
    /// stays clear unless a caller installs a [`CancelOnDrop`] guard on it or
    /// a clone.
    ///
    /// Handed to a closure that runs synchronously off the scheduler (unit
    /// tests, off-slot BIF calls): there is no trap future and therefore no
    /// [`CancelOnDrop`] guard, so nothing flips the flag. Semantically
    /// distinct from [`new`](Self::new) at the call site even though the
    /// value is the same; the intent is "no cancellation possible here."
    pub fn never() -> Self {
        Self::new()
    }

    /// Whether cancellation has been requested.
    ///
    /// A dirty closure polls this at checkpoints and returns early when it reads
    /// `true`. `Relaxed` is sufficient: the flag guards no other memory, the
    /// closure only needs to *eventually* observe the store, and the tokio
    /// worker handoff already establishes the happens-before edge for the
    /// closure's own captured state.
    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }

    /// Request cancellation. Only [`CancelOnDrop`] calls this (on drop); callers
    /// arm cancellation by dropping the guard, never by hand.
    #[inline]
    fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

/// RAII guard that requests cancellation of its [`CancelToken`] when dropped.
///
/// A caller arms its offloaded closure by having the dirty-scheduler trap
/// future own one. Dropping the trap future, which the scheduler does on kill
/// or exit-signal interrupt by setting `pending_trap = None`, drops this
/// guard, which flips the token so the still-running blocking closure bails
/// at its next checkpoint instead of occupying a worker until natural
/// completion. A caller that does not arm its closure hands
/// [`CancelToken::never`], and nothing flips the flag.
///
/// A normal completion also drops the guard (the future resolved), which
/// flips the flag for the ordinary completed closure — a harmless no-op once
/// that closure has stopped polling. Correctness depends only on the kill
/// drop happening; the success drop is inert in that lifecycle. (A clone
/// retained by some other observer can still see the flip.)
pub struct CancelOnDrop {
    token: CancelToken,
}

impl CancelOnDrop {
    /// Wrap `token` so its cancellation flag is set when this guard drops.
    pub fn new(token: CancelToken) -> Self {
        Self { token }
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_token_is_not_cancelled() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());
    }

    #[test]
    fn never_token_stays_uncancelled() {
        // The synchronous off-scheduler path hands the closure a `never()`
        // token: no guard exists, so it can never flip.
        let token = CancelToken::never();
        assert!(!token.is_cancelled());
        // Even a clone handed to a would-be closure sees nothing flip.
        let closure_side = token.clone();
        drop(token);
        assert!(!closure_side.is_cancelled());
    }

    #[test]
    fn dropping_the_guard_cancels_a_shared_clone() {
        // The core property: the closure's clone observes cancellation the
        // instant the trap future (holding the guard) drops.
        let token = CancelToken::new();
        let closure_side = token.clone();
        let guard = CancelOnDrop::new(token);

        assert!(!closure_side.is_cancelled(), "not cancelled before drop");
        drop(guard);
        assert!(closure_side.is_cancelled(), "cancelled after guard drops");
    }

    #[test]
    fn guard_survives_move_and_still_cancels() {
        // The guard is moved into the trap future's async block; confirm the
        // flag still flips after the guard has been moved around.
        let token = CancelToken::new();
        let closure_side = token.clone();
        let guard = CancelOnDrop::new(token);

        let moved = guard; // simulate the move into the async block
        assert!(!closure_side.is_cancelled());
        drop(moved);
        assert!(closure_side.is_cancelled());
    }

    #[test]
    fn cancellation_is_visible_across_threads() {
        // The real flip crosses a thread boundary: the guard drops on the
        // scheduler thread, the closure polls on a worker thread. The worker
        // first reports a clear read from its own thread, so the transition
        // the main thread arms afterwards is the witnessed event.
        let token = CancelToken::new();
        let closure_side = token.clone();
        let guard = CancelOnDrop::new(token);

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            assert!(
                !closure_side.is_cancelled(),
                "the worker's first checkpoint must read a clear flag"
            );
            started_tx
                .send(())
                .expect("report the first clear checkpoint");
            // Spin until cancelled (a checkpointing closure). Bounded so the
            // test cannot hang if the mechanism is broken.
            for _ in 0..100_000_000 {
                if closure_side.is_cancelled() {
                    return true;
                }
                std::hint::spin_loop();
            }
            false
        });

        // Arm cancellation only after the worker has observed a clear flag.
        started_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the worker reached its first checkpoint");
        drop(guard);

        assert!(
            handle.join().expect("closure thread panicked"),
            "the closure must observe cross-thread cancellation and bail"
        );
    }
}
