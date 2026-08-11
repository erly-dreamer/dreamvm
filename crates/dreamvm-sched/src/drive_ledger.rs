//! Per-scheduler timing and reduction attribution for the native-process drive
//! pass.
//!
//! `drive_rust_hosts` (`run_loop/drain.rs`) flushes every installed supervised
//! host's mailbox and the nonresident file-device service once per slot.
//! Without this ledger the pass had no timing and no reduction accounting:
//! native work was invisible to both the scheduler's fairness accounting and
//! the observability tier. The ledger provides two things the interop layer
//! relies on:
//!
//! - **Attribution.** When a native driver monopolizes a scheduler, the future
//!   watchdog names its type. Each narrow driver contract exposes a diagnostic
//!   `type_name`; this ledger sums time and mailbox work under it.
//! - **In-slot yield.** Charging native work reductions (one per dispatched
//!   mailbox message, the native analog of an interpreter reduction) is the raw
//!   material for a later in-slot yield decision. This ledger only accumulates;
//!   no scheduling decision reads it yet.
//!
//! The ledger is per-scheduler (like `msacc_acc`): "which native type ran on
//! this scheduler's slot" is a per-scheduler fact. It is a diagnostic seam, read
//! through [`Scheduler::drive_ledger`](crate::Scheduler::drive_ledger).

use std::collections::HashMap;
use std::time::Duration;

/// Accumulated drive attribution for one native driver type.
///
/// Keyed in [`DriveLedger`] by the type's [`std::any::type_name`] string.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DriveAttribution {
    /// Times a driver of this type was invoked in a pass.
    pub drives: u64,
    /// Mailbox messages dispatched by this type across all drives, the native
    /// reduction work (one reduction per message).
    pub reductions: u64,
    /// Cumulative wall time spent inside this type's `drive` calls.
    pub wall: Duration,
}

/// Per-scheduler timing + reduction attribution for the native-process drive
/// pass.
///
/// Empty on any scheduler that installs no native driver, so the whole ledger
/// is inert on the N=1 no-driver path: `drive_rust_hosts` early-returns before
/// reaching it.
#[derive(Debug, Default)]
pub struct DriveLedger {
    /// Per-type attribution, keyed by the driven implementation's
    /// `std::any::type_name` (a stable `&'static str`).
    by_type: HashMap<&'static str, DriveAttribution>,
    /// Total wall spent in the drive pass across all passes: the `Instant`
    /// pair around the whole loop. Includes per-host `drive` time plus the
    /// loop's own overhead (reap, dispatch), so it is `>=` the sum of per-type
    /// `wall` and represents the time this scheduler spent driving natives.
    total_wall: Duration,
    /// Drive passes with at least one installed native driver. An empty pass is
    /// not counted.
    passes: u64,
}

impl DriveLedger {
    /// Record one native driver's work within the current pass: `messages`
    /// dispatched taking `wall` time, attributed to `type_name`.
    ///
    /// Plain integer adds plus one `HashMap` upsert per driven implementation.
    /// Native drivers are few, so this only runs when a driver exists.
    pub(crate) fn record_driver(
        &mut self,
        type_name: &'static str,
        messages: u32,
        wall: Duration,
    ) {
        let entry = self.by_type.entry(type_name).or_default();
        entry.drives = entry.drives.saturating_add(1);
        entry.reductions = entry.reductions.saturating_add(u64::from(messages));
        entry.wall = entry.wall.saturating_add(wall);
    }

    /// Close one drive pass that did work: add its wall span and bump the pass
    /// count. Called once per non-empty native-driver invocation.
    pub(crate) fn record_pass(&mut self, wall: Duration) {
        self.total_wall = self.total_wall.saturating_add(wall);
        self.passes = self.passes.saturating_add(1);
    }

    /// Per-type attribution, keyed by `std::any::type_name`.
    pub fn by_type(&self) -> &HashMap<&'static str, DriveAttribution> {
        &self.by_type
    }

    /// Attribution for one native type, or `None` if it was never driven.
    pub fn attribution(&self, type_name: &str) -> Option<&DriveAttribution> {
        self.by_type.get(type_name)
    }

    /// Total wall spent in the drive pass across all counted passes.
    pub fn total_wall(&self) -> Duration {
        self.total_wall
    }

    /// Drive passes that had at least one native driver.
    pub fn passes(&self) -> u64 {
        self.passes
    }
}
