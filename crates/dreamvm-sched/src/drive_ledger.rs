//! The R3 native-drive ledger: per-scheduler timing + reduction attribution
//! for the native-process drive pass (substrate delta R3,
//! `docs/design/native-boundary-substrate.md` Part 3.1).
//!
//! `drive_rust_hosts` (`run_loop/drain.rs`) flushes every installed supervised
//! host's mailbox once per slot. Before this ledger the pass had no timing and
//! no reduction accounting: native work was invisible to both the scheduler's
//! fairness accounting and the observability tier. The ledger buys two things
//! the v0.8 interop layer assumes:
//!
//! - **Attribution.** The future watchdog names a native TYPE, not just a pid,
//!   when a native process monopolizes a scheduler
//!   (`docs/rust-interop/08-observability.md`). That needs the drive pass to
//!   know, per driven host, which native process type it is driving and to
//!   accumulate work PER TYPE. `DriveRustProcess::type_name` recovers the type
//!   key (erased by the `Box<dyn DriveRustProcess>` boxing); this ledger sums
//!   time + reductions under it.
//! - **In-slot yield.** Charging native work reductions (one per dispatched
//!   mailbox message -- the native analog of an interpreter reduction) is the
//!   raw material for a later in-slot yield decision. R3 only ACCUMULATES;
//!   this increment is behavior-neutral (no scheduling decision reads the
//!   ledger yet).
//!
//! The ledger is per-scheduler (like `msacc_acc`): "which native type ran on
//! MY slot" is a per-scheduler fact. It is a diagnostic seam, read through
//! [`Scheduler::drive_ledger`](crate::Scheduler::drive_ledger); the public
//! `dreamvm:native_info` surfaces that project it are increment E3, not this
//! one.

use std::collections::HashMap;
use std::time::Duration;

/// Accumulated drive attribution for one native process type.
///
/// Keyed in [`DriveLedger`] by the type's [`std::any::type_name`] string.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DriveAttribution {
    /// Times a host of this type was driven (one per host, per pass). Two hosts
    /// of the SAME type driven in one pass count as two drives.
    pub drives: u64,
    /// Mailbox messages dispatched through this type's `handle_message` across
    /// all drives -- the native reduction work (one reduction per message).
    pub reductions: u64,
    /// Cumulative wall time spent inside this type's `drive` calls.
    pub wall: Duration,
}

/// Per-scheduler timing + reduction attribution for the native-process drive
/// pass (substrate delta R3).
///
/// Empty on any scheduler that installs no host, so the whole ledger is inert
/// (never touched) on the byte-identical N=1 no-host path -- `drive_rust_hosts`
/// early-returns before reaching it.
#[derive(Debug, Default)]
pub struct DriveLedger {
    /// Per-type attribution, keyed by the driven `RustProcess` type's
    /// `std::any::type_name` (a stable `&'static str`).
    by_type: HashMap<&'static str, DriveAttribution>,
    /// Total wall spent in the drive pass across all passes -- the `Instant`
    /// pair around the whole loop. Includes per-host `drive` time PLUS the
    /// loop's own overhead (reap, dispatch), so it is `>=` the sum of per-type
    /// `wall` and is the honest "time this scheduler spent driving natives".
    total_wall: Duration,
    /// Drive passes that did real work (had at least one installed host). A
    /// pass that early-returns on an empty host set is NOT counted.
    passes: u64,
}

impl DriveLedger {
    /// Record one host's drive within the current pass: `messages` dispatched
    /// (charged as reductions) taking `wall` time, attributed to `type_name`.
    ///
    /// Plain integer adds plus one `HashMap` upsert per driven host. Hosts are
    /// few (the file/global/code/io/erpc/net_kernel supervisors), so the
    /// per-host upsert is cheap and only runs when hosts exist.
    pub(crate) fn record_host(&mut self, type_name: &'static str, messages: u32, wall: Duration) {
        let entry = self.by_type.entry(type_name).or_default();
        entry.drives = entry.drives.saturating_add(1);
        entry.reductions = entry.reductions.saturating_add(u64::from(messages));
        entry.wall = entry.wall.saturating_add(wall);
    }

    /// Close one drive pass that did work: add its wall span and bump the pass
    /// count. Called once per non-empty `drive_rust_hosts` invocation.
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

    /// Drive passes that did work (had at least one host).
    pub fn passes(&self) -> u64 {
        self.passes
    }
}
