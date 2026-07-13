//! Shared dirty-I/O trap helper for the prim_file BIFs (NIF-4).
//!
//! Two shapes, chosen by op cost:
//!
//! - **Long-blocking ops** (`sync`, `datasync`, `advise`, `allocate`, and
//!   `pread`/`pwrite`) offload to the tokio blocking pool and PARK the process
//!   on a trap ([`trap_io_cancellable`]) -- freeing the scheduler thread pays
//!   for the park. `sync_datasync`, `advise_allocate`, and `pread_pwrite` each
//!   carried a byte-identical `trap_io` helper before NIF-4; this module unifies
//!   them onto one cancellable helper.
//! - **Cheap, high-frequency ops** (`read_pos`'s `seek`/`truncate`) run INLINE
//!   and NEVER park ([`run_io_inline`]). `read_pos` was always inline
//!   (`block_in_place`); NIF-4 briefly folded it into the parking path, which
//!   regressed DETS (thousands of small seeks -> per-op trap floor ~100x + a
//!   mid-operation yield that diverged the on-disk layout from OTP). The inline
//!   behavior is load-bearing, not drift.
//!
//! ## What "cancellable" adds
//!
//! The unified helper threads a [`CancelToken`] through to the blocking closure
//! and installs a [`CancelOnDrop`] guard on the trap future. When the parked
//! process is killed the scheduler drops `pending_trap`, which drops the guard,
//! which flips the token -- so a *checkpointing* closure bails promptly instead
//! of squatting a pool thread to natural completion (see
//! `dreamvm_resources::cancel` for the full lifecycle and the cooperative-only
//! limit). The prim_file closures are single, uninterruptible syscalls, so they
//! ignore the token; the plumbing exists for the dirty-CPU consumers (NIF-4
//! macro codegen, `zstd`) that run long, checkpointable closures.
//!
//! ## BEAM deviation (documented, differential-excluded)
//!
//! When an exit signal interrupts a trap-parked process mid-op
//! (`dreamvm-sched`'s `interrupt_trap_with_exit_signal`), DREAM abandons the op
//! and delivers `{error, closed}` -- the shape a real socket/fd close yields --
//! rather than OTP's "deliver the op's result to a `trap_exit` survivor." Kept
//! for signal promptness; NIF-4's cancel-on-drop makes the abandoned closure's
//! pool thread reclaim promptly. Excluded from the differential suites.

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::async_bif;
use dreamvm_resources::cancel::{CancelOnDrop, CancelToken};
use dreamvm_term::{OffHeapTerm, Term};

/// Offload a blocking prim_file op to the tokio blocking pool behind a
/// cancellable trap.
///
/// `op` is the synchronous blocking work; it receives a [`CancelToken`] it may
/// poll at checkpoints to bail early on cancellation. prim_file's closures are
/// single syscalls and ignore it.
///
/// - **Under the multi-thread daemon runtime + a scheduler slot** (see
///   [`should_offload`]): the op runs on `spawn_blocking` and the process parks
///   on [`NativeOutcome::Trap`]. The trap future owns a [`CancelOnDrop`] guard,
///   so dropping it (process kill / exit-signal interrupt) cancels the token. A
///   `JoinError` (the blocking closure panicked) resolves to `{error, closed}`.
/// - **Otherwise** (no runtime -- escript/epp; a current-thread `run_scheduled`
///   drive; or an off-slot unit test): the op runs synchronously on the current
///   thread with a never-cancelled token and returns directly via
///   [`NativeOutcome::Return`]. No tokio runtime is required.
pub(crate) fn trap_io_cancellable<F>(op: F) -> Result<NativeOutcome, Exception>
where
    F: FnOnce(CancelToken) -> Term + Send + 'static,
{
    // The blocking worker may build the result term, but the shared trap slot
    // only carries certified detached owners. Unwrap after the scheduler takes
    // the slot at resume.
    trap_io_cancellable_build(
        move |token| OffHeapTerm::detach(&op(token)),
        OffHeapTerm::into_term,
    )
}

/// A cancellable dirty-I/O trap that SPLITS the blocking op from the result-term
/// BUILD (task #47 / #53).
///
/// `op` runs the blocking I/O on the pool and yields plain data `T`; `build`
/// maps it into the `{ok, _}` / `{error, _}` term at resume, in-slot (via
/// [`dreamvm_bif_inet::trap_blocking_slot`] -> `finish_slot_trap`, which polls
/// with the resuming process's young `Region` installed). So a list spine --
/// `prim_file:pread/2`'s `{ok, [Bin]}` -- conses on the resuming process's
/// GC-reclaimable heap instead of the off-slot immortal `Box`-RAII form a
/// worker-thread build strands. Single-result ops ([`trap_io_cancellable`])
/// pass the identity build; only their term-build site moves.
pub(crate) fn trap_io_cancellable_build<F, T, B>(
    op: F,
    build: B,
) -> Result<NativeOutcome, Exception>
where
    T: Send + 'static,
    F: FnOnce(CancelToken) -> T + Send + 'static,
    B: FnOnce(T) -> Term + Send + 'static,
{
    // Offload to the blocking pool ONLY under the multi-thread daemon runtime
    // AND a scheduler slot. The interp runs in three drive modes:
    //   - no runtime (escript / dream_erl / epp): sync -- there's no reactor.
    //   - current-thread runtime driven by a manual poll loop (the embedded
    //     `Vm::run_scheduled` facade): sync -- a current-thread drive does not
    //     pump the blocking pool, so a `spawn_blocking` trap never resolves
    //     there, and with only one thread there is nothing to free anyway.
    //   - multi-thread daemon runtime: OFFLOAD -- free the scheduler thread so
    //     other BEAM processes run concurrently while the op blocks.
    // The gate collapses the first two into "run inline" and only the third into
    // "trap"; the attribution check keeps an off-slot caller (a unit test with a
    // multi-thread runtime but no scheduler to resume the trap) synchronous. See
    // `docs/crates/dreamvm-bif-zstd.md` for the rule.
    if on_multi_thread_runtime() && async_bif::owning_pid_attribution().is_some() {
        let handle = tokio::runtime::Handle::current();
        // Construct the `CancelOnDrop` guard OUTSIDE any async block so it is
        // captured into the trap future's state at creation, not on first poll.
        // The scheduler can drop `pending_trap` before it ever polls the future
        // (a kill that races ahead of the first resume poll); the guard must
        // already exist in that window so cancellation still fires (a
        // checkpointing closure bails instead of squatting a pool thread -- the
        // NIF-4 lifecycle). The shared `trap_blocking_slot` holds the guard in
        // the `poll_fn` and threads the store-before-wake + slot-resolve.
        let token = CancelToken::new();
        let closure_token = token.clone();
        let guard = CancelOnDrop::new(token);
        Ok(dreamvm_bif_inet::trap_blocking_slot(
            &handle,
            move || op(closure_token),
            guard,
            build,
        ))
    } else {
        // No offload: run inline with a never-cancelled token, build inline.
        Ok(NativeOutcome::Return(build(op(CancelToken::never()))))
    }
}

/// Whether we are running under a multi-thread tokio runtime (the daemon).
///
/// The gate for BOTH offload decisions:
/// - [`trap_io_cancellable`] offloads+parks ONLY here (a current-thread drive
///   does not pump the blocking pool, so a `spawn_blocking` trap would never
///   resolve, and with one thread there is nothing to free). Shared rule with
///   the `#[bif(schedule="dirty_*")]` macro shim.
/// - [`run_io_inline`] uses it to choose `block_in_place` (valid only on a
///   multi-thread runtime) vs a direct sync call.
fn on_multi_thread_runtime() -> bool {
    tokio::runtime::Handle::try_current()
        .map(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
        .unwrap_or(false)
}

/// Run a CHEAP, high-frequency blocking op INLINE -- never parking the BEAM
/// process on a trap.
///
/// This is the correct shape for `read_pos`'s `seek`/`truncate` (and any op that
/// fires thousands of times in a tight loop, e.g. DETS random access): parking
/// each one on a `spawn_blocking` trap would (a) pay the per-op trap floor
/// ~100x, and (b) YIELD the process mid-operation so file writes interleave
/// differently from OTP -- diverging the on-disk layout. Only genuinely
/// long-blocking ops (fsync, copy, sendfile, fadvise/fallocate) earn the park;
/// those keep using [`trap_io_cancellable`].
///
/// On a multi-thread runtime the op runs under `block_in_place` so a slow disk
/// syscall does not starve the tokio event loop; off it (`Vm::run_scheduled`'s
/// current-thread drive, or no runtime -- where `block_in_place` would panic)
/// it runs directly. Either way the result returns via [`NativeOutcome::Return`]
/// with no trap and no yield.
pub(crate) fn run_io_inline<F>(op: F) -> Result<NativeOutcome, Exception>
where
    F: FnOnce() -> Term,
{
    let result = if on_multi_thread_runtime() {
        tokio::task::block_in_place(op)
    } else {
        op()
    };
    Ok(NativeOutcome::Return(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn test_pid() -> dreamvm_term::Pid {
        let node = Atom::from_utf8(b"nonode@nohost").expect("atom");
        dreamvm_term::Pid::new(erly_symbols::Pid::new(node, 1, 0, 0))
    }

    fn ok_term() -> Term {
        Term::atom(Atom::from_utf8(b"ok").expect("atom"))
    }

    /// The NIF-4 correctness gate.
    ///
    /// Many processes each parked on a dirty, *checkpointing* closure are all
    /// killed at once (their trap futures dropped, exactly as the scheduler does
    /// on `pending_trap = None`). Every closure must observe cancellation and
    /// bail -- NOT run to natural completion squatting a blocking-pool thread --
    /// and the pool must drain promptly afterwards.
    ///
    /// Without the cancel-on-drop token, the closures spin to their (multi-
    /// second) natural deadline: the `completed_naturally == 0` assertion fails,
    /// or the drain never happens within the timeout. This is the failing test
    /// that the token makes pass.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn kill_storm_checkpointing_closures_bail_promptly() {
        // Force the trap path: `owning_pid_attribution()` is `Some` under a
        // scheduler slot. The loop below has no `.await`, so we stay on this
        // worker thread and the attribution read sees this stamp.
        async_bif::set_current_pid(test_pid());

        const N: usize = 32;
        // A natural deadline long enough that a NON-cancelling closure is still
        // spinning when we assert -- so "bailed" is distinguishable from
        // "finished on its own".
        const NATURAL_DEADLINE: u64 = 20_000_000_000;

        let bailed = Arc::new(AtomicUsize::new(0));
        let completed_naturally = Arc::new(AtomicUsize::new(0));
        let exited = Arc::new(AtomicUsize::new(0));

        let mut traps = Vec::with_capacity(N);
        for _ in 0..N {
            let bailed = bailed.clone();
            let completed_naturally = completed_naturally.clone();
            let exited = exited.clone();
            let outcome = trap_io_cancellable(move |token| {
                let mut i: u64 = 0;
                while i < NATURAL_DEADLINE {
                    if token.is_cancelled() {
                        bailed.fetch_add(1, Ordering::Relaxed);
                        exited.fetch_add(1, Ordering::Relaxed);
                        return ok_term();
                    }
                    i += 1;
                    std::hint::spin_loop();
                }
                completed_naturally.fetch_add(1, Ordering::Relaxed);
                exited.fetch_add(1, Ordering::Relaxed);
                ok_term()
            })
            .expect("under a scheduler slot the op traps");
            match outcome {
                NativeOutcome::Trap(future) => traps.push(future),
                other => panic!("expected Trap under attribution, got {other:?}"),
            }
        }

        // Let the closures reach the blocking pool and start spinning.
        tokio::time::sleep(Duration::from_millis(50)).await;

        // The kill storm: drop every trap future at once. Each drop fires its
        // `CancelOnDrop`, flipping that closure's token.
        drop(traps);

        // Every checkpointing closure must exit promptly by observing the flag.
        let start = Instant::now();
        while exited.load(Ordering::Relaxed) < N && start.elapsed() < Duration::from_secs(10) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        assert_eq!(
            exited.load(Ordering::Relaxed),
            N,
            "all closures must exit after the kill storm (still-spinning = cancel ignored)"
        );
        assert_eq!(
            completed_naturally.load(Ordering::Relaxed),
            0,
            "no closure may run to natural completion -- they must bail on cancellation"
        );
        assert_eq!(
            bailed.load(Ordering::Relaxed),
            N,
            "every closure must observe cancellation and bail early"
        );

        // Prompt-drain proof: the blocking pool is free again, so a fresh
        // offload runs without queueing behind squatting closures.
        let drain_start = Instant::now();
        tokio::task::spawn_blocking(|| ())
            .await
            .expect("blocking pool healthy");
        assert!(
            drain_start.elapsed() < Duration::from_secs(1),
            "blocking pool must drain promptly after the kill storm"
        );
    }

    /// Regression: the SYNCHRONOUS no-runtime interp mode (escript / dream_erl /
    /// epp) stamps `owning_pid_attribution()` = `Some` but has NO tokio runtime.
    /// Gating the trap on attribution alone and calling `Handle::current()`
    /// panics there ("there is no reactor running"); it must gate on
    /// `try_current()` and fall back to running the op synchronously. This is a
    /// fast local guard for the invariant the dreamvm-crate `beam_lib_epp` tests
    /// exercise end to end.
    #[test]
    fn attributed_but_no_runtime_runs_synchronously() {
        // Attribution Some (as under a scheduler slot) but this is a plain test
        // thread with no tokio runtime -- the no-runtime mode's shape.
        async_bif::set_current_pid(test_pid());

        let outcome = trap_io_cancellable(move |token| {
            assert!(
                !token.is_cancelled(),
                "sync path hands a never-cancelled token"
            );
            ok_term()
        })
        .expect("must not error");

        match outcome {
            NativeOutcome::Return(t) => assert_eq!(t, ok_term()),
            other => panic!("no-runtime mode must run synchronously, got {other:?}"),
        }

        async_bif::clear_current_pid();
    }

    /// #52 prompt-resume seam: a completing cancellable file trap must poke the
    /// socket-delivery waker so an idle-parked scheduler resumes it within one
    /// loop trip instead of waiting out the `park_for_io(10)` backstop.
    ///
    /// The socket trap path fires `socket_delivery::waker()` on completion; the
    /// pre-#52 file/pg producers fired nothing, so a file trap that completed
    /// while the scheduler was idle-parked waited up to the full 10 ms park
    /// interval before `resume_completed_traps` re-polled it (a latency gap, NOT
    /// the "wedges forever" the eval-path doc posited -- a tokio `JoinHandle`
    /// does NOT latch on re-poll in the pinned tokio, and every park path is
    /// bounded; see the run doc). Routing file traps through the shared
    /// slot+wake helper closes the gap. RED before the fix (no wake ever fires),
    /// GREEN after.
    ///
    /// The trap arms on this test thread, so `socket_delivery::waker()` shares
    /// this thread's fallback registry's callback list -- registering the
    /// observer on `current_or_fallback()` here sees the completion poke.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellable_trap_completion_pokes_delivery_waker() {
        use std::sync::atomic::AtomicBool;

        let fired = Arc::new(AtomicBool::new(false));
        let observer = Arc::clone(&fired);
        dreamvm_resources::socket_delivery::current_or_fallback()
            .register_waker(Arc::new(move || observer.store(true, Ordering::SeqCst)));

        let blocking_pool = Arc::new(
            dreamvm_resources::blocking_pool::BlockingPoolAccounting::with_known_pool_size(4),
        );
        dreamvm_resources::blocking_pool::set_current(Arc::clone(&blocking_pool));
        let observed_pool = Arc::clone(&blocking_pool);

        async_bif::set_current_pid(test_pid());
        let outcome = trap_io_cancellable(move |_token| {
            assert!(
                observed_pool.in_flight() >= 1,
                "the blocking closure must be counted while it owns a pool thread"
            );
            std::thread::sleep(Duration::from_millis(50));
            ok_term()
        })
        .expect("under a multi-thread runtime + slot the op traps");
        let _fut = match outcome {
            NativeOutcome::Trap(f) => f,
            other => panic!("expected Trap under attribution, got {other:?}"),
        };

        // The blocking op completes on the pool thread and must poke the waker
        // there (independent of anyone polling the trap future). Bounded wait.
        let start = Instant::now();
        while !fired.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(3) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            fired.load(Ordering::SeqCst),
            "a completing file trap must poke the socket-delivery waker so a \
             parked scheduler resumes it promptly (pre-#52 no wake fired)"
        );

        async_bif::clear_current_pid();
        dreamvm_resources::blocking_pool::clear_current();
    }

    /// Off a scheduler slot (`owning_pid_attribution()` is `None`) the op runs
    /// synchronously and returns its value directly -- no runtime, no trap.
    #[test]
    fn off_scheduler_runs_synchronously() {
        // No `set_current_pid`: attribution is None on a fresh thread.
        let observed_token = Arc::new(AtomicUsize::new(0));
        let seen = observed_token.clone();
        let outcome = trap_io_cancellable(move |token| {
            // The synchronous path hands a never-cancelled token.
            if !token.is_cancelled() {
                seen.fetch_add(1, Ordering::Relaxed);
            }
            ok_term()
        })
        .expect("sync path never errors");
        match outcome {
            NativeOutcome::Return(t) => assert_eq!(t, ok_term()),
            other => panic!("expected synchronous Return off-slot, got {other:?}"),
        }
        assert_eq!(observed_token.load(Ordering::Relaxed), 1);
    }
}
