//! Cooperative cancellation for dirty-scheduler / blocking-pool closures
//! (NIF-4).
//!
//! # The problem
//!
//! A blocking BIF offloads its work to the tokio blocking pool via
//! `spawn_blocking` and parks the calling process on a trap
//! (`NativeOutcome::Trap`, held in `Process.pending_trap`). When the process is
//! killed -- an `exit(Pid, kill)`, a `max_heap_size` kill, or a supervisor
//! shutdown routed through `interrupt_trap_with_exit_signal` -- the scheduler
//! drops `pending_trap`. Dropping the trap future drops the spawned task's
//! `JoinHandle`, but a `spawn_blocking` closure that has already begun runs to
//! its **natural completion** on the pool thread regardless: dropping a
//! `JoinHandle` detaches, it does not interrupt. A short file syscall finishes
//! in microseconds so this never mattered, but a long dirty-CPU closure (a
//! multi-megabyte `zstd` compress) squats a blocking-pool thread for its whole
//! duration after its owner is already dead. A kill storm turns that into
//! submission latency for every subsequent dirty/file op once the pool
//! saturates.
//!
//! # The mechanism
//!
//! Cancellation is necessarily **cooperative**: there is no safe way to abort a
//! running native closure mid-flight, so a well-behaved dirty closure polls a
//! shared flag at checkpoints and bails early when it is set. [`CancelToken`] is
//! that flag ([`Arc`]-shared `AtomicBool`). [`CancelOnDrop`] is the RAII half:
//! the trap future owns one, so *dropping the trap future sets the flag*. The
//! existing teardown (`pending_trap = None`) therefore drives cancellation with
//! no new scheduler wiring -- the drop that already fires on kill is the signal.
//!
//! ```text
//! process killed  ->  pending_trap = None  ->  trap future dropped
//!                 ->  CancelOnDrop::drop    ->  token flag = true
//!                 ->  closure sees is_cancelled() at its next checkpoint  ->  bails
//! ```
//!
//! # The limit (documented, not a bug)
//!
//! A purely CPU-bound closure that never checks the token cannot be
//! interrupted; it still runs to completion. The token narrows the squat window
//! to "one checkpoint interval," it does not eliminate it for a non-cooperating
//! closure. Author-visible dirty closures are expected to checkpoint; the
//! kill-storm correctness gate uses checkpointing closures.
//!
//! # Layer
//!
//! std-only (an `Arc<AtomicBool>` and a `Drop` impl). No tokio, no async: ADR
//! 0002 keeps this layer-5 crate sans-IO. The tokio glue that spawns the
//! blocking closure and builds the guarded trap future lives at the BIF tier
//! (`dreamvm-bif-file`'s `trap_io_cancellable`), where tokio is permitted.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A cooperative cancellation flag shared between a blocking-pool closure and
/// the scheduler that parked it.
///
/// Clone-shares the underlying flag: the trap future's [`CancelOnDrop`] guard
/// and the closure running on the pool hold clones of the same token. The
/// closure polls [`is_cancelled`](Self::is_cancelled) at checkpoints; the guard
/// flips the flag when it drops. See the module docs for the full lifecycle.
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

    /// A token that will never be cancelled.
    ///
    /// Handed to a closure that runs **synchronously** off the scheduler (unit
    /// tests, off-slot BIF calls): there is no trap future and therefore no
    /// [`CancelOnDrop`] guard, so the flag can never flip. Semantically distinct
    /// from [`new`](Self::new) at the call site even though the value is the
    /// same -- the intent is "no cancellation possible here."
    pub fn never() -> Self {
        Self::new()
    }

    /// Whether cancellation has been requested.
    ///
    /// A dirty closure polls this at checkpoints and returns early when it reads
    /// `true`. `Relaxed` is sufficient: the flag guards no other memory, the
    /// closure only needs to *eventually* observe the store, and the tokio
    /// blocking-pool handoff already establishes the happens-before edge for the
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
/// The dirty-scheduler trap future owns one. Dropping the trap future -- which
/// the scheduler does on kill / exit-signal interrupt by setting
/// `pending_trap = None` -- drops this guard, which flips the token so the
/// still-running blocking closure bails at its next checkpoint instead of
/// squatting a pool thread to natural completion.
///
/// A normal completion also drops the guard (the future resolved), which flips
/// a flag nothing reads anymore -- a harmless no-op, since the closure has
/// already finished. Correctness depends only on the *kill* drop happening; the
/// success drop is inert.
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
        // scheduler thread, the closure polls on a blocking-pool thread.
        let token = CancelToken::new();
        let closure_side = token.clone();
        let guard = CancelOnDrop::new(token);

        let handle = std::thread::spawn(move || {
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

        // Give the spinner a moment to start, then arm cancellation.
        std::thread::yield_now();
        drop(guard);

        assert!(
            handle.join().expect("closure thread panicked"),
            "the closure must observe cross-thread cancellation and bail"
        );
    }
}
