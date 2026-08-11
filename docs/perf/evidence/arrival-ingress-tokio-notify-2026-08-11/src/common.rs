use std::collections::VecDeque;
use std::fmt;
#[cfg(feature = "validation-observers")]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Notify;

use crate::sync::{Arc, Condvar, Mutex, MutexGuard};

static DEFAULT_PAYLOAD_AUDIT: PayloadAudit = PayloadAudit::new();
static NEXT_CELL_ID: AtomicU64 = AtomicU64::new(1);

pub struct PayloadAudit {
    #[cfg(feature = "validation-observers")]
    constructed: AtomicUsize,
    #[cfg(feature = "validation-observers")]
    dropped: AtomicUsize,
}

impl PayloadAudit {
    pub const fn new() -> Self {
        Self {
            #[cfg(feature = "validation-observers")]
            constructed: AtomicUsize::new(0),
            #[cfg(feature = "validation-observers")]
            dropped: AtomicUsize::new(0),
        }
    }

    pub fn snapshot(&self) -> (usize, usize) {
        #[cfg(feature = "validation-observers")]
        return (
            self.constructed.load(Ordering::Relaxed),
            self.dropped.load(Ordering::Relaxed),
        );
        #[cfg(not(feature = "validation-observers"))]
        return (0, 0);
    }
}

impl Default for PayloadAudit {
    fn default() -> Self {
        Self::new()
    }
}

/// Non-copy queue payload with the exact current staged-entry footprint.
#[repr(C, align(8))]
pub struct Payload {
    sequence: u64,
    sender: u64,
    digest: u64,
    audit: &'static PayloadAudit,
}

impl Payload {
    pub fn new(sender: u64, sequence: u64) -> Self {
        Self::new_with_audit(sender, sequence, &DEFAULT_PAYLOAD_AUDIT)
    }

    pub fn new_with_audit(sender: u64, sequence: u64, audit: &'static PayloadAudit) -> Self {
        #[cfg(feature = "validation-observers")]
        audit.constructed.fetch_add(1, Ordering::Relaxed);
        Self {
            sequence,
            sender,
            digest: sender.rotate_left(17) ^ sequence.wrapping_mul(0x9e37_79b9_7f4a_7c15),
            audit,
        }
    }

    pub fn sender(&self) -> u64 {
        self.sender
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn digest(&self) -> u64 {
        self.digest
    }

    pub fn drops() -> usize {
        #[cfg(feature = "validation-observers")]
        return DEFAULT_PAYLOAD_AUDIT.dropped.load(Ordering::Relaxed);
        #[cfg(not(feature = "validation-observers"))]
        return 0;
    }
}

impl fmt::Debug for Payload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Payload")
            .field("sender", &self.sender)
            .field("sequence", &self.sequence)
            .finish_non_exhaustive()
    }
}

impl Drop for Payload {
    fn drop(&mut self) {
        #[cfg(feature = "validation-observers")]
        self.audit.dropped.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ArrivalFrontier(pub u64);

impl ArrivalFrontier {
    pub fn checked_next(self) -> Result<Self, ProtocolError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or(ProtocolError::FrontierExhausted)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WakeGeneration(pub u64);

impl WakeGeneration {
    pub fn checked_next(self) -> Result<Self, ProtocolError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or(ProtocolError::WakeGenerationExhausted)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CellGeneration(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CellId(pub u64);

pub fn allocate_cell_id() -> CellId {
    let id = NEXT_CELL_ID
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            current.checked_add(1)
        })
        .expect("external prototype cell identity exhausted");
    CellId(id)
}

impl CellGeneration {
    pub fn checked_next(self) -> Result<Self, ProtocolError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or(ProtocolError::CellGenerationExhausted)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RouteEpoch(pub u64);

impl RouteEpoch {
    pub fn checked_next(self) -> Result<Self, ProtocolError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or(ProtocolError::RouteEpochExhausted)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteStamp {
    pub cell_id: CellId,
    pub cell: CellGeneration,
    pub epoch: RouteEpoch,
    pub home: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoutePhase {
    Live,
    Moving,
    MovingSeating,
    Closing,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteState {
    pub stamp: RouteStamp,
    pub phase: RoutePhase,
    pub admission_pins: usize,
}

#[derive(Debug)]
pub struct WakeNotice<C> {
    cell: Arc<C>,
    route: RouteStamp,
    wake: WakeGeneration,
}

impl<C> WakeNotice<C> {
    pub fn new(cell: Arc<C>, route: RouteStamp, wake: WakeGeneration) -> Self {
        Self { cell, route, wake }
    }

    pub fn into_parts(self) -> (Arc<C>, RouteStamp, WakeGeneration) {
        (self.cell, self.route, self.wake)
    }

    pub fn route(&self) -> RouteStamp {
        self.route
    }

    pub fn wake(&self) -> WakeGeneration {
        self.wake
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostFault {
    None,
    #[cfg(feature = "validation-observers")]
    BeforeEnqueue,
    #[cfg(feature = "validation-observers")]
    AfterEnqueue,
    #[cfg(feature = "validation-observers")]
    AfterNotify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostOutcome {
    Posted,
    DuplicatePosted,
    HeldMoving,
    Terminal,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportOutcome {
    Complete,
    Closed,
    #[cfg(feature = "validation-observers")]
    FailedBeforeEnqueue,
    Capacity,
    #[cfg(feature = "validation-observers")]
    FailedAfterEnqueue,
    #[cfg(feature = "validation-observers")]
    FailedAfterNotify,
}

pub enum PostResult<N> {
    Transferred(TransportOutcome),
    Retained {
        notice: N,
        outcome: TransportOutcome,
    },
}

impl TransportOutcome {
    pub fn enqueued(self) -> bool {
        match self {
            Self::Closed | Self::Capacity => false,
            #[cfg(feature = "validation-observers")]
            Self::FailedBeforeEnqueue => false,
            _ => true,
        }
    }

    pub fn completed(self) -> bool {
        matches!(self, Self::Complete)
    }
}

pub enum WaitOutcome<N> {
    Batch(VecDeque<N>),
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolError {
    Closed,
    Moving,
    Busy,
    Stale,
    FrontierExhausted,
    WakeGenerationExhausted,
    CellGenerationExhausted,
    RouteEpochExhausted,
    PackedWakeExhausted,
    Capacity,
    #[cfg(feature = "validation-observers")]
    Injected(PostFault),
}

/// The modeled scheduler transport. Enqueue and notify are deliberately two
/// separate operations so the tests can inject the production fault seams.
///
/// The benchmark starts with zero lane capacity, and taking a batch transfers
/// its allocation to the consumer. Later posts can therefore allocate. A
/// failed `try_reserve` returns the still-owned notice before enqueue, but an
/// armed claim whose retry also cannot reserve is invariant-fatal. This proves
/// failure-atomic ownership, not recoverable wake-queue OOM semantics.
struct HomeLane<N> {
    queue: Mutex<LaneState<N>>,
    /// Existing scheduler wake shared with other inbox/control sources.
    wake: Arc<Notify>,
    #[cfg(feature = "validation-observers")]
    notify_count: AtomicU64,
}

struct LaneState<N> {
    notices: VecDeque<N>,
    closed: bool,
}

pub struct NoticeTransport<N> {
    lanes: Vec<HomeLane<N>>,
    #[cfg(feature = "validation-observers")]
    enqueued: AtomicU64,
}

impl<N> NoticeTransport<N> {
    #[cfg(feature = "validation-observers")]
    #[doc(hidden)]
    pub fn new(homes: usize, reserve_per_home: usize) -> Arc<Self> {
        assert!(homes > 0);
        let notifies = (0..homes)
            .map(|_| Arc::new(Notify::new()))
            .collect::<Vec<_>>();
        Self::from_notifies(notifies, reserve_per_home)
    }

    /// Binds typed lanes to the scheduler's already-owned per-home notifies.
    pub fn from_notifies(notifies: Vec<Arc<Notify>>, reserve_per_home: usize) -> Arc<Self> {
        assert!(!notifies.is_empty());
        let lanes = notifies
            .into_iter()
            .map(|wake| HomeLane {
                queue: Mutex::new(LaneState {
                    notices: VecDeque::with_capacity(reserve_per_home),
                    closed: false,
                }),
                wake,
                #[cfg(feature = "validation-observers")]
                notify_count: AtomicU64::new(0),
            })
            .collect();
        Arc::new(Self {
            lanes,
            #[cfg(feature = "validation-observers")]
            enqueued: AtomicU64::new(0),
        })
    }

    pub fn homes(&self) -> usize {
        self.lanes.len()
    }

    /// Returns the existing scheduler wake bound to `home`.
    pub fn home_notify(&self, home: usize) -> Arc<Notify> {
        Arc::clone(&self.lanes[home].wake)
    }

    /// Pushes a real typed notice, releases the channel lock, then pokes the
    /// destination. A retry after either injected failure may append a
    /// duplicate prompt. Consumers must classify duplicates by exact stamps.
    pub fn post(&self, notice: N, home: usize, fault: PostFault) -> PostResult<N> {
        #[cfg(not(feature = "validation-observers"))]
        let _ = fault;
        #[cfg(feature = "validation-observers")]
        if fault == PostFault::BeforeEnqueue {
            return PostResult::Retained {
                notice,
                outcome: TransportOutcome::FailedBeforeEnqueue,
            };
        }
        {
            let mut lane = lock_recover(&self.lanes[home].queue);
            if lane.closed {
                return PostResult::Retained {
                    notice,
                    outcome: TransportOutcome::Closed,
                };
            }
            if lane.notices.try_reserve(1).is_err() {
                return PostResult::Retained {
                    notice,
                    outcome: TransportOutcome::Capacity,
                };
            }
            lane.notices.push_back(notice);
        }
        #[cfg(feature = "validation-observers")]
        self.enqueued.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "validation-observers")]
        if fault == PostFault::AfterEnqueue {
            return PostResult::Transferred(TransportOutcome::FailedAfterEnqueue);
        }
        self.lanes[home].wake.notify_one();
        #[cfg(feature = "validation-observers")]
        self.lanes[home]
            .notify_count
            .fetch_add(1, Ordering::Release);
        #[cfg(feature = "validation-observers")]
        if fault == PostFault::AfterNotify {
            return PostResult::Transferred(TransportOutcome::FailedAfterNotify);
        }
        PostResult::Transferred(TransportOutcome::Complete)
    }

    pub fn take(&self, home: usize) -> VecDeque<N> {
        let mut lane = lock_recover(&self.lanes[home].queue);
        std::mem::take(&mut lane.notices)
    }

    /// Waits as the sole scheduler owner of one home.
    ///
    /// The `Notified` future is enabled before the durable predicate is read.
    /// A shared-wake prompt for another source can therefore cause a spurious
    /// loop iteration, but it cannot manufacture or consume typed work.
    pub async fn wait_and_take(&self, home: usize) -> WaitOutcome<N> {
        loop {
            let notified = self.lanes[home].wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut lane = lock_recover(&self.lanes[home].queue);
                if !lane.notices.is_empty() {
                    return WaitOutcome::Batch(std::mem::take(&mut lane.notices));
                }
                if lane.closed {
                    return WaitOutcome::Closed;
                }
            }
            notified.await;
        }
    }

    /// Benchmark-only wait seam that proves the lane predicate is empty and
    /// the `Notified` future is enabled before the producer is released.
    #[cfg(feature = "benchmark")]
    pub async fn wait_and_take_after_ready(
        &self,
        home: usize,
        ready: &std::sync::Barrier,
    ) -> WaitOutcome<N> {
        let notified = self.lanes[home].wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        {
            let lane = lock_recover(&self.lanes[home].queue);
            assert!(
                lane.notices.is_empty(),
                "park row begins with an empty lane"
            );
            assert!(!lane.closed, "park row uses a live lane");
        }
        ready.wait();
        self.wait_enabled_until_batch(home, notified).await
    }

    #[cfg(feature = "benchmark")]
    async fn wait_enabled_until_batch<'a>(
        &'a self,
        home: usize,
        mut notified: std::pin::Pin<&mut tokio::sync::futures::Notified<'a>>,
    ) -> WaitOutcome<N> {
        loop {
            {
                let mut lane = lock_recover(&self.lanes[home].queue);
                if !lane.notices.is_empty() {
                    return WaitOutcome::Batch(std::mem::take(&mut lane.notices));
                }
                if lane.closed {
                    return WaitOutcome::Closed;
                }
            }
            notified.as_mut().await;
            notified.set(self.lanes[home].wake.notified());
            notified.as_mut().enable();
        }
    }

    /// Closes every home and returns all queued notices for owner-side
    /// classification. The scheduler must first terminalize every cell, then
    /// dispatch or classify these notices outside the lane locks. Silently
    /// dropping a notice for a live Posted cell would strand accepted work.
    #[must_use = "drained notices retain exact cell pins and require classification"]
    pub fn shutdown(&self) -> Vec<VecDeque<N>> {
        let mut drained = Vec::with_capacity(self.lanes.len());
        for lane in &self.lanes {
            let mut state = lock_recover(&lane.queue);
            state.closed = true;
            let notices = std::mem::take(&mut state.notices);
            drop(state);
            lane.wake.notify_one();
            drained.push(notices);
        }
        drained
    }

    pub fn pending(&self) -> usize {
        self.lanes
            .iter()
            .map(|lane| lock_recover(&lane.queue).notices.len())
            .sum()
    }

    pub fn notify_count(&self) -> u64 {
        #[cfg(feature = "validation-observers")]
        return self
            .lanes
            .iter()
            .map(|lane| lane.notify_count.load(Ordering::Acquire))
            .sum();
        #[cfg(not(feature = "validation-observers"))]
        return 0;
    }

    pub fn enqueued_count(&self) -> u64 {
        #[cfg(feature = "validation-observers")]
        return self.enqueued.load(Ordering::Relaxed);
        #[cfg(not(feature = "validation-observers"))]
        return 0;
    }

    pub fn retained_capacity(&self) -> usize {
        self.lanes
            .iter()
            .map(|lane| lock_recover(&lane.queue).notices.capacity() * std::mem::size_of::<N>())
            .sum()
    }

    /// Incremental requested bytes when every `Notify` already belongs to its
    /// scheduler. This is not allocator-exact resident memory.
    pub fn requested_bytes_for_evidence(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.lanes.capacity() * std::mem::size_of::<HomeLane<N>>()
            + self.retained_capacity()
    }

    /// Harness total including one standalone `Notify` value and estimated Arc
    /// control block per home. Production already owns those Notify values.
    pub fn harness_total_requested_bytes_for_evidence(&self) -> usize {
        const ARC_CONTROL_ESTIMATE: usize = 2 * std::mem::size_of::<usize>();
        self.requested_bytes_for_evidence()
            + self.homes() * (std::mem::size_of::<Notify>() + ARC_CONTROL_ESTIMATE)
    }

    pub fn poison_lane_for_test(&self, home: usize) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = self.lanes[home]
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            panic!("inject notice lane poison");
        }));
        assert!(result.is_err());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Open,
    Closing,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageClass {
    SendPlain,
    SendToken,
    SendPriority,
    SendPriorityToken,
    Exit,
    Link,
    Unlink,
    UnlinkAck,
    Monitor,
    Demonitor,
    MonitorDown,
    GroupLeader,
    SystemTask,
    AliasMessage,
    NoProcessDown,
    ReadyLink,
    Nif,
    /// Generic class with no current non-test producer.
    PortExitNoProducer,
    /// Generic class with no current non-test producer.
    DeferredMessageNoProducer,
}

impl StageClass {
    pub const ALL: [Self; 18] = [
        Self::SendPlain,
        Self::SendToken,
        Self::SendPriority,
        Self::SendPriorityToken,
        Self::Exit,
        Self::Link,
        Self::Unlink,
        Self::UnlinkAck,
        Self::Monitor,
        Self::Demonitor,
        Self::MonitorDown,
        Self::GroupLeader,
        Self::SystemTask,
        Self::AliasMessage,
        Self::NoProcessDown,
        Self::ReadyLink,
        Self::PortExitNoProducer,
        Self::DeferredMessageNoProducer,
    ];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CounterSnapshot {
    pub delivery_attempts: u64,
    pub delivery_rejects: u64,
    pub transactions: u64,
    pub entries: u64,
    pub initial_notices: u64,
    pub reposts: u64,
    pub terminal_notices: u64,
    pub reservation_attempts: u64,
    pub reservation_commits: u64,
    pub reservation_rejects: u64,
    pub reservation_drops: u64,
}

pub struct ProtocolCounters {
    #[cfg(feature = "validation-observers")]
    delivery_attempts: AtomicU64,
    #[cfg(feature = "validation-observers")]
    delivery_rejects: AtomicU64,
    #[cfg(feature = "validation-observers")]
    transactions: AtomicU64,
    #[cfg(feature = "validation-observers")]
    entries: AtomicU64,
    #[cfg(feature = "validation-observers")]
    initial_notices: AtomicU64,
    #[cfg(feature = "validation-observers")]
    reposts: AtomicU64,
    #[cfg(feature = "validation-observers")]
    terminal_notices: AtomicU64,
    #[cfg(feature = "validation-observers")]
    reservation_attempts: AtomicU64,
    #[cfg(feature = "validation-observers")]
    reservation_commits: AtomicU64,
    #[cfg(feature = "validation-observers")]
    reservation_rejects: AtomicU64,
    #[cfg(feature = "validation-observers")]
    reservation_drops: AtomicU64,
}

impl ProtocolCounters {
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "validation-observers")]
            delivery_attempts: AtomicU64::new(0),
            #[cfg(feature = "validation-observers")]
            delivery_rejects: AtomicU64::new(0),
            #[cfg(feature = "validation-observers")]
            transactions: AtomicU64::new(0),
            #[cfg(feature = "validation-observers")]
            entries: AtomicU64::new(0),
            #[cfg(feature = "validation-observers")]
            initial_notices: AtomicU64::new(0),
            #[cfg(feature = "validation-observers")]
            reposts: AtomicU64::new(0),
            #[cfg(feature = "validation-observers")]
            terminal_notices: AtomicU64::new(0),
            #[cfg(feature = "validation-observers")]
            reservation_attempts: AtomicU64::new(0),
            #[cfg(feature = "validation-observers")]
            reservation_commits: AtomicU64::new(0),
            #[cfg(feature = "validation-observers")]
            reservation_rejects: AtomicU64::new(0),
            #[cfg(feature = "validation-observers")]
            reservation_drops: AtomicU64::new(0),
        }
    }

    pub fn delivery_attempt(&self) {
        #[cfg(feature = "validation-observers")]
        self.delivery_attempts.fetch_add(1, Ordering::Relaxed);
    }

    pub fn delivery_reject(&self) {
        #[cfg(feature = "validation-observers")]
        self.delivery_rejects.fetch_add(1, Ordering::Relaxed);
    }

    pub fn reservation_attempt(&self) {
        #[cfg(feature = "validation-observers")]
        self.reservation_attempts.fetch_add(1, Ordering::Relaxed);
    }

    pub fn reservation_commit(&self) {
        #[cfg(feature = "validation-observers")]
        self.reservation_commits.fetch_add(1, Ordering::Relaxed);
    }

    pub fn transaction(&self, entries: usize) {
        #[cfg(feature = "validation-observers")]
        {
            self.transactions.fetch_add(1, Ordering::Relaxed);
            self.entries.fetch_add(entries as u64, Ordering::Relaxed);
        }
        #[cfg(not(feature = "validation-observers"))]
        let _ = entries;
    }

    pub fn initial_notice(&self) {
        #[cfg(feature = "validation-observers")]
        self.initial_notices.fetch_add(1, Ordering::Relaxed);
    }

    pub fn repost(&self) {
        #[cfg(feature = "validation-observers")]
        self.reposts.fetch_add(1, Ordering::Relaxed);
    }

    pub fn terminal_notice(&self) {
        #[cfg(feature = "validation-observers")]
        self.terminal_notices.fetch_add(1, Ordering::Relaxed);
    }

    pub fn reservation_reject(&self) {
        #[cfg(feature = "validation-observers")]
        self.reservation_rejects.fetch_add(1, Ordering::Relaxed);
    }

    pub fn reservation_drop(&self) {
        #[cfg(feature = "validation-observers")]
        self.reservation_drops.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> CounterSnapshot {
        #[cfg(feature = "validation-observers")]
        return CounterSnapshot {
            delivery_attempts: self.delivery_attempts.load(Ordering::Relaxed),
            delivery_rejects: self.delivery_rejects.load(Ordering::Relaxed),
            transactions: self.transactions.load(Ordering::Relaxed),
            entries: self.entries.load(Ordering::Relaxed),
            initial_notices: self.initial_notices.load(Ordering::Relaxed),
            reposts: self.reposts.load(Ordering::Relaxed),
            terminal_notices: self.terminal_notices.load(Ordering::Relaxed),
            reservation_attempts: self.reservation_attempts.load(Ordering::Relaxed),
            reservation_commits: self.reservation_commits.load(Ordering::Relaxed),
            reservation_rejects: self.reservation_rejects.load(Ordering::Relaxed),
            reservation_drops: self.reservation_drops.load(Ordering::Relaxed),
        };
        #[cfg(not(feature = "validation-observers"))]
        return CounterSnapshot::default();
    }
}

impl Default for ProtocolCounters {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellSnapshot {
    pub installed: bool,
    pub accepted: u64,
    pub observed: u64,
    pub recoverable: usize,
    pub queued: usize,
    pub terminal: u64,
    pub reservations: usize,
    pub active_claims: usize,
    pub phase: RoutePhase,
    pub route: RouteStamp,
    pub wake: WakeGeneration,
    pub wake_tag: u8,
}

impl CellSnapshot {
    pub fn assert_conserved(&self) {
        assert_eq!(
            self.accepted,
            self.observed
                .checked_add(self.recoverable as u64)
                .and_then(|value| value.checked_add(self.queued as u64))
                .and_then(|value| value.checked_add(self.terminal))
                .expect("snapshot conservation sum overflowed"),
            "accepted work must be observed, recoverable, queued, or terminal"
        );
    }
}

pub fn resident_rss_bytes() -> u64 {
    let Ok(statm) = std::fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    let Some(pages) = statm.split_whitespace().nth(1) else {
        return 0;
    };
    let Ok(pages) = pages.parse::<u64>() else {
        return 0;
    };
    // The benchmark host uses 4 KiB pages. The run script records getconf so
    // a future reproduction can reject a host with a different page size.
    pages.saturating_mul(4096)
}

/// Matches the production runtime's poison policy: the state remains the
/// authority after a panic and is recovered for explicit conservation.
pub fn lock_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn wait_recover<'a, T>(condvar: &Condvar, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
    condvar
        .wait(guard)
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn full_cycle_key(iteration: usize, population: usize) -> usize {
    const STEP: usize = 65_537;
    const OFFSET: usize = 17;
    assert!(population > 0);
    assert_eq!(gcd(STEP, population), 1, "key step must cover every cell");
    (iteration.wrapping_mul(STEP).wrapping_add(OFFSET)) % population
}

pub const fn gcd(mut left: usize, mut right: usize) -> usize {
    while right != 0 {
        let remainder = left % right;
        left = right;
        right = remainder;
    }
    left
}
