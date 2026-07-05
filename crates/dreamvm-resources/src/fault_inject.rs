//! Test-only fault-injection hooks for widening rare multi-thread race windows.
//!
//! # Why this exists
//!
//! The serving steal-flip orphan (`docs/perf/experiments/serving-multisched-stall.md`)
//! is a ~1/36k migration-gated lost-wakeup that seven prior investigation "hops"
//! could not reproduce in any single-stepped strand test or exhaustive `loom`
//! model. HOP 7's decisive lesson was that `loom`'s memory model *abstracts away
//! the real timing* -- a bare-`AtomicBool` cut went falsely RED, and the real
//! `Mutex`-backed channel was green. So a race that lives in genuine real-thread
//! timing is invisible to those tools.
//!
//! This module is the instrument HOP 8 uses to hunt it: named injection points at
//! the exact seams the prior hops flagged (cross-scheduler stage-vs-wake,
//! migration transit, the status-flip-vs-wake TOCTOU). A real-thread stress rig
//! turns each point's "intensity" up to force the losing interleaving frequently
//! (turn 1/36k into ~1/10), so a real orphan surfaces deterministically enough to
//! root-cause.
//!
//! # Zero-cost when off
//!
//! Every production call site is `fault_inject::point(Point::X)`. When no test has
//! armed anything, [`ARMED`] is `false` and `point` is a single relaxed atomic
//! load and a predictable-not-taken branch -- no measurable cost on the hot path.
//! Only a test (which calls [`arm`]) ever flips `ARMED`, and only the arming test
//! thread and its siblings observe delays. Nothing here is reachable from a
//! shipped binary because nothing outside a test ever calls [`arm`].
//!
//! # It is a *delay*, not a *reorder*
//!
//! An injection point only ever *stalls* the calling thread (busy-spin +
//! `yield_now`). It never changes control flow, drops work, or reorders anything
//! by itself -- it only stretches the window during which a *different* thread can
//! interleave. A correct implementation must be robust to arbitrary delays at
//! these points; if a delay makes an orphan appear, the delay revealed a real
//! ordering bug, it did not create one.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// The seams a real-thread race can hide in, each corresponding to a suspect
/// point the prior hops named. The `usize` discriminant indexes [`INTENSITY`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Point {
    /// In `deliver_cross_sched_via_producer`, AFTER the reply is staged into the
    /// receiver's migration-stable producer but BEFORE the payload-free `Wake` is
    /// posted to the receiver's resolved home. Widening this lets the receiver
    /// migrate (its directory home change) in the gap, so the `Wake` targets a
    /// stale home -- HOP 6's stale-home-wake window, at real-thread scale.
    AfterStageBeforeWake = 0,
    /// In the migration handoff, AFTER the victim packed the process out of its
    /// tables (removed from V) but BEFORE the thief installs it (install on T).
    /// Widening this stretches the transit window during which the process is
    /// resident in NEITHER table, so a racing reply + wake must be buffered /
    /// forwarded correctly -- HOP 5's transit candidate, at real-thread scale.
    MigrationTransit = 1,
    /// In `drain_table_signal_wakeups`, AFTER a parked target's status is flipped
    /// `Waiting -> Runnable` but BEFORE `pool.wake` enqueues it. Widening this
    /// exposes any window where a concurrent thread observes the `Runnable` status
    /// yet the pid is not on the run queue (the wedge class), or re-packs / re-homes
    /// the target between the flip and the enqueue -- HOP 7's status-vs-wake TOCTOU,
    /// at real-thread scale.
    AfterStatusFlipBeforeWake = 2,
    /// In the `Wake`-drain arm, BEFORE `ingest` folds the producer into the mailbox.
    /// Widening this lets a stage land (or a migration complete) between the wake
    /// hint being drained and the actual ingest.
    BeforeWakeIngest = 3,
}

/// Number of distinct injection points; sizes the intensity table.
const POINT_COUNT: usize = 4;

/// Master gate. `false` until a test calls [`arm`]; a single relaxed load guards
/// every production call site so the off-path is free.
static ARMED: AtomicBool = AtomicBool::new(false);

/// Negative-control gate (test-only): when set, the migration wakeup pushes
/// (`install_migration`'s unconditional re-wake and the `Wake`-drain arm's re-wake)
/// are SWALLOWED -- the reply is still ingested into the mailbox, but the
/// `pending_wakeups` enqueue that would flip the parked receiver `Waiting ->
/// Runnable` is dropped. This deliberately RE-CREATES the exact orphan the whole
/// investigation hunts (message delivered, wakeup lost, receiver stranded), so a
/// negative-control test can prove the real-thread rig has TEETH: if arming this
/// makes orphans appear, the rig genuinely detects the class; a green rig with a
/// swallowing control that still finds nothing would be vacuous. It is the
/// real-thread analogue of HOP 7's loom `#[should_panic]` swallowed-flip control.
static SWALLOW_MIGRATION_WAKES: AtomicBool = AtomicBool::new(false);

/// Per-point spin intensity. `INTENSITY[p]` spin-iterations (each a `spin_loop` +
/// periodic `yield_now`) are burned when point `p` fires. `0` = that point is
/// inert even while `ARMED`.
static INTENSITY: [AtomicU32; POINT_COUNT] = [
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
];

/// Arm one injection point at the given spin intensity (and enable the master
/// gate). Test-only: nothing in a shipped path calls this. Passing `intensity == 0`
/// disarms that specific point while leaving others armed.
pub fn arm(point: Point, intensity: u32) {
    INTENSITY[point as usize].store(intensity, Ordering::Relaxed);
    ARMED.store(true, Ordering::Relaxed);
}

/// Disarm every point and drop the master gate back to the zero-cost off state.
/// A test MUST call this in teardown so it cannot leak delays into sibling tests
/// sharing the process.
pub fn disarm_all() {
    for slot in &INTENSITY {
        slot.store(0, Ordering::Relaxed);
    }
    ARMED.store(false, Ordering::Relaxed);
    SWALLOW_MIGRATION_WAKES.store(false, Ordering::Relaxed);
}

/// Arm / disarm the negative-control migration-wake swallow (see
/// [`SWALLOW_MIGRATION_WAKES`]). Test-only.
pub fn set_swallow_migration_wakes(on: bool) {
    SWALLOW_MIGRATION_WAKES.store(on, Ordering::Relaxed);
}

/// Whether the negative-control migration-wake swallow is armed. The migration
/// wakeup-push sites consult this; a single relaxed load, `false` in every shipped
/// binary.
#[inline(always)]
pub fn swallow_migration_wakes() -> bool {
    SWALLOW_MIGRATION_WAKES.load(Ordering::Relaxed)
}

/// The production hook. On the hot (unarmed) path this is one relaxed load and a
/// not-taken branch. When armed with a non-zero intensity for `point`, it stalls
/// the calling thread (busy-spin interleaved with `yield_now`) to widen the race
/// window -- never altering control flow.
#[inline(always)]
pub fn point(point: Point) {
    // Fast path: one relaxed load, predictable-not-taken. Off in every shipped
    // binary and every test that has not armed this module.
    if !ARMED.load(Ordering::Relaxed) {
        return;
    }
    delay(point);
}

/// Cold, out-of-line stall so the hot `point` body stays a single branch. Burns
/// `intensity` spin iterations, yielding to the OS scheduler every few so a racing
/// thread genuinely gets to run in the widened window.
#[cold]
#[inline(never)]
fn delay(point: Point) {
    let intensity = INTENSITY[point as usize].load(Ordering::Relaxed);
    for i in 0..intensity {
        std::hint::spin_loop();
        if i % 8 == 0 {
            std::thread::yield_now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unarmed_point_is_a_noop_and_arm_disarm_roundtrips() {
        // Clean baseline (other unit tests in this binary might have armed).
        disarm_all();
        assert!(!ARMED.load(Ordering::Relaxed));
        // Unarmed: returns immediately, no panic.
        point(Point::MigrationTransit);

        arm(Point::MigrationTransit, 4);
        assert!(ARMED.load(Ordering::Relaxed));
        assert_eq!(
            INTENSITY[Point::MigrationTransit as usize].load(Ordering::Relaxed),
            4
        );
        // Armed: still just stalls and returns.
        point(Point::MigrationTransit);
        // A different, un-armed point stays inert even while the gate is up.
        point(Point::AfterStageBeforeWake);

        disarm_all();
        assert!(!ARMED.load(Ordering::Relaxed));
        assert_eq!(
            INTENSITY[Point::MigrationTransit as usize].load(Ordering::Relaxed),
            0
        );
    }
}
