//! Structural diff over two parsed OTP crash dumps.
//!
//! Input is a pair of already-parsed [`rizer_crashdump::CrashDump`] values;
//! output is a [`CrashDumpDiff`] enumerating what changed across the header,
//! process table, loaded modules, ETS tables, spawned-as MFA distribution,
//! the memory buckets, the schedulers and dirty run queues, the allocator
//! instances, the atom table, and per-process stack traces.
//!
//! The crate decides nothing about whether a delta indicates a *bug*, a
//! *capacity regression*, or a *misconfiguration*; it surfaces the *shape*
//! of the change between the two snapshots, normalised once so consumers
//! do not redo per-section sifting work.
//!
//! See `docs/crates/rizer-crashdump-diff.md` for the full scope, diff
//! semantics, performance budget, test strategy, and open questions.
//!
//! Layer 4 per ADR 0001 (depends on `rizer-symbols` layer 1 and
//! `rizer-crashdump` layer 3). View crate per ADR 0010. Sans-io per
//! ADR 0002. Optional serde per ADR 0014.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod compute;
mod types;

pub use types::{
    AllocatorDelta, AllocatorOptionChange, AllocatorStatChange, AtomTableDelta, CrashDumpDiff,
    DirtyRunQueueDelta, DirtyRunQueueKind, EtsChange, EtsTableDelta, HeaderDelta, HeapDelta,
    MemoryCategoryDelta, ModuleChange, ModuleDelta, SchedulerDelta, SpawnedAsDelta, StackChange,
    StackTraceDelta, StatChange,
};

use rizer_crashdump::CrashDump;

/// Walk two crash dumps once and produce a [`CrashDumpDiff`].
///
/// Total over both inputs. Both dumps must be already parsed; the diff
/// itself cannot fail. Missing fields on either side surface as zero or
/// `None` per the per-axis semantics documented in the scope doc.
///
/// See `docs/crates/rizer-crashdump-diff.md` for the full diff semantics
/// and sort orders.
pub fn diff<'a>(a: &CrashDump<'a>, b: &CrashDump<'a>) -> CrashDumpDiff {
    compute::diff(a, b)
}
