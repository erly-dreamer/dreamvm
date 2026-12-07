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
//! or triggers [`ExhaustionPolicy::TerminateIsolate`]. Byte checks atomically reserve
//! in-flight bytes against the per-isolate counters (`reserved_total`, `reserved_binary`,
//! `reserved_ets`) so concurrent schedulers cannot overshoot a hard cap simultaneously;
//! subsequent `OriginAlloc` charges on the calling thread consume the pending reservation
//! and scope/guard exit releases any unused remainder.

use core::cell::Cell;
use core::num::NonZeroUsize;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

static NEXT_QUOTA_ACCOUNT_ID: AtomicU64 = AtomicU64::new(1);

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

/// Callback invoked when a restricted sandbox surface blocks an external call (`M:F/A`)
/// before reaching I/O or code-loading policies.
pub type SandboxMfaDenyAuditFn = Arc<dyn Fn(&str, &str, u8) + Send + Sync>;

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
    id: u64,
    quota: IsolateMemoryQuota,
    cats: [CatCounter; NUM_CATS],
    ets_bin_retained: AtomicUsize,
    total_live: AtomicUsize,
    reserved_total: AtomicUsize,
    reserved_binary: AtomicUsize,
    reserved_ets: AtomicUsize,
    ets_tables: AtomicUsize,
    processes: AtomicUsize,
    soft_watermark_emitted: AtomicBool,
    terminated_exceeded: AtomicBool,
    last_refusal: RwLock<Option<IsolateQuotaKind>>,
    audit_hook: RwLock<Option<IsolateQuotaAuditFn>>,
    mfa_deny_audit_hook: RwLock<Option<SandboxMfaDenyAuditFn>>,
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
            id: NEXT_QUOTA_ACCOUNT_ID.fetch_add(1, Ordering::Relaxed),
            quota,
            cats: Default::default(),
            ets_bin_retained: AtomicUsize::default(),
            total_live: AtomicUsize::new(0),
            reserved_total: AtomicUsize::new(0),
            reserved_binary: AtomicUsize::new(0),
            reserved_ets: AtomicUsize::new(0),
            ets_tables: AtomicUsize::new(0),
            processes: AtomicUsize::new(0),
            soft_watermark_emitted: AtomicBool::new(false),
            terminated_exceeded: AtomicBool::new(false),
            last_refusal: RwLock::new(None),
            audit_hook: RwLock::new(None),
            mfa_deny_audit_hook: RwLock::new(None),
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

    /// Installs a callback invoked whenever a restricted sandbox surface blocks an external call.
    pub fn set_mfa_deny_audit_hook(&self, hook: Option<SandboxMfaDenyAuditFn>) {
        *self
            .mfa_deny_audit_hook
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = hook;
    }

    /// Emits a structured notification to any installed sandbox MFA-denial audit hook.
    pub fn notify_mfa_denied(&self, module: &str, function: &str, arity: u8) {
        let hook = self
            .mfa_deny_audit_hook
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(cb) = hook {
            cb(module, function, arity);
        }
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
        let prev_total = self.total_live.fetch_add(bytes, Ordering::AcqRel);
        self.consume_thread_pending_reservation(cat, bytes);
        let new_total = prev_total.saturating_add(bytes);
        self.crossed_soft_watermark(new_total)
    }

    #[inline]
    fn release_reserved_counter(counter: &AtomicUsize, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let _ = counter.try_update(Ordering::AcqRel, Ordering::Relaxed, |cur| {
            Some(cur.saturating_sub(bytes))
        });
    }

    #[inline]
    fn consume_thread_pending_reservation(&self, cat: QuotaCategory, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let (take_tot, take_bin, take_ets) = THREAD_PENDING_RES.with(|cell| {
            let mut st = cell.get();
            if st.account_id != self.id || (st.total == 0 && st.binary == 0 && st.ets == 0) {
                return (0, 0, 0);
            }
            let take_tot = st.total.min(bytes);
            st.total -= take_tot;
            let take_bin = if cat == QuotaCategory::Binary {
                let t = st.binary.min(bytes);
                st.binary -= t;
                t
            } else {
                0
            };
            let take_ets = if cat == QuotaCategory::Ets {
                let t = st.ets.min(bytes);
                st.ets -= t;
                t
            } else {
                0
            };
            cell.set(st);
            (take_tot, take_bin, take_ets)
        });
        Self::release_reserved_counter(&self.reserved_total, take_tot);
        Self::release_reserved_counter(&self.reserved_binary, take_bin);
        Self::release_reserved_counter(&self.reserved_ets, take_ets);
    }

    #[inline]
    fn is_active_on_current_thread(&self) -> bool {
        if !has_active_isolate_quota() {
            return false;
        }
        ACTIVE_ISOLATE_QUOTA.with(|slot| slot.borrow().as_ref().is_some_and(|q| q.id == self.id))
    }

    #[inline]
    fn record_thread_pending_reservation(&self, total: usize, binary: usize, ets: usize) {
        if total == 0 && binary == 0 && ets == 0 {
            return;
        }
        if !self.is_active_on_current_thread() {
            // Standalone call outside `with_isolate_quota`: no thread-local `OriginAlloc`
            // hook or scope-exit flush will fire for `self`, so release immediately instead
            // of leaking `reserved_*`.
            Self::release_reserved_counter(&self.reserved_total, total);
            Self::release_reserved_counter(&self.reserved_binary, binary);
            Self::release_reserved_counter(&self.reserved_ets, ets);
            return;
        }
        THREAD_PENDING_RES.with(|cell| {
            let mut st = cell.get();
            if st.account_id != self.id {
                st = ThreadPendingReservation {
                    account_id: self.id,
                    total: 0,
                    binary: 0,
                    ets: 0,
                };
            }
            st.total = st.total.saturating_add(total);
            st.binary = st.binary.saturating_add(binary);
            st.ets = st.ets.saturating_add(ets);
            cell.set(st);
        });
    }

    #[inline]
    fn current_thread_pending_for_self(&self) -> (usize, usize, usize) {
        if !has_active_isolate_quota() {
            return (0, 0, 0);
        }
        THREAD_PENDING_RES.with(|cell| {
            let st = cell.get();
            if st.account_id == self.id {
                (st.total, st.binary, st.ets)
            } else {
                (0, 0, 0)
            }
        })
    }

    #[inline]
    fn release_thread_pending_up_to(&self, total: usize, binary: usize, ets: usize) {
        if total == 0 && binary == 0 && ets == 0 {
            return;
        }
        let (rel_tot, rel_bin, rel_ets) = THREAD_PENDING_RES.with(|cell| {
            let mut st = cell.get();
            if st.account_id != self.id || (st.total == 0 && st.binary == 0 && st.ets == 0) {
                return (0, 0, 0);
            }
            let rt = st.total.min(total);
            let rb = st.binary.min(binary);
            let re = st.ets.min(ets);
            st.total -= rt;
            st.binary -= rb;
            st.ets -= re;
            cell.set(st);
            (rt, rb, re)
        });
        Self::release_reserved_counter(&self.reserved_total, rel_tot);
        Self::release_reserved_counter(&self.reserved_binary, rel_bin);
        Self::release_reserved_counter(&self.reserved_ets, rel_ets);
    }

    #[inline]
    fn drain_thread_pending_for_self(&self) {
        let (rel_tot, rel_bin, rel_ets) = THREAD_PENDING_RES.with(|cell| {
            let st = cell.get();
            if st.account_id != self.id || (st.total == 0 && st.binary == 0 && st.ets == 0) {
                return (0, 0, 0);
            }
            cell.set(ThreadPendingReservation::default());
            (st.total, st.binary, st.ets)
        });
        Self::release_reserved_counter(&self.reserved_total, rel_tot);
        Self::release_reserved_counter(&self.reserved_binary, rel_bin);
        Self::release_reserved_counter(&self.reserved_ets, rel_ets);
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
        if bytes == 0 {
            return;
        }
        self.ets_bin_retained.fetch_add(bytes, Ordering::Relaxed);
        // `estimate_ets_term_bytes` reserves both `ets` and `total` for retained `RefcBin`
        // payloads even though `RefcBin` backing is already accounted in `total_live` via
        // `OriginAlloc<Binaries>`. Release both pending counters as custody attaches.
        self.release_thread_pending_up_to(bytes, 0, bytes);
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
        let used = self
            .total_live_bytes()
            .saturating_add(self.reserved_total.load(Ordering::Acquire));
        self.quota.max_total_bytes.saturating_sub(used)
    }

    /// Checks whether `extra_bytes` would fit within `max_total_bytes` without recording a refusal.
    #[inline]
    #[must_use]
    pub fn would_fit_total_bytes(&self, extra_bytes: usize) -> bool {
        let used = self
            .total_live_bytes()
            .saturating_add(self.reserved_total.load(Ordering::Acquire));
        used.saturating_add(extra_bytes) <= self.quota.max_total_bytes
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

    #[inline]
    fn reserve_total_atomic(&self, extra_bytes: usize) -> Result<(), usize> {
        let max = self.quota.max_total_bytes;
        let mut observed = 0usize;
        self.reserved_total
            .try_update(Ordering::AcqRel, Ordering::Acquire, |res| {
                let cur = self.total_live.load(Ordering::Acquire).saturating_add(res);
                observed = cur;
                let next_cur = cur.checked_add(extra_bytes)?;
                (next_cur <= max).then_some(res.checked_add(extra_bytes)?)
            })
            .map(|_| ())
            .map_err(|_| observed)
    }

    #[inline]
    fn reserve_binary_atomic(&self, extra_bytes: usize) -> Result<(), usize> {
        let max = self.quota.max_binary_bytes;
        let mut observed = 0usize;
        self.reserved_binary
            .try_update(Ordering::AcqRel, Ordering::Acquire, |res| {
                let cur = self.binary_live_bytes().saturating_add(res);
                observed = cur;
                let next_cur = cur.checked_add(extra_bytes)?;
                (next_cur <= max).then_some(res.checked_add(extra_bytes)?)
            })
            .map(|_| ())
            .map_err(|_| observed)
    }

    #[inline]
    fn reserve_ets_atomic(&self, extra_bytes: usize) -> Result<(), usize> {
        let max = self.quota.max_ets_bytes;
        let mut observed = 0usize;
        self.reserved_ets
            .try_update(Ordering::AcqRel, Ordering::Acquire, |res| {
                let cur = self.ets_live_bytes().saturating_add(res);
                observed = cur;
                let next_cur = cur.checked_add(extra_bytes)?;
                (next_cur <= max).then_some(res.checked_add(extra_bytes)?)
            })
            .map(|_| ())
            .map_err(|_| observed)
    }

    /// Atomically reserves `extra_bytes` of general process/heap memory against `max_total_bytes`
    /// until the returned [`OwnedQuotaReservation`] is dropped.
    pub fn try_reserve_total_bytes(
        self: &Arc<Self>,
        extra_bytes: usize,
    ) -> Option<OwnedQuotaReservation> {
        let (pend_tot, _, _) = self.current_thread_pending_for_self();
        let need_tot = extra_bytes.saturating_sub(pend_tot);
        match self.reserve_total_atomic(need_tot) {
            Ok(()) => {
                let via_thread = self.is_active_on_current_thread();
                if via_thread {
                    self.record_thread_pending_reservation(need_tot, 0, 0);
                }
                Some(OwnedQuotaReservation {
                    account: Arc::clone(self),
                    total: need_tot,
                    binary: 0,
                    ets: 0,
                    via_thread_pending: via_thread,
                })
            }
            Err(cur) => {
                self.note_hard_refusal(
                    IsolateQuotaKind::TotalBytes,
                    need_tot,
                    cur,
                    self.quota.max_total_bytes,
                );
                None
            }
        }
    }

    /// Atomically reserves `extra_bytes` of off-heap binary memory against `max_binary_bytes`
    /// and `max_total_bytes` until the returned [`OwnedQuotaReservation`] is dropped.
    pub fn try_reserve_binary_bytes(
        self: &Arc<Self>,
        extra_bytes: usize,
    ) -> Option<OwnedQuotaReservation> {
        let (pend_tot, pend_bin, _) = self.current_thread_pending_for_self();
        let need_bin = extra_bytes.saturating_sub(pend_bin);
        let need_tot = extra_bytes.saturating_sub(pend_tot);
        if let Err(cur_bin) = self.reserve_binary_atomic(need_bin) {
            self.note_hard_refusal(
                IsolateQuotaKind::BinaryBytes,
                need_bin,
                cur_bin,
                self.quota.max_binary_bytes,
            );
            return None;
        }
        if let Err(cur_tot) = self.reserve_total_atomic(need_tot) {
            Self::release_reserved_counter(&self.reserved_binary, need_bin);
            self.note_hard_refusal(
                IsolateQuotaKind::TotalBytes,
                need_tot,
                cur_tot,
                self.quota.max_total_bytes,
            );
            return None;
        }
        let via_thread = self.is_active_on_current_thread();
        if via_thread {
            self.record_thread_pending_reservation(need_tot, need_bin, 0);
        }
        Some(OwnedQuotaReservation {
            account: Arc::clone(self),
            total: need_tot,
            binary: need_bin,
            ets: 0,
            via_thread_pending: via_thread,
        })
    }

    /// Atomically reserves `extra_bytes` of ETS memory against `max_ets_bytes` and
    /// `max_total_bytes` until the returned [`OwnedQuotaReservation`] is dropped.
    pub fn try_reserve_ets_bytes(
        self: &Arc<Self>,
        extra_bytes: usize,
    ) -> Option<OwnedQuotaReservation> {
        let (pend_tot, _, pend_ets) = self.current_thread_pending_for_self();
        let need_ets = extra_bytes.saturating_sub(pend_ets);
        let need_tot = extra_bytes.saturating_sub(pend_tot);
        if let Err(cur_ets) = self.reserve_ets_atomic(need_ets) {
            self.note_hard_refusal(
                IsolateQuotaKind::EtsBytes,
                need_ets,
                cur_ets,
                self.quota.max_ets_bytes,
            );
            return None;
        }
        if let Err(cur_tot) = self.reserve_total_atomic(need_tot) {
            Self::release_reserved_counter(&self.reserved_ets, need_ets);
            self.note_hard_refusal(
                IsolateQuotaKind::TotalBytes,
                need_tot,
                cur_tot,
                self.quota.max_total_bytes,
            );
            return None;
        }
        let via_thread = self.is_active_on_current_thread();
        if via_thread {
            self.record_thread_pending_reservation(need_tot, 0, need_ets);
        }
        Some(OwnedQuotaReservation {
            account: Arc::clone(self),
            total: need_tot,
            binary: 0,
            ets: need_ets,
            via_thread_pending: via_thread,
        })
    }

    /// Atomically reserves `extra_bytes` of general process/heap memory against `max_total_bytes`
    /// using lock-free `fetch_update` admission. Subsequent `OriginAlloc` charges on this thread
    /// consume the reservation, and scope exit releases any unused remainder.
    #[inline]
    pub fn check_total_bytes(&self, extra_bytes: usize) -> bool {
        let (pend_tot, _, _) = self.current_thread_pending_for_self();
        let need_tot = extra_bytes.saturating_sub(pend_tot);
        match self.reserve_total_atomic(need_tot) {
            Ok(()) => {
                self.record_thread_pending_reservation(need_tot, 0, 0);
                true
            }
            Err(cur) => {
                self.note_hard_refusal(
                    IsolateQuotaKind::TotalBytes,
                    need_tot,
                    cur,
                    self.quota.max_total_bytes,
                );
                false
            }
        }
    }

    /// Checks whether allocating `extra_bytes` of off-heap binary memory fits within both
    /// `max_binary_bytes` and `max_total_bytes` WITHOUT recording a refusal yet (so callers
    /// can run an emergency GC first before calling [`Self::enforce_binary_bytes`]).
    #[inline]
    #[must_use]
    pub fn would_fit_binary_bytes(&self, extra_bytes: usize) -> bool {
        let (pend_tot, pend_bin, _) = self.current_thread_pending_for_self();
        let need_bin = extra_bytes.saturating_sub(pend_bin);
        let need_tot = extra_bytes.saturating_sub(pend_tot);
        let cur_bin = self
            .binary_live_bytes()
            .saturating_add(self.reserved_binary.load(Ordering::Acquire));
        let cur_tot = self
            .total_live_bytes()
            .saturating_add(self.reserved_total.load(Ordering::Acquire));
        cur_bin.saturating_add(need_bin) <= self.quota.max_binary_bytes
            && cur_tot.saturating_add(need_tot) <= self.quota.max_total_bytes
    }

    /// Atomically reserves `extra_bytes` against `max_binary_bytes` and `max_total_bytes`,
    /// recording a hard refusal (and tripping `TerminateIsolate` when configured) if either
    /// bound would be exceeded.
    #[inline]
    pub fn enforce_binary_bytes(&self, extra_bytes: usize) -> bool {
        let (pend_tot, pend_bin, _) = self.current_thread_pending_for_self();
        let need_bin = extra_bytes.saturating_sub(pend_bin);
        let need_tot = extra_bytes.saturating_sub(pend_tot);
        if let Err(cur_bin) = self.reserve_binary_atomic(need_bin) {
            self.note_hard_refusal(
                IsolateQuotaKind::BinaryBytes,
                need_bin,
                cur_bin,
                self.quota.max_binary_bytes,
            );
            return false;
        }
        if let Err(cur_tot) = self.reserve_total_atomic(need_tot) {
            Self::release_reserved_counter(&self.reserved_binary, need_bin);
            self.note_hard_refusal(
                IsolateQuotaKind::TotalBytes,
                need_tot,
                cur_tot,
                self.quota.max_total_bytes,
            );
            return false;
        }
        self.record_thread_pending_reservation(need_tot, need_bin, 0);
        true
    }

    /// Atomically reserves `extra_bytes` against `max_ets_bytes` and `max_total_bytes` prior
    /// to inserting into an ETS table.
    #[inline]
    pub fn enforce_ets_bytes(&self, extra_bytes: usize) -> bool {
        let (pend_tot, _, pend_ets) = self.current_thread_pending_for_self();
        let need_ets = extra_bytes.saturating_sub(pend_ets);
        let need_tot = extra_bytes.saturating_sub(pend_tot);
        if let Err(cur_ets) = self.reserve_ets_atomic(need_ets) {
            self.note_hard_refusal(
                IsolateQuotaKind::EtsBytes,
                need_ets,
                cur_ets,
                self.quota.max_ets_bytes,
            );
            return false;
        }
        if let Err(cur_tot) = self.reserve_total_atomic(need_tot) {
            Self::release_reserved_counter(&self.reserved_ets, need_ets);
            self.note_hard_refusal(
                IsolateQuotaKind::TotalBytes,
                need_tot,
                cur_tot,
                self.quota.max_total_bytes,
            );
            return false;
        }
        self.record_thread_pending_reservation(need_tot, 0, need_ets);
        true
    }

    /// Atomically charges `bytes` directly against `cat` and `total_live` when
    /// `total_live + reserved_total + bytes <= max_total_bytes`, without touching
    /// thread-local `THREAD_PENDING_RES` pending credit.
    ///
    /// Serializes against concurrent `reserve_total_atomic` callers by
    /// claiming `bytes` in `reserved_total` first, transferring to `total_live`
    /// before releasing `reserved_total` (`AcqRel`/`Acquire` release-acquire edge).
    /// If the soft-watermark audit hook unwinds, the charge is refunded automatically.
    ///
    /// Unlike [`Self::try_reserve_total_bytes`], this charge persists across TLS quota
    /// scope exits until explicitly refunded via [`Self::release_persistent_bytes`].
    /// Intended for long-lived non-`OriginAlloc` backing such as fiber stacks.
    pub fn try_charge_persistent_bytes(&self, cat: QuotaCategory, bytes: usize) -> bool {
        if bytes == 0 {
            return true;
        }
        let max = self.quota.max_total_bytes;
        if let Err(observed) = self.reserve_total_atomic(bytes) {
            self.note_hard_refusal(IsolateQuotaKind::TotalBytes, bytes, observed, max);
            return false;
        }
        let prev_live = self.total_live.fetch_add(bytes, Ordering::AcqRel);
        self.cats[cat as usize].add(bytes);
        Self::release_reserved_counter(&self.reserved_total, bytes);

        struct RefundGuard<'a> {
            acct: &'a IsolateQuotaAccount,
            cat: QuotaCategory,
            bytes: usize,
            armed: bool,
        }
        impl Drop for RefundGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    self.acct.release_persistent_bytes(self.cat, self.bytes);
                }
            }
        }
        let mut guard = RefundGuard {
            acct: self,
            cat,
            bytes,
            armed: true,
        };
        let new_total = prev_live.saturating_add(bytes);
        if let Some(used_bytes) = self.crossed_soft_watermark(new_total) {
            self.emit_soft_watermark(used_bytes);
        }
        guard.armed = false;
        true
    }

    /// Refunds `bytes` previously charged via [`Self::try_charge_persistent_bytes`],
    /// subtracting from `cat` and `total_live` saturating at `0`.
    #[inline]
    pub fn release_persistent_bytes(&self, cat: QuotaCategory, bytes: usize) {
        if bytes == 0 {
            return;
        }
        self.cats[cat as usize].sub_saturating(bytes);
        let _ = self
            .total_live
            .try_update(Ordering::AcqRel, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(bytes))
            });
    }

    /// [`Self::try_charge_persistent_bytes`], refunded when the returned charge is dropped.
    #[must_use]
    pub fn try_hold_persistent_bytes(
        self: &Arc<Self>,
        cat: QuotaCategory,
        bytes: usize,
    ) -> Option<PersistentQuotaCharge> {
        self.try_charge_persistent_bytes(cat, bytes)
            .then(|| PersistentQuotaCharge {
                account: Arc::clone(self),
                cat,
                bytes,
            })
    }

    /// Atomically charges `extra_bytes` of `SplitAtomTable` delta memory against `max_total_bytes`
    /// using lock-free `try_update` admission.
    pub fn try_charge_atom_bytes(&self, extra_bytes: usize) -> bool {
        let max = self.quota.max_total_bytes;
        let mut observed = 0usize;
        let res = self
            .total_live
            .try_update(Ordering::AcqRel, Ordering::Acquire, |live| {
                let cur = live.saturating_add(self.reserved_total.load(Ordering::Acquire));
                observed = cur;
                let next_cur = cur.checked_add(extra_bytes)?;
                (next_cur <= max).then_some(live.checked_add(extra_bytes)?)
            });
        match res {
            Ok(prev_live) => {
                if extra_bytes > 0 {
                    self.cats[QuotaCategory::Atom as usize].add(extra_bytes);
                    let new_total = prev_live.saturating_add(extra_bytes);
                    if let Some(used_bytes) = self.crossed_soft_watermark(new_total) {
                        self.emit_soft_watermark(used_bytes);
                    }
                }
                true
            }
            Err(_) => {
                self.note_hard_refusal(IsolateQuotaKind::AtomBytes, extra_bytes, observed, max);
                false
            }
        }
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

/// Bytes charged to an isolate until this is dropped, on any thread
/// ([`IsolateQuotaAccount::try_hold_persistent_bytes`]).
pub struct PersistentQuotaCharge {
    account: Arc<IsolateQuotaAccount>,
    cat: QuotaCategory,
    bytes: usize,
}

impl Drop for PersistentQuotaCharge {
    fn drop(&mut self) {
        self.account.release_persistent_bytes(self.cat, self.bytes);
    }
}

/// Scoped RAII reservation holding in-flight quota bytes across an allocation until drop.
pub struct OwnedQuotaReservation {
    account: Arc<IsolateQuotaAccount>,
    total: usize,
    binary: usize,
    ets: usize,
    via_thread_pending: bool,
}

impl Drop for OwnedQuotaReservation {
    fn drop(&mut self) {
        if self.via_thread_pending {
            self.account
                .release_thread_pending_up_to(self.total, self.binary, self.ets);
        } else {
            IsolateQuotaAccount::release_reserved_counter(&self.account.reserved_total, self.total);
            IsolateQuotaAccount::release_reserved_counter(
                &self.account.reserved_binary,
                self.binary,
            );
            IsolateQuotaAccount::release_reserved_counter(&self.account.reserved_ets, self.ets);
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ThreadPendingReservation {
    account_id: u64,
    total: usize,
    binary: usize,
    ets: usize,
}

thread_local! {
    static ACTIVE_ISOLATE_QUOTA_ACTIVE: Cell<bool> = const { Cell::new(false) };
    static ACTIVE_ISOLATE_QUOTA: std::cell::RefCell<Option<Arc<IsolateQuotaAccount>>> =
        const { std::cell::RefCell::new(None) };
    // At most one allocator-generated watermark can cross per isolate.
    static PENDING_SOFT_WATERMARK: Cell<Option<NonZeroUsize>> = const { Cell::new(None) };
    static THREAD_PENDING_RES: Cell<ThreadPendingReservation> =
        const { Cell::new(ThreadPendingReservation { account_id: 0, total: 0, binary: 0, ets: 0 }) };
    static PROVISIONAL_QUOTA_MODE: Cell<bool> = const { Cell::new(false) };
    static PROVISIONAL_QUOTA_TRIPPED: Cell<bool> = const { Cell::new(false) };
    static PROVISIONAL_QUOTA_GC_HELPFUL: Cell<bool> = const { Cell::new(false) };
}

/// Releases any unconsumed thread-local quota reservation attached to the active isolate quota.
#[inline]
pub fn flush_thread_pending_reservations() {
    if !has_active_isolate_quota() {
        return;
    }
    ACTIVE_ISOLATE_QUOTA.with(|slot| {
        if let Some(q) = slot.borrow().as_ref() {
            q.drain_thread_pending_for_self();
        }
    });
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
        prev_pending: ThreadPendingReservation,
    }
    impl Drop for RestoreGuard {
        fn drop(&mut self) {
            ACTIVE_ISOLATE_QUOTA.with(|slot| {
                if let Some(cur) = slot.borrow().as_ref() {
                    cur.drain_thread_pending_for_self();
                }
            });
            let arc = self.prev_arc.take();
            let active = self.prev_active;
            ACTIVE_ISOLATE_QUOTA.with(|slot| {
                *slot.borrow_mut() = arc;
            });
            ACTIVE_ISOLATE_QUOTA_ACTIVE.with(|flag| flag.set(active));
            PENDING_SOFT_WATERMARK.with(|watermark| watermark.set(self.prev_watermark));
            THREAD_PENDING_RES.with(|pending| pending.set(self.prev_pending));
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
        prev_pending: THREAD_PENDING_RES.with(Cell::take),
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
    ACTIVE_ISOLATE_QUOTA.with(|slot| {
        if let Some(prev) = slot.borrow().as_ref() {
            prev.drain_thread_pending_for_self();
        }
    });
    let active = quota.is_some();
    ACTIVE_ISOLATE_QUOTA.with(|slot| {
        *slot.borrow_mut() = quota;
    });
    ACTIVE_ISOLATE_QUOTA_ACTIVE.with(|flag| flag.set(active));
    if !active {
        PENDING_SOFT_WATERMARK.with(|w| w.set(None));
        THREAD_PENDING_RES.with(|p| p.set(ThreadPendingReservation::default()));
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

    #[test]
    fn atomic_quota_admission_never_exceeds_ceiling_under_contention() {
        use std::sync::Barrier;

        let cap = 256usize;
        let chunk = 32usize;
        let threads = 8usize;

        // 1. `try_charge_atom_bytes` across contending threads never admits more than `cap`.
        let atom_acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: cap,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::unlimited()
        });
        let bar = Arc::new(Barrier::new(threads));
        let mut handles = Vec::new();
        for _ in 0..threads {
            let a = Arc::clone(&atom_acct);
            let b = Arc::clone(&bar);
            handles.push(std::thread::spawn(move || {
                b.wait();
                let mut admitted = 0usize;
                for _ in 0..16 {
                    if a.try_charge_atom_bytes(chunk) {
                        admitted += chunk;
                    }
                }
                admitted
            }));
        }
        let total_admitted: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(total_admitted, cap);
        assert_eq!(atom_acct.total_live_bytes(), cap);

        // 2. `try_reserve_binary_bytes` / `try_reserve_ets_bytes` / `try_reserve_total_bytes`
        //    keep held reservations strictly within ceilings under concurrent pressure.
        let res_acct = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: cap,
            max_binary_bytes: cap,
            max_ets_bytes: cap,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::unlimited()
        });
        let bar2 = Arc::new(Barrier::new(threads));
        let mut handles2 = Vec::new();
        for tid in 0..threads {
            let a = Arc::clone(&res_acct);
            let b = Arc::clone(&bar2);
            handles2.push(std::thread::spawn(move || {
                b.wait();
                let mut held = Vec::new();
                for _ in 0..16 {
                    let g = match tid % 3 {
                        0 => a.try_reserve_binary_bytes(chunk),
                        1 => a.try_reserve_ets_bytes(chunk),
                        _ => a.try_reserve_total_bytes(chunk),
                    };
                    if let Some(guard) = g {
                        held.push(guard);
                    }
                }
                let admitted = held.len() * chunk;
                // Keep reservations held until all threads finish racing so the
                // total sum of admitted bytes across threads must stay `<= cap`.
                b.wait();
                drop(held);
                admitted
            }));
        }
        let held_sum: usize = handles2.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(held_sum, cap);
        // After dropping all guards, reservations return to 0 and full-cap checks succeed
        // both inside and outside an active isolate quota scope.
        with_isolate_quota(Some(&res_acct), || {
            assert!(res_acct.check_total_bytes(cap));
            flush_thread_pending_reservations();
            assert!(res_acct.enforce_binary_bytes(cap));
            flush_thread_pending_reservations();
            assert!(res_acct.enforce_ets_bytes(cap));
            flush_thread_pending_reservations();
        });
        assert!(res_acct.check_total_bytes(cap));
        assert!(res_acct.enforce_binary_bytes(cap));
        assert!(res_acct.enforce_ets_bytes(cap));
    }

    #[test]
    fn persistent_byte_charge_survives_tls_quota_scope_exit_and_releases_cleanly() {
        let account = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: 1024,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::unlimited()
        });
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        account.set_audit_hook(Some(Arc::new(move |event| {
            sink.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(event);
        })));

        with_isolate_quota(Some(&account), || {
            assert!(account.try_charge_persistent_bytes(QuotaCategory::Processes, 960));
            assert_eq!(account.total_live_bytes(), 960);
            assert_eq!(account.snapshot().processes_bytes, 960);
            assert!(!account.try_charge_persistent_bytes(QuotaCategory::Processes, 128));
            flush_thread_pending_reservations();
            assert_eq!(account.total_live_bytes(), 960);
        });

        // Exiting the TLS quota scope must NOT clear the persistent charge.
        assert_eq!(account.total_live_bytes(), 960);
        assert_eq!(account.snapshot().processes_bytes, 960);
        assert_eq!(account.remaining_total_bytes(), 64);

        let events = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(
            events.contains(&IsolateQuotaAuditEvent::MemorySoftWatermark {
                used_bytes: 960,
                max_total_bytes: 1024,
            })
        );
        assert!(events.contains(&IsolateQuotaAuditEvent::MemoryHardRefusal {
            kind: IsolateQuotaKind::TotalBytes,
            requested: 128,
            current: 960,
            limit: 1024,
        }));

        // Explicit release restores live bytes to 0 and saturates on over-release.
        account.release_persistent_bytes(QuotaCategory::Processes, 960);
        assert_eq!(account.total_live_bytes(), 0);
        assert_eq!(account.snapshot().processes_bytes, 0);
        assert_eq!(account.snapshot().processes_peak_bytes, 960);
        account.release_persistent_bytes(QuotaCategory::Processes, 64);
        assert_eq!(account.total_live_bytes(), 0);
    }
}
