//! Per-isolate memory and resource-count quota accounting (`#![forbid(unsafe_code)]`).
//!
//! Each sandboxed isolate may attach an [`IsolateQuotaAccount`] backed by an
//! [`IsolateMemoryQuota`]. While an isolate executes (or tears down), entering
//! [`with_isolate_quota`] binds a thread-local quota account so
//! `OriginAlloc<C>` (`Processes`, `Binary`, `Ets`, `Code`) updates per-isolate live
//! and peak byte counters alongside the host-wide counters.
//!
//! Fallible producer gates (off-heap `RefcBin`/`WritableBin` construction, actor heap
//! growth, ETS table creation and row insertion, `SplitAtomTable` delta interning,
//! process spawning, and mailbox enqueueing) consult [`IsolateQuotaAccount`] *before*
//! performing infallible `Vec` growth so quota exhaustion returns `SystemLimit` cleanly
//! or triggers [`ExhaustionPolicy::TerminateIsolate`]. Byte checks are preflights.
//! The isolate scheduler owns admission and the subsequent allocation. Atomic
//! counters allow observation and custody accounting across threads. They do
//! not reserve bytes between a check and its allocation.

use core::cell::Cell;
use core::num::NonZeroUsize;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

/// Action taken when an isolate exceeds a configured [`IsolateMemoryQuota`] limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExhaustionPolicy {
    /// Raise `erlang:error(system_limit)` inside the offending BEAM process while keeping
    /// the isolate alive so supervisors or callers can handle the failure.
    #[default]
    RaiseSystemLimit,
    /// Halt the isolate at the current turn boundary with `MemoryQuotaExceeded`.
    TerminateIsolate,
}

/// Resource dimension that triggered a hard quota refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IsolateQuotaKind {
    TotalBytes,
    BinaryBytes,
    EtsBytes,
    AtomBytes,
    EtsTables,
    Processes,
    MailboxMessages,
}

impl IsolateQuotaKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TotalBytes => "total_bytes",
            Self::BinaryBytes => "binary_bytes",
            Self::EtsBytes => "ets_bytes",
            Self::AtomBytes => "atom_bytes",
            Self::EtsTables => "ets_tables",
            Self::Processes => "processes",
            Self::MailboxMessages => "mailbox_messages",
        }
    }
}

/// Structured audit event emitted by an [`IsolateQuotaAccount`] when crossing watermarks
/// or refusing an allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IsolateQuotaAuditEvent {
    /// Emitted once per account when total live bytes first reach 90% of
    /// `max_total_bytes`, rounded up. A hook installed after that crossing does not
    /// see it.
    MemorySoftWatermark {
        used_bytes: usize,
        max_total_bytes: usize,
    },
    /// Emitted whenever a hard byte or count ceiling refuses an operation.
    MemoryHardRefusal {
        kind: IsolateQuotaKind,
        requested: usize,
        current: usize,
        limit: usize,
    },
    /// Emitted when a target actor's unread mailbox reaches `max_mailbox_messages`.
    MailboxOverflow {
        target_pid_raw: u64,
        unread_len: usize,
        limit: u32,
    },
}

/// Callback for quota watermarks and refusals. Watermarks crossed by `OriginAlloc`
/// are delivered after the allocating quota scope returns and restores the previous
/// scope. Direct quota checks and charges can deliver events synchronously.
pub type IsolateQuotaAuditFn = Arc<dyn Fn(IsolateQuotaAuditEvent) + Send + Sync>;

/// Per-isolate memory and cardinality bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IsolateMemoryQuota {
    /// Total live byte ceiling across `Processes + Binary + Ets + Code + Atom`.
    pub max_total_bytes: usize,
    /// Off-heap `RefcBin` / `WritableBin` byte ceiling.
    pub max_binary_bytes: usize,
    /// Per-isolate ETS byte ceiling.
    pub max_ets_bytes: usize,
    /// Maximum live ETS tables inside the isolate.
    pub max_ets_tables: u32,
    /// Maximum concurrent processes inside the isolate.
    pub max_processes: u32,
    /// Maximum unread ordinary messages per actor mailbox (`u32::MAX` =
    /// unlimited). Exit messages a trapping receiver gets and monitor
    /// `'DOWN'` messages always deliver and do not count against this limit.
    pub max_mailbox_messages: u32,
    /// Policy applied when any hard limit is exceeded.
    pub on_exhaustion: ExhaustionPolicy,
}

impl Default for IsolateMemoryQuota {
    fn default() -> Self {
        Self {
            max_total_bytes: 64 * 1024 * 1024,
            max_binary_bytes: 32 * 1024 * 1024,
            max_ets_bytes: 16 * 1024 * 1024,
            max_ets_tables: 64,
            max_processes: 1_024,
            max_mailbox_messages: 10_000,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
        }
    }
}

impl IsolateMemoryQuota {
    /// Unbounded configuration (`usize::MAX` / `u32::MAX`) for trusted VMs that only want accounting.
    #[must_use]
    pub const fn unlimited() -> Self {
        Self {
            max_total_bytes: usize::MAX,
            max_binary_bytes: usize::MAX,
            max_ets_bytes: usize::MAX,
            max_ets_tables: u32::MAX,
            max_processes: u32::MAX,
            max_mailbox_messages: u32::MAX,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
        }
    }
}

/// Snapshot of independently sampled live and peak owned byte counters.
/// Each category's peak is its own high-water mark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IsolateMemorySnapshot {
    pub processes_bytes: usize,
    pub processes_peak_bytes: usize,
    pub binary_bytes: usize,
    pub binary_peak_bytes: usize,
    /// Owned ETS allocations. Retained binary custody is attributed separately
    /// by [`IsolateQuotaAccount::ets_live_bytes`].
    pub ets_bytes: usize,
    pub ets_peak_bytes: usize,
    pub code_bytes: usize,
    pub code_peak_bytes: usize,
    pub atom_bytes: usize,
    pub atom_peak_bytes: usize,
    pub ets_tables: u32,
    pub processes: u32,
}

impl IsolateMemorySnapshot {
    /// Sum of the sampled owned byte counts.
    #[must_use]
    pub const fn total_bytes(&self) -> usize {
        self.processes_bytes
            .saturating_add(self.binary_bytes)
            .saturating_add(self.ets_bytes)
            .saturating_add(self.code_bytes)
            .saturating_add(self.atom_bytes)
    }
}

/// The owned-byte categories an [`IsolateQuotaAccount`] counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotaCategory {
    Processes,
    Binary,
    Ets,
    Code,
    Atom,
}
const NUM_CATS: usize = 5;

#[derive(Default)]
struct CatCounter {
    live: AtomicUsize,
    peak: AtomicUsize,
}

impl CatCounter {
    #[inline(always)]
    fn add(&self, delta: usize) -> usize {
        if delta == 0 {
            return self.live.load(Ordering::Relaxed);
        }
        let prev = self.live.fetch_add(delta, Ordering::Relaxed);
        let cur = prev.saturating_add(delta);
        self.peak.fetch_max(cur, Ordering::Relaxed);
        cur
    }

    #[inline(always)]
    fn sub_saturating(&self, delta: usize) {
        if delta == 0 {
            return;
        }
        let _ = self
            .live
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(delta))
            });
    }

    #[inline(always)]
    fn live(&self) -> usize {
        self.live.load(Ordering::Relaxed)
    }

    #[inline(always)]
    fn peak(&self) -> usize {
        self.peak.load(Ordering::Relaxed)
    }
}

/// Shared atomic quota ledger attached to one sandboxed `CoreVm` isolate.
pub struct IsolateQuotaAccount {
    quota: IsolateMemoryQuota,
    cats: [CatCounter; NUM_CATS],
    ets_bin_retained: AtomicUsize,
    total_live: AtomicUsize,
    ets_tables: AtomicUsize,
    processes: AtomicUsize,
    soft_watermark_emitted: AtomicBool,
    terminated_exceeded: AtomicBool,
    last_refusal: RwLock<Option<IsolateQuotaKind>>,
    audit_hook: RwLock<Option<IsolateQuotaAuditFn>>,
}

impl core::fmt::Debug for IsolateQuotaAccount {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("IsolateQuotaAccount")
            .field("quota", &self.quota)
            .field("snapshot", &self.snapshot())
            .field(
                "terminated_exceeded",
                &self.terminated_exceeded.load(Ordering::Relaxed),
            )
            .finish()
    }
}

impl IsolateQuotaAccount {
    #[must_use]
    pub fn new(quota: IsolateMemoryQuota) -> Arc<Self> {
        Arc::new(Self {
            quota,
            cats: Default::default(),
            ets_bin_retained: AtomicUsize::default(),
            total_live: AtomicUsize::new(0),
            ets_tables: AtomicUsize::new(0),
            processes: AtomicUsize::new(0),
            soft_watermark_emitted: AtomicBool::new(false),
            terminated_exceeded: AtomicBool::new(false),
            last_refusal: RwLock::new(None),
            audit_hook: RwLock::new(None),
        })
    }

    /// Creates a VM-wide memory ceiling account (`RaiseSystemLimit` on exhaustion).
    #[must_use]
    pub fn with_max_total_bytes(limit_bytes: u64) -> Arc<Self> {
        Self::new(IsolateMemoryQuota {
            max_total_bytes: usize::try_from(limit_bytes).unwrap_or(usize::MAX),
            ..IsolateMemoryQuota::unlimited()
        })
    }

    #[inline(always)]
    #[must_use]
    pub const fn quota(&self) -> &IsolateMemoryQuota {
        &self.quota
    }

    /// Installs the callback for later events. Events are not replayed, so a hook
    /// installed after the soft watermark was crossed never receives it.
    pub fn set_audit_hook(&self, hook: Option<IsolateQuotaAuditFn>) {
        *self
            .audit_hook
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = hook;
    }

    fn emit_audit(&self, event: IsolateQuotaAuditEvent) {
        let hook = self
            .audit_hook
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(cb) = hook {
            cb(event);
        }
    }

    #[inline(always)]
    #[must_use]
    pub fn is_terminated_by_quota(&self) -> bool {
        self.terminated_exceeded.load(Ordering::Acquire)
    }

    /// The terminating refusal under [`ExhaustionPolicy::TerminateIsolate`],
    /// or the latest recorded refusal under [`ExhaustionPolicy::RaiseSystemLimit`].
    #[must_use]
    pub fn last_refusal_kind(&self) -> Option<IsolateQuotaKind> {
        *self
            .last_refusal
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[inline]
    pub fn record_cat_alloc(&self, cat: QuotaCategory, bytes: usize) {
        if let Some(used_bytes) = self.charge_cat_alloc(cat, bytes) {
            self.emit_soft_watermark(used_bytes);
        }
    }

    #[inline]
    fn charge_cat_alloc(&self, cat: QuotaCategory, bytes: usize) -> Option<NonZeroUsize> {
        if bytes == 0 {
            return None;
        }
        self.cats[cat as usize].add(bytes);
        let prev_total = self.total_live.fetch_add(bytes, Ordering::Relaxed);
        let new_total = prev_total.saturating_add(bytes);
        self.crossed_soft_watermark(new_total)
    }

    #[inline]
    pub fn record_cat_dealloc(&self, cat: QuotaCategory, bytes: usize) {
        if bytes == 0 {
            return;
        }
        self.cats[cat as usize].sub_saturating(bytes);
        let _ = self
            .total_live
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(bytes))
            });
    }

    #[inline]
    fn crossed_soft_watermark(&self, new_total: usize) -> Option<NonZeroUsize> {
        if self.quota.max_total_bytes == usize::MAX {
            return None;
        }
        let max = self.quota.max_total_bytes;
        // 90%, rounded up, without overflow.
        let soft = max - max / 10;
        if soft > 0
            && new_total >= soft
            && !self.soft_watermark_emitted.swap(true, Ordering::AcqRel)
        {
            NonZeroUsize::new(new_total)
        } else {
            None
        }
    }

    fn emit_soft_watermark(&self, used_bytes: NonZeroUsize) {
        self.emit_audit(IsolateQuotaAuditEvent::MemorySoftWatermark {
            used_bytes: used_bytes.get(),
            max_total_bytes: self.quota.max_total_bytes,
        });
    }

    #[cold]
    fn note_hard_refusal(
        &self,
        kind: IsolateQuotaKind,
        requested: usize,
        current: usize,
        limit: usize,
    ) {
        if PROVISIONAL_QUOTA_MODE.with(Cell::get) {
            PROVISIONAL_QUOTA_TRIPPED.with(|c| c.set(true));
            if matches!(
                kind,
                IsolateQuotaKind::TotalBytes | IsolateQuotaKind::BinaryBytes
            ) {
                PROVISIONAL_QUOTA_GC_HELPFUL.with(|c| c.set(true));
            }
            return;
        }
        self.record_refusal_kind(kind);
        self.emit_audit(IsolateQuotaAuditEvent::MemoryHardRefusal {
            kind,
            requested,
            current,
            limit,
        });
    }

    fn record_refusal_kind(&self, kind: IsolateQuotaKind) {
        let mut reason = self
            .last_refusal
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.terminated_exceeded.load(Ordering::Relaxed) {
            *reason = Some(kind);
            if self.quota.on_exhaustion == ExhaustionPolicy::TerminateIsolate {
                self.terminated_exceeded.store(true, Ordering::Release);
            }
        }
    }

    /// Current owned bytes used for total-byte admission.
    #[inline(always)]
    #[must_use]
    pub fn total_live_bytes(&self) -> usize {
        self.total_live.load(Ordering::Relaxed)
    }

    #[inline(always)]
    #[must_use]
    pub fn binary_live_bytes(&self) -> usize {
        self.cats[QuotaCategory::Binary as usize].live()
    }

    /// Bytes attributed to ETS, including binary custody, for the ETS limit.
    #[inline(always)]
    #[must_use]
    pub fn ets_live_bytes(&self) -> usize {
        self.cats[QuotaCategory::Ets as usize]
            .live()
            .saturating_add(self.ets_bin_retained.load(Ordering::Relaxed))
    }

    #[inline]
    pub fn record_ets_bin_retain(&self, bytes: usize) {
        self.ets_bin_retained.fetch_add(bytes, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_ets_bin_release(&self, bytes: usize) {
        let _ = self
            .ets_bin_retained
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(bytes))
            });
    }

    /// Bytes still free under `max_total_bytes`.
    #[inline]
    #[must_use]
    pub fn remaining_total_bytes(&self) -> usize {
        self.quota
            .max_total_bytes
            .saturating_sub(self.total_live_bytes())
    }

    /// Checks whether `extra_bytes` would fit within `max_total_bytes` without recording a refusal.
    #[inline]
    #[must_use]
    pub fn would_fit_total_bytes(&self, extra_bytes: usize) -> bool {
        self.total_live_bytes().saturating_add(extra_bytes) <= self.quota.max_total_bytes
    }

    /// Records a `TotalBytes` hard refusal for `requested` bytes at `current` live bytes.
    #[cold]
    pub fn record_total_bytes_refusal(&self, requested: usize, current: usize) {
        self.note_hard_refusal(
            IsolateQuotaKind::TotalBytes,
            requested,
            current,
            self.quota.max_total_bytes,
        );
    }

    /// Checks whether adding `extra_bytes` of general process/heap memory fits within `max_total_bytes`.
    /// Admission and allocation must run under the same serialized owner.
    /// `OriginAlloc` records actual `Vec` capacity changes.
    #[inline]
    pub fn check_total_bytes(&self, extra_bytes: usize) -> bool {
        let cur = self.total_live_bytes();
        if cur.saturating_add(extra_bytes) > self.quota.max_total_bytes {
            self.note_hard_refusal(
                IsolateQuotaKind::TotalBytes,
                extra_bytes,
                cur,
                self.quota.max_total_bytes,
            );
            return false;
        }
        true
    }

    /// Checks whether allocating `extra_bytes` of off-heap binary memory fits within both
    /// `max_binary_bytes` and `max_total_bytes` WITHOUT recording a refusal yet (so callers
    /// can run an emergency GC first before calling [`Self::enforce_binary_bytes`]).
    #[inline]
    #[must_use]
    pub fn would_fit_binary_bytes(&self, extra_bytes: usize) -> bool {
        let cur_bin = self.binary_live_bytes();
        let cur_tot = self.total_live_bytes();
        cur_bin.saturating_add(extra_bytes) <= self.quota.max_binary_bytes
            && cur_tot.saturating_add(extra_bytes) <= self.quota.max_total_bytes
    }

    /// Enforces `max_binary_bytes` and `max_total_bytes`, recording a hard refusal (and tripping
    /// `TerminateIsolate` when configured) if `extra_bytes` exceeds either bound.
    /// Like [`Self::check_total_bytes`], this preflight leaves allocation to its caller.
    #[inline]
    pub fn enforce_binary_bytes(&self, extra_bytes: usize) -> bool {
        let cur_bin = self.binary_live_bytes();
        if cur_bin.saturating_add(extra_bytes) > self.quota.max_binary_bytes {
            self.note_hard_refusal(
                IsolateQuotaKind::BinaryBytes,
                extra_bytes,
                cur_bin,
                self.quota.max_binary_bytes,
            );
            return false;
        }
        self.check_total_bytes(extra_bytes)
    }

    /// Checks `max_ets_bytes` and `max_total_bytes` prior to inserting into an ETS table.
    /// The caller owns the subsequent allocation, as in [`Self::check_total_bytes`].
    #[inline]
    pub fn enforce_ets_bytes(&self, extra_bytes: usize) -> bool {
        let cur_ets = self.ets_live_bytes();
        if cur_ets.saturating_add(extra_bytes) > self.quota.max_ets_bytes {
            self.note_hard_refusal(
                IsolateQuotaKind::EtsBytes,
                extra_bytes,
                cur_ets,
                self.quota.max_ets_bytes,
            );
            return false;
        }
        self.check_total_bytes(extra_bytes)
    }

    /// Charges `extra_bytes` of `SplitAtomTable` delta memory directly (since `AtomTable`
    /// uses standard `String`/`HashMap` rather than `OriginAlloc`).
    /// Call under the same serialized admission owner as [`Self::check_total_bytes`].
    pub fn try_charge_atom_bytes(&self, extra_bytes: usize) -> bool {
        let cur_tot = self.total_live_bytes();
        if cur_tot.saturating_add(extra_bytes) > self.quota.max_total_bytes {
            self.note_hard_refusal(
                IsolateQuotaKind::AtomBytes,
                extra_bytes,
                cur_tot,
                self.quota.max_total_bytes,
            );
            return false;
        }
        self.record_cat_alloc(QuotaCategory::Atom, extra_bytes);
        true
    }

    /// Attempts to reserve one ETS table slot against `max_ets_tables`.
    pub fn try_acquire_ets_table(&self) -> bool {
        let max = self.quota.max_ets_tables as usize;
        let mut cur = self.ets_tables.load(Ordering::Relaxed);
        loop {
            if cur >= max {
                self.note_hard_refusal(IsolateQuotaKind::EtsTables, 1, cur, max);
                return false;
            }
            match self.ets_tables.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    pub fn release_ets_table(&self) {
        let _ = self
            .ets_tables
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(1))
            });
    }

    /// Attempts to reserve one process slot against `max_processes`.
    pub fn try_acquire_process(&self) -> bool {
        let max = self.quota.max_processes as usize;
        let mut cur = self.processes.load(Ordering::Relaxed);
        loop {
            if cur >= max {
                self.note_hard_refusal(IsolateQuotaKind::Processes, 1, cur, max);
                return false;
            }
            match self.processes.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    pub fn release_process(&self) {
        let _ = self
            .processes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(1))
            });
    }

    /// Records a `Processes` limit refusal (`max_processes`).
    pub fn note_process_limit_refusal(&self, current: usize) {
        self.note_hard_refusal(
            IsolateQuotaKind::Processes,
            1,
            current,
            self.quota.max_processes as usize,
        );
    }

    /// Checks whether a target mailbox with `unread_len` messages may accept another message.
    /// A refusal is final for this enqueue and is recorded even in a provisional scope.
    #[inline]
    pub fn check_mailbox_enqueue(&self, target_pid_raw: u64, unread_len: usize) -> bool {
        let limit = self.quota.max_mailbox_messages;
        if limit != u32::MAX && unread_len >= limit as usize {
            self.record_refusal_kind(IsolateQuotaKind::MailboxMessages);
            self.emit_audit(IsolateQuotaAuditEvent::MailboxOverflow {
                target_pid_raw,
                unread_len,
                limit,
            });
            return false;
        }
        true
    }

    #[must_use]
    pub fn snapshot(&self) -> IsolateMemorySnapshot {
        IsolateMemorySnapshot {
            processes_bytes: self.cats[QuotaCategory::Processes as usize].live(),
            processes_peak_bytes: self.cats[QuotaCategory::Processes as usize].peak(),
            binary_bytes: self.cats[QuotaCategory::Binary as usize].live(),
            binary_peak_bytes: self.cats[QuotaCategory::Binary as usize].peak(),
            ets_bytes: self.cats[QuotaCategory::Ets as usize].live(),
            ets_peak_bytes: self.cats[QuotaCategory::Ets as usize].peak(),
            code_bytes: self.cats[QuotaCategory::Code as usize].live(),
            code_peak_bytes: self.cats[QuotaCategory::Code as usize].peak(),
            atom_bytes: self.cats[QuotaCategory::Atom as usize].live(),
            atom_peak_bytes: self.cats[QuotaCategory::Atom as usize].peak(),
            ets_tables: self.ets_tables.load(Ordering::Relaxed) as u32,
            processes: self.processes.load(Ordering::Relaxed) as u32,
        }
    }
}

thread_local! {
    static ACTIVE_ISOLATE_QUOTA_ACTIVE: Cell<bool> = const { Cell::new(false) };
    static ACTIVE_ISOLATE_QUOTA: std::cell::RefCell<Option<Arc<IsolateQuotaAccount>>> =
        const { std::cell::RefCell::new(None) };
    // At most one allocator-generated watermark can cross per isolate.
    static PENDING_SOFT_WATERMARK: Cell<Option<NonZeroUsize>> = const { Cell::new(None) };
    static PROVISIONAL_QUOTA_MODE: Cell<bool> = const { Cell::new(false) };
    static PROVISIONAL_QUOTA_TRIPPED: Cell<bool> = const { Cell::new(false) };
    static PROVISIONAL_QUOTA_GC_HELPFUL: Cell<bool> = const { Cell::new(false) };
}

/// Fast 1-instruction TLS flag check (`false` on host VMs and outside isolate turns).
#[inline(always)]
#[must_use]
pub fn has_active_isolate_quota() -> bool {
    ACTIVE_ISOLATE_QUOTA_ACTIVE.with(Cell::get)
}

/// Returns `true` if the current thread has an active isolate quota that has already tripped
/// [`ExhaustionPolicy::TerminateIsolate`].
#[inline]
#[must_use]
pub fn is_current_isolate_terminated() -> bool {
    if !has_active_isolate_quota() {
        return false;
    }
    with_current_isolate_quota(|acct| acct.is_terminated_by_quota()).unwrap_or(false)
}

/// Returns `true` while executing inside [`with_provisional_quota_check`].
#[inline(always)]
#[must_use]
pub fn is_in_provisional_quota_check() -> bool {
    PROVISIONAL_QUOTA_MODE.with(Cell::get)
}

/// Runs `f` with provisional memory and resource-count refusals. These refusals
/// set `(tripped, gc_helpful)` and defer auditing and termination, so the caller
/// can collect and retry once if a byte pool can shrink. Each nested scope
/// returns its own flags and restores the enclosing scope's flags on exit.
/// Mailbox admission is final and bypasses this retry mechanism.
pub fn with_provisional_quota_check<R>(f: impl FnOnce() -> R) -> (R, bool, bool) {
    struct ProvisionalGuard {
        prev_mode: bool,
        prev_tripped: bool,
        prev_gc_helpful: bool,
    }
    impl Drop for ProvisionalGuard {
        fn drop(&mut self) {
            PROVISIONAL_QUOTA_MODE.with(|c| c.set(self.prev_mode));
            PROVISIONAL_QUOTA_TRIPPED.with(|c| c.set(self.prev_tripped));
            PROVISIONAL_QUOTA_GC_HELPFUL.with(|c| c.set(self.prev_gc_helpful));
        }
    }
    let prev_mode = PROVISIONAL_QUOTA_MODE.with(|c| {
        let old = c.get();
        c.set(true);
        old
    });
    let prev_tripped = PROVISIONAL_QUOTA_TRIPPED.with(|c| {
        let old = c.get();
        c.set(false);
        old
    });
    let prev_gc_helpful = PROVISIONAL_QUOTA_GC_HELPFUL.with(|c| {
        let old = c.get();
        c.set(false);
        old
    });
    let _guard = ProvisionalGuard {
        prev_mode,
        prev_tripped,
        prev_gc_helpful,
    };
    let out = f();
    let tripped = PROVISIONAL_QUOTA_TRIPPED.with(Cell::get);
    let gc_helpful = PROVISIONAL_QUOTA_GC_HELPFUL.with(Cell::get);
    (out, tripped, gc_helpful)
}

/// Runs `f` with `quota` bound as the current thread's active isolate quota account.
/// Delivers any allocator-generated watermark after `f` returns and the previous
/// quota scope has been restored.
pub fn with_isolate_quota<R>(quota: Option<&Arc<IsolateQuotaAccount>>, f: impl FnOnce() -> R) -> R {
    struct RestoreGuard {
        prev_active: bool,
        prev_arc: Option<Arc<IsolateQuotaAccount>>,
        prev_watermark: Option<NonZeroUsize>,
    }
    impl Drop for RestoreGuard {
        fn drop(&mut self) {
            let arc = self.prev_arc.take();
            let active = self.prev_active;
            ACTIVE_ISOLATE_QUOTA.with(|slot| {
                *slot.borrow_mut() = arc;
            });
            ACTIVE_ISOLATE_QUOTA_ACTIVE.with(|flag| flag.set(active));
            PENDING_SOFT_WATERMARK.with(|watermark| watermark.set(self.prev_watermark));
        }
    }

    let next_arc = quota.cloned();
    let next_active = next_arc.is_some();
    let prev_active = ACTIVE_ISOLATE_QUOTA_ACTIVE.with(|flag| {
        let old = flag.get();
        flag.set(next_active);
        old
    });
    let prev_arc = ACTIVE_ISOLATE_QUOTA.with(|slot| slot.borrow_mut().replace_opt(next_arc));
    let guard = RestoreGuard {
        prev_active,
        prev_arc,
        prev_watermark: PENDING_SOFT_WATERMARK.with(Cell::take),
    };
    let result = f();
    let watermark = PENDING_SOFT_WATERMARK.with(Cell::take);
    drop(guard);
    if let (Some(quota), Some(used_bytes)) = (quota, watermark) {
        quota.emit_soft_watermark(used_bytes);
    }
    result
}

trait OptionReplaceExt<T> {
    fn replace_opt(&mut self, next: Option<T>) -> Option<T>;
}

impl<T> OptionReplaceExt<T> for Option<T> {
    #[inline(always)]
    fn replace_opt(&mut self, next: Option<T>) -> Option<T> {
        core::mem::replace(self, next)
    }
}

/// Installs or clears a persistent [`IsolateQuotaAccount`] on a scheduler worker thread.
pub fn install_thread_isolate_quota(quota: Option<Arc<IsolateQuotaAccount>>) {
    let active = quota.is_some();
    ACTIVE_ISOLATE_QUOTA.with(|slot| {
        *slot.borrow_mut() = quota;
    });
    ACTIVE_ISOLATE_QUOTA_ACTIVE.with(|flag| flag.set(active));
    if !active {
        PENDING_SOFT_WATERMARK.with(|w| w.set(None));
    }
}

/// Invokes `f` with a reference to the thread's active [`IsolateQuotaAccount`], if one is bound.
#[inline]
pub fn with_current_isolate_quota<R>(f: impl FnOnce(&Arc<IsolateQuotaAccount>) -> R) -> Option<R> {
    if !has_active_isolate_quota() {
        return None;
    }
    // Clone the `Arc` before running `f` so `f` may allocate/deallocate (re-entering
    // `OriginAlloc`!) without conflicting with the `RefCell` borrow.
    let arc = ACTIVE_ISOLATE_QUOTA.with(|slot| slot.borrow().clone())?;
    Some(f(&arc))
}

#[inline]
pub(crate) fn record_thread_isolate_alloc(cat: QuotaCategory, bytes: usize) {
    if !has_active_isolate_quota() || bytes == 0 {
        return;
    }
    ACTIVE_ISOLATE_QUOTA.with(|slot| {
        if let Some(q) = slot.borrow().as_ref()
            && let Some(used_bytes) = q.charge_cat_alloc(cat, bytes)
        {
            // The container still needs to take ownership of the allocation.
            PENDING_SOFT_WATERMARK.with(|watermark| watermark.set(Some(used_bytes)));
        }
    });
}

#[inline]
pub(crate) fn record_thread_isolate_dealloc(cat: QuotaCategory, bytes: usize) {
    if !has_active_isolate_quota() || bytes == 0 {
        return;
    }
    ACTIVE_ISOLATE_QUOTA.with(|slot| {
        if let Some(q) = slot.borrow().as_ref() {
            q.record_cat_dealloc(cat, bytes);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_snapshot_counts_owned_binary_bytes_once() {
        let account = IsolateQuotaAccount::new(IsolateMemoryQuota::default());
        account.record_cat_alloc(QuotaCategory::Binary, 128);
        account.record_cat_alloc(QuotaCategory::Ets, 32);
        account.record_ets_bin_retain(128);
        assert_eq!(account.ets_live_bytes(), 160);
        assert_eq!(account.snapshot().total_bytes(), account.total_live_bytes());
    }

    #[test]
    fn soft_watermark_is_ninety_percent_rounded_up_even_for_small_caps() {
        let crossing = |max_total_bytes: usize, steps: &[usize]| {
            let account = IsolateQuotaAccount::new(IsolateMemoryQuota {
                max_total_bytes,
                ..IsolateMemoryQuota::default()
            });
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            let sink = Arc::clone(&seen);
            account.set_audit_hook(Some(Arc::new(move |event| {
                if let IsolateQuotaAuditEvent::MemorySoftWatermark { used_bytes, .. } = event {
                    sink.lock().unwrap().push(used_bytes);
                }
            })));
            for &bytes in steps {
                account.record_cat_alloc(QuotaCategory::Processes, bytes);
            }
            seen.lock().unwrap().clone()
        };
        // 90% of 19 is 17.1: 17 bytes stay below it, the 18th crosses it, once.
        assert_eq!(crossing(19, &[17, 1, 1]), [18]);
        // 90% of 5 is 4.5: a cap under ten bytes still has a watermark.
        assert_eq!(crossing(5, &[4, 1]), [5]);
    }

    #[test]
    fn quota_termination_keeps_the_first_refusal() {
        let account = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: 64,
            max_mailbox_messages: 0,
            on_exhaustion: ExhaustionPolicy::TerminateIsolate,
            ..IsolateMemoryQuota::default()
        });
        assert!(!account.check_mailbox_enqueue(0, 0));
        assert!(account.is_terminated_by_quota());
        assert!(!account.check_total_bytes(65));
        assert_eq!(
            account.last_refusal_kind(),
            Some(IsolateQuotaKind::MailboxMessages)
        );
    }
}
