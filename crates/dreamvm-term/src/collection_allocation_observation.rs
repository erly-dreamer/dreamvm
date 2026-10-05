//! Scalar collection phase observations for isolated ownership evidence.
//! No observer or phase storage exists in ordinary builds.
use crate::RegionSetCollectionKind;
use std::cell::Cell;
use std::sync::Mutex;

/// Exact collection lifetime checkpoint, not an allocator peak measurement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollectionAllocationPhase {
    /// Before the GC coordinator copies its complete root vector.
    Begin,
    /// Candidate validated while tracing and forwarding workspaces are live.
    Prepared,
    /// Replacement published, before original backing retirement.
    Committed,
    /// Original backing retired, while rewritten root outputs remain live.
    Retired,
    /// GC accounting settled; coordinator root scratch is still live.
    Settled,
}
/// Root-free requested-byte subtotal for physical B5 backing at a checkpoint.
/// External shared backing is excluded; allocator observers count its scope-born
/// requests separately. Source plus candidate is exact, not a full peak.
#[derive(Clone, Copy, Debug)]
pub struct CollectionAllocationSnapshot {
    /// Selected ordinary collection kind.
    pub kind: RegionSetCollectionKind,
    /// Exact lifetime boundary.
    pub phase: CollectionAllocationPhase,
    /// Source backing requested bytes (zero once retired).
    pub source_bytes: usize,
    /// Replacement backing requested bytes (zero before preparation).
    pub candidate_bytes: usize,
}
static SINK: Mutex<Option<fn(CollectionAllocationSnapshot)>> = Mutex::new(None);
thread_local! {
    static ACTIVE: Cell<Option<RegionSetCollectionKind>> = const { Cell::new(None) };
}
/// Exclusive diagnostic installation, removed at the end of its test scope.
pub struct CollectionAllocationObserver;
impl Drop for CollectionAllocationObserver {
    fn drop(&mut self) {
        *SINK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}
/// Install one scalar sink for an isolated allocation-lifetime test.
/// The function pointer is called outside the observer mutex and must not
/// allocate, panic, or reenter the runtime. It owns no heap or root capability.
///
/// # Errors
/// Returns `false` if an observer is already installed.
pub fn observe_collection_allocations(
    sink: fn(CollectionAllocationSnapshot),
) -> Result<CollectionAllocationObserver, bool> {
    let mut current = SINK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if current.is_some() {
        return Err(false);
    }
    *current = Some(sink);
    Ok(CollectionAllocationObserver)
}
pub(crate) fn record(snapshot: CollectionAllocationSnapshot) {
    let sink = *SINK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(sink) = sink {
        sink(snapshot);
    }
}
pub(crate) struct CollectionScope(Option<RegionSetCollectionKind>);
impl CollectionScope {
    pub(crate) fn enter(kind: RegionSetCollectionKind) -> Self {
        Self(ACTIVE.with(|cell| cell.replace(Some(kind))))
    }
}
impl Drop for CollectionScope {
    fn drop(&mut self) {
        ACTIVE.with(|cell| cell.set(self.0));
    }
}
pub(crate) fn active_kind() -> Option<RegionSetCollectionKind> {
    ACTIVE.with(Cell::get)
}
