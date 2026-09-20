//! One-shot process timers for DREAM's runtime: arm a deadline, cancel it by
//! reference, and drain everything that has come due.
//!
//! [`TimerWheel`] is a deadline-ordered store. It holds timer destinations and
//! payloads but does not read the clock, resolve registered names, or deliver
//! messages. Its owner supplies monotonic millisecond timestamps, calls
//! [`TimerWheel::expire`] to drain due timers, and handles each returned
//! [`FiredTimer`]. Destination lookup, message construction, delivery, and
//! process wakeup belong to the caller, so timer ordering stays deterministic
//! and process behavior stays out of this crate.
//!
//! # Quick start
//!
//! ```
//! use dreamvm_term::{OffHeapTerm, Term, VmIdentityDomain};
//! use dreamvm_timer::{DeliveryKind, TimerWheel};
//!
//! let destination = Term::int(7);
//! let message = Term::int(42);
//! let mut timers = TimerWheel::new_in_domain(VmIdentityDomain::new());
//! let timer_ref = timers.start(
//!     1_000,
//!     250,
//!     OffHeapTerm::detach(&destination),
//!     OffHeapTerm::detach(&message),
//!     DeliveryKind::Bare,
//! );
//!
//! assert_eq!(timers.read(&timer_ref, 1_100), Some(150));
//! assert!(timers.expire(1_249).is_empty());
//! let fired = timers.expire(1_250);
//! assert_eq!(fired[0].timer_ref, timer_ref);
//! ```
//!
//! # Background: BEAM timers
//!
//! On the BEAM, `erlang:send_after/3` arranges for a message to be delivered
//! to a process after a delay, and `erlang:start_timer/3` arranges for a
//! `{timeout, Ref, Msg}` tuple to be delivered instead. Both return a
//! reference. `erlang:read_timer/1` reports the remaining time without firing,
//! and `erlang:cancel_timer/1` removes a pending timer. [`TimerWheel`] is the
//! data structure behind those operations: it orders timers by deadline,
//! cancels them by reference, and yields the fired set in deadline order.
//!
//! # Main entry points
//!
//! - [`TimerWheel`]: arm, read, cancel, and drain one-shot timers.
//! - [`TimerWheel::start`], [`TimerWheel::start_abs`], and
//!   [`TimerWheel::start_with_ref`]: register a timer with a relative delay, an
//!   absolute deadline, or a caller-supplied reference.
//! - [`TimerWheel::cancel`], [`TimerWheel::read`], [`TimerWheel::expire`], and
//!   [`TimerWheel::next_deadline`]: cancel a timer, peek remaining time, drain
//!   due timers, and report the next live deadline.
//! - [`FiredTimer`] and [`DeliveryKind`]: the fired value and the message shape
//!   the process runtime should produce on expiry.
//! - [`now_ms`], [`now_ns`], and [`VirtualClock`]: the process-wide monotonic
//!   clock shared with `erlang:monotonic_time`, plus an injectable clock for
//!   test VMs.
//!
//! # Related crates
//!
//! - `dreamvm-process`: owns destination validation, registered-name lookup,
//!   message construction, delivery, and process wakeup.
//! - `dreamvm-bif-erlang`: implements the `send_after`, `start_timer`,
//!   `read_timer`, and `cancel_timer` BIF contract on top of this wheel.
//! - `dreamvm-term`: provides `OffHeapTerm` (detached timer payloads) and
//!   `Term` (the fired payload type).
//! - `erly-symbols`: provides the reference and atom types.
//!
//! # Runtime stance
//!
//! [`TimerWheel`] is a sans-I/O data structure: no clock reads, no I/O, no
//! locks, no threads. DREAM keeps one wheel in each scheduler's ProcessState;
//! mutation requires `&mut TimerWheel`, so the owning scheduler's exclusive
//! access is the synchronization. Cross-scheduler reads and cancellations are
//! routed to the scheduler encoded in the timer reference
//! ([`arming_home_of_ref`]).
//!
//! Timers are one-shot: there are no repeating or interval timers. The wheel
//! does not validate destinations or resolve registered names. The clock
//! helpers ([`now_ms`] and [`now_ns`]) read a process-wide monotonic epoch
//! shared with `erlang:monotonic_time`; a test VM may install a [`VirtualClock`]
//! to freeze and advance time deterministically, while a production VM does
//! not.

use std::cmp::{Ordering as CmpOrdering, Reverse};
use std::collections::{BinaryHeap, HashMap};
use std::sync::OnceLock;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{OffHeapTerm, Term};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{OwnedTerm, Pid};
use dreamvm_term::{Ref, VmIdentityDomain};
#[cfg(feature = "term-heap-kernel-migration")]
use erly_symbols::Atom;

/// What the process runtime should do when a timer expires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryKind {
    /// Deliver `{timeout, Ref, Msg}` (the `start_timer` shape).
    Wrapped,
    /// Deliver the bare `Msg` directly (the `send_after` shape).
    Bare,
    /// Resume a process whose `receive ... after` deadline elapsed, without
    /// adding a mailbox message.
    ReceiveTimeout,
    /// Resume a native selective receive whose deadline elapsed, without
    /// adding a mailbox message.
    AwaitTimeout,
    /// Wake a scheduler-owned Rust fiber without delivering a mailbox message.
    ///
    /// Fiber sleep, receive-any timeout, and multi-call deadline parks store the
    /// matching timer ref with the parked fiber. On expiry the scheduler
    /// re-checks that fiber's readiness once. A stale entry whose ref is no
    /// longer current is ignored.
    FiberWake,
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_tests {
    use super::*;

    fn timer_wheel() -> TimerWheel {
        TimerWheel::new_in_domain(VmIdentityDomain::new())
    }

    #[test]
    fn selected_message_timer_preserves_deadline_order_and_exact_ref() {
        let mut wheel = timer_wheel();
        let destination = wheel.identity_domain.mint_pid(11, 0).unwrap();
        let first = wheel.reserve_selected_ref();
        wheel.reserve_selected_insertion().unwrap();
        wheel
            .commit_selected(
                first.clone(),
                17,
                SelectedTimerDestination::Pid(destination.clone()),
                OwnedTerm::portable_small(41).unwrap(),
                DeliveryKind::Bare,
            )
            .unwrap();
        let second = wheel.reserve_selected_ref();
        wheel.reserve_selected_insertion().unwrap();
        wheel
            .commit_selected(
                second.clone(),
                17,
                SelectedTimerDestination::Pid(destination),
                OwnedTerm::portable_small(43).unwrap(),
                DeliveryKind::Wrapped,
            )
            .unwrap();

        assert!(wheel.take_next_expired(16).is_none());
        let (_, first_payload, fired_first, first_kind) =
            wheel.take_next_expired(17).unwrap().into_parts();
        assert_eq!(fired_first, first);
        assert_eq!(first_kind, DeliveryKind::Bare);
        assert!(first_payload.is_some());
        let (_, second_payload, fired_second, second_kind) =
            wheel.take_next_expired(17).unwrap().into_parts();
        assert_eq!(fired_second, second);
        assert_eq!(second_kind, DeliveryKind::Wrapped);
        assert!(second_payload.is_some());
    }

    #[test]
    fn selected_cancel_removes_the_owned_timer_before_expiry() {
        let mut wheel = timer_wheel();
        let destination = wheel.identity_domain.mint_pid(13, 0).unwrap();
        let timer_ref = wheel.reserve_selected_ref();
        wheel.reserve_selected_insertion().unwrap();
        wheel
            .commit_selected(
                timer_ref.clone(),
                29,
                SelectedTimerDestination::Pid(destination),
                OwnedTerm::portable_small(47).unwrap(),
                DeliveryKind::Bare,
            )
            .unwrap();

        assert_eq!(wheel.read(&timer_ref, 19), Some(10));
        assert_eq!(wheel.cancel(&timer_ref, 19), Some(10));
        assert_eq!(wheel.read(&timer_ref, 19), None);
        assert!(wheel.take_next_expired(29).is_none());
    }

    #[test]
    fn selected_resident_deadline_carries_no_message_owner() {
        let mut wheel = timer_wheel();
        let resident = wheel.identity_domain.mint_pid(17, 0).unwrap();
        let timer_ref =
            wheel.start_selected_resident_deadline(31, resident.clone(), DeliveryKind::FiberWake);
        let (destination, payload, fired_ref, kind) =
            wheel.take_next_expired(31).unwrap().into_parts();
        assert_eq!(destination, SelectedTimerDestination::Pid(resident));
        assert!(payload.is_none());
        assert_eq!(fired_ref, timer_ref);
        assert_eq!(kind, DeliveryKind::FiberWake);
    }
}

impl DeliveryKind {
    /// Compile-time proof that delivery policy carries no term payload.
    #[doc(hidden)]
    pub fn assert_detached_root_contract(self) {
        match self {
            Self::Wrapped
            | Self::Bare
            | Self::ReceiveTimeout
            | Self::AwaitTimeout
            | Self::FiberWake => {}
        }
    }
}

/// A timer removed from the wheel because its deadline elapsed.
///
/// The destination is left unresolved. For an atom destination, the process
/// runtime performs registered-name lookup when it handles this value, matching
/// BEAM's fire-time lookup behavior.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiredTimer {
    /// Destination supplied when the timer was armed.
    pub dest: Term,
    /// Timer payload.
    pub msg: Term,
    /// Reference used to read or cancel the timer.
    pub timer_ref: Ref,
    /// Delivery behavior selected when the timer was armed.
    pub kind: DeliveryKind,
}

/// Scalar selected destination retained by one scheduler-owned timer.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedTimerDestination {
    /// Exact local process identity.
    Pid(Pid),
    /// Registered process name, resolved only when the timer fires.
    Name(Atom),
}

/// One selected timer removed from the wheel at its deadline.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a fired selected timer must settle or retire"]
pub struct FiredTimer {
    destination: SelectedTimerDestination,
    payload: Option<SelectedTimerPayload>,
    timer_ref: Ref,
    kind: DeliveryKind,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl FiredTimer {
    /// Split one fired timer into its scalar route and optional canonical body.
    #[doc(hidden)]
    pub fn into_parts(
        mut self,
    ) -> (
        SelectedTimerDestination,
        Option<OwnedTerm>,
        Ref,
        DeliveryKind,
    ) {
        (
            self.destination,
            self.payload.take().map(SelectedTimerPayload::into_inner),
            self.timer_ref,
            self.kind,
        )
    }
}

/// Why a caller-supplied timer reference could not be installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerRefError {
    /// The reference was not minted by this timer wheel's VM.
    ForeignIdentity,
}

impl std::fmt::Display for TimerRefError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("timer reference was not minted by this VM")
    }
}

impl std::error::Error for TimerRefError {}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug, Clone)]
struct LiveTimer {
    dest: OffHeapTerm,
    msg: OffHeapTerm,
    deadline: u64,
    kind: DeliveryKind,
    seq: u64,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl LiveTimer {
    /// Compile-time tripwire for timer payload ownership.
    ///
    /// The exhaustive pattern makes a new field fail to compile until it is
    /// classified. The only term-bearing fields use `OffHeapTerm`, so no live
    /// timer can retain a process-arena pointer across a collection.
    fn assert_detached_root_contract(&self) {
        let Self {
            dest,
            msg,
            deadline,
            kind,
            seq,
        } = self;
        let _: &OffHeapTerm = dest;
        let _: &OffHeapTerm = msg;
        let _: &u64 = deadline;
        let _: &DeliveryKind = kind;
        let _: &u64 = seq;
        let _: fn(DeliveryKind) = DeliveryKind::assert_detached_root_contract;
    }
}

/// Contained canonical timer body outside every resident heap.
#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedTimerPayload(Option<OwnedTerm>);

#[cfg(feature = "term-heap-kernel-migration")]
impl std::fmt::Debug for SelectedTimerPayload {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedTimerPayload")
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedTimerPayload {
    fn new(source: OwnedTerm) -> Self {
        Self(Some(source))
    }

    fn into_inner(mut self) -> OwnedTerm {
        self.0
            .take()
            .expect("a selected timer payload remains installed")
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for SelectedTimerPayload {
    fn drop(&mut self) {
        if let Err(replacement) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.0.take())))
        {
            std::mem::forget(replacement);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
struct LiveTimer {
    destination: SelectedTimerDestination,
    payload: Option<SelectedTimerPayload>,
    deadline: u64,
    kind: DeliveryKind,
    seq: u64,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl LiveTimer {
    fn assert_detached_root_contract(&self) {
        let Self {
            destination,
            payload,
            deadline,
            kind,
            seq,
        } = self;
        let _: &SelectedTimerDestination = destination;
        let _: &Option<SelectedTimerPayload> = payload;
        let _: &u64 = deadline;
        let _: &DeliveryKind = kind;
        let _: &u64 = seq;
        let _: fn(DeliveryKind) = DeliveryKind::assert_detached_root_contract;
    }
}

/// Owner-minted proof that a timer wheel has no process-heap roots.
///
/// There is intentionally no public constructor or `Default` implementation.
/// [`TimerWheel::gc_root_authority`] can mint the token only after linking the
/// wheel and live-entry exhaustive ownership tripwires.
#[doc(hidden)]
pub struct TimerRootAuthority {
    _private: (),
}

impl TimerRootAuthority {
    /// Retain the owner-minted proof through the root-inventory boundary.
    #[doc(hidden)]
    pub fn retain(&self) {}
}

/// A heap slot ordered by deadline and insertion sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeapSlot {
    deadline: u64,
    seq: u64,
    timer_ref: Ref,
}

impl HeapSlot {
    /// Compile-time proof that deadline ordering retains identity only.
    fn assert_detached_root_contract(&self) {
        let Self {
            deadline,
            seq,
            timer_ref,
        } = self;
        let _: &u64 = deadline;
        let _: &u64 = seq;
        let _: &Ref = timer_ref;
    }
}

impl Ord for HeapSlot {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        (self.deadline, self.seq).cmp(&(other.deadline, other.seq))
    }
}

impl PartialOrd for HeapSlot {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

/// A deadline-ordered set of one-shot timers.
///
/// A binary min-heap provides deadline order and a hash map provides constant-
/// time lookup by reference. Cancellation removes the map entry immediately;
/// the corresponding heap slot is discarded lazily when it reaches the root, or
/// sooner if the wheel rebuilds the heap because tombstones have come to
/// outnumber the live timers. Equal-deadline timers fire in insertion order.
///
/// The wheel is a sans-I/O data structure. It does not validate destinations,
/// read the clock, deliver messages, or wake processes. DREAM normally keeps
/// one wheel in each scheduler's ProcessState.
#[derive(Debug)]
pub struct TimerWheel {
    /// Min-heap of `(deadline, seq, ref)`, soonest deadline on top.
    heap: BinaryHeap<Reverse<HeapSlot>>,
    /// Live timers keyed by ref. Absence from this map means cancelled/fired.
    entries: HashMap<Ref, LiveTimer>,
    /// Monotone insertion counter; FIFO tiebreak among equal deadlines.
    seq: u64,
    /// VM authority that mints every fresh Internal timer reference.
    identity_domain: VmIdentityDomain,
    /// `0`-based home index stamped into freshly minted timer references.
    arming_home: Option<u16>,
}

/// Heap size below which [`TimerWheel::compact_stale_slots`] never rebuilds.
///
/// A small wheel cannot hold enough tombstones to matter, and the floor keeps
/// an arm/cancel pair on a nearly empty wheel from rebuilding on every call.
const COMPACTION_FLOOR: usize = 64;

/// Returns the scheduler that armed a timer reference.
///
/// OTP stores a one-based scheduler/thread number in the low 16 bits of the
/// second id word. Zero means no routing stamp, as used by a single-scheduler
/// VM. Other DREAM reference sources currently use zero and therefore return
/// `None`.
pub fn arming_home_of_ref(r: &Ref) -> Option<usize> {
    const THREAD_ID_MASK: u32 = (1 << 16) - 1;

    match r.ids().get(1).copied().map(|word| word & THREAD_ID_MASK) {
        Some(thread_id) if thread_id != 0 => Some((thread_id - 1) as usize),
        _ => None,
    }
}

impl TimerWheel {
    /// Prove that this wheel contributes no process-heap roots.
    ///
    /// This performs no entry traversal. The function-item reference keeps the
    /// exhaustive `LiveTimer` proof on the compile path, while the exhaustive
    /// wheel pattern makes a newly retained field require classification.
    #[doc(hidden)]
    pub fn gc_root_authority(&self) -> TimerRootAuthority {
        let Self {
            heap,
            entries,
            seq,
            identity_domain,
            arming_home,
        } = self;
        let _: &BinaryHeap<Reverse<HeapSlot>> = heap;
        let _: &HashMap<Ref, LiveTimer> = entries;
        let _: &u64 = seq;
        let _: &VmIdentityDomain = identity_domain;
        let _: &Option<u16> = arming_home;
        let _: fn(&HeapSlot) = HeapSlot::assert_detached_root_contract;
        let _: fn(&LiveTimer) = LiveTimer::assert_detached_root_contract;
        TimerRootAuthority { _private: () }
    }

    /// Create an empty wheel inside an established VM identity domain.
    #[doc(hidden)]
    pub fn new_in_domain(identity_domain: VmIdentityDomain) -> Self {
        Self {
            heap: BinaryHeap::new(),
            entries: HashMap::new(),
            seq: 0,
            identity_domain,
            arming_home: None,
        }
    }

    /// Set the scheduler encoded in newly minted timer references.
    ///
    /// A single-scheduler VM leaves this unset. Existing references and timers
    /// are unchanged.
    ///
    /// # Panics
    ///
    /// Panics if `home + 1` cannot be represented in OTP's 16-bit reference
    /// thread-id field.
    pub fn set_arming_home(&mut self, home: usize) {
        let home = u16::try_from(home)
            .ok()
            .filter(|home| *home < u16::MAX)
            .expect("scheduler home must fit in a one-based u16 reference field");
        self.arming_home = Some(home);
    }

    /// The `0`-based home index stamped onto newly-minted timer refs, or `None`
    /// at N=1.
    pub fn arming_home(&self) -> Option<usize> {
        self.arming_home.map(|home| home as usize)
    }

    /// Number of live (not-yet-fired, not-cancelled) timers.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if there are no live timers.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns `true` if the heap has any slots left to poll.
    ///
    /// This includes live timers and cancelled-timer tombstones that have not
    /// surfaced at the heap root yet. Scheduler polling uses this predicate so
    /// an entirely empty wheel can skip the clock read while a wheel with lazy
    /// tombstones still gets its normal expiry sweep.
    pub fn has_scheduled_slots(&self) -> bool {
        !self.heap.is_empty()
    }

    /// Deadline of the earliest heap slot, including unswept stale slots.
    ///
    /// Unlike [`TimerWheel::next_deadline`], this immutable `O(1)` peek does not
    /// remove cancelled or superseded slots. It is therefore conservative: a
    /// due stale slot may prompt one unnecessary expiry sweep, but it cannot
    /// cause a cancelled timer to fire.
    pub fn peek_earliest_deadline(&self) -> Option<u64> {
        self.heap.peek().map(|Reverse(slot)| slot.deadline)
    }

    /// Register a one-shot timer firing `delay_ms` after `now`.
    ///
    /// Returns the freshly-minted [`Ref`] that identifies the timer for
    /// later cancel / read. `kind` controls the message shape on expiry:
    /// [`DeliveryKind::Wrapped`] delivers `{timeout, Ref, Msg}` (`start_timer`
    /// shape); [`DeliveryKind::Bare`] delivers the raw `Msg` (`send_after`
    /// shape). A zero delay is due on the next [`TimerWheel::expire`] call.
    /// If `now + delay_ms` exceeds `u64`, the deadline is clamped to `u64::MAX`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn start(
        &mut self,
        now: u64,
        delay_ms: u64,
        dest: OffHeapTerm,
        msg: OffHeapTerm,
        kind: DeliveryKind,
    ) -> Ref {
        let deadline = now.saturating_add(delay_ms);
        self.start_abs(deadline, dest, msg, kind)
    }

    /// Register a one-shot timer with an absolute monotonic deadline.
    ///
    /// Backs `start_timer/4` and `send_after/4` with `{abs, true}`: the caller
    /// supplies the absolute deadline directly. A deadline already in the past
    /// fires on the next [`TimerWheel::expire`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn start_abs(
        &mut self,
        deadline: u64,
        dest: OffHeapTerm,
        msg: OffHeapTerm,
        kind: DeliveryKind,
    ) -> Ref {
        let r = self.fresh_timer_ref();
        self.start_abs_with_ref(r.clone(), deadline, dest, msg, kind);
        r
    }

    /// Register a one-shot timer at `now + delay_ms` keyed by a **caller-supplied**
    /// [`Ref`], rather than a freshly-minted one.
    ///
    /// Rust processes and fibers use this when they must retain the reference
    /// before the owning scheduler applies the arm request. A later registration
    /// with the same reference replaces the earlier one. Stale heap slots from
    /// the earlier registration cannot fire or remove the replacement.
    ///
    /// If `now + delay_ms` exceeds `u64`, the deadline is clamped to `u64::MAX`.
    ///
    /// # Errors
    ///
    /// Returns [`TimerRefError::ForeignIdentity`] if `r` does not resolve to
    /// this wheel's identity domain (`r.local_parts` returns `None`) -- a
    /// reference minted by another node or a stale incarnation of this one
    /// cannot key a local timer entry.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn start_with_ref(
        &mut self,
        r: Ref,
        now: u64,
        delay_ms: u64,
        dest: OffHeapTerm,
        msg: OffHeapTerm,
        kind: DeliveryKind,
    ) -> Result<(), TimerRefError> {
        if r.local_parts(&self.identity_domain).is_none() {
            return Err(TimerRefError::ForeignIdentity);
        }
        let deadline = now.saturating_add(delay_ms);
        self.start_abs_with_ref(r, deadline, dest, msg, kind);
        Ok(())
    }

    /// Insert a timer entry keyed by `r` with an absolute deadline -- the shared
    /// body of [`start_abs`](Self::start_abs) (fresh ref) and
    /// [`start_with_ref`](Self::start_with_ref) (caller-supplied ref).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn start_abs_with_ref(
        &mut self,
        r: Ref,
        deadline: u64,
        dest: OffHeapTerm,
        msg: OffHeapTerm,
        kind: DeliveryKind,
    ) {
        let seq = self.seq;
        self.seq = self
            .seq
            .checked_add(1)
            .expect("timer insertion sequence exhausted");
        self.entries.insert(
            r.clone(),
            LiveTimer {
                dest,
                msg,
                deadline,
                kind,
                seq,
            },
        );
        self.heap.push(Reverse(HeapSlot {
            deadline,
            seq,
            timer_ref: r,
        }));
        // A replacement registration supersedes the earlier slot, which stays on
        // the heap until its own deadline surfaces.
        self.compact_stale_slots();
    }

    /// Mint one selected timer reference before its payload build starts.
    ///
    /// Minting does not install a live wheel entry. A rejected payload build
    /// may abandon the unique identity without leaving a readable timer.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn reserve_selected_ref(&self) -> Ref {
        self.fresh_timer_ref()
    }

    /// Reserve the host collections needed by one selected timer insertion.
    ///
    /// The scheduler calls this immediately before the final destination build
    /// and performs no intervening timer operation. A successful reservation
    /// therefore makes [`Self::commit_selected`] allocation-free.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn reserve_selected_insertion(&mut self) -> Result<(), ()> {
        if self.seq == u64::MAX {
            return Err(());
        }
        self.entries.try_reserve(1).map_err(|_| ())?;
        self.heap.try_reserve(1).map_err(|_| ())?;
        Ok(())
    }

    /// Install one fully built selected message timer without allocation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_selected(
        &mut self,
        timer_ref: Ref,
        deadline: u64,
        destination: SelectedTimerDestination,
        payload: OwnedTerm,
        kind: DeliveryKind,
    ) -> Result<(), (Ref, SelectedTimerDestination, OwnedTerm)> {
        if timer_ref.local_parts(&self.identity_domain).is_none()
            || !matches!(kind, DeliveryKind::Wrapped | DeliveryKind::Bare)
            || self.entries.capacity() == self.entries.len()
            || self.heap.capacity() == self.heap.len()
            || self.seq == u64::MAX
        {
            return Err((timer_ref, destination, payload));
        }
        let seq = self.seq;
        self.seq += 1;
        self.entries.insert(
            timer_ref.clone(),
            LiveTimer {
                destination,
                payload: Some(SelectedTimerPayload::new(payload)),
                deadline,
                kind,
                seq,
            },
        );
        self.heap.push(Reverse(HeapSlot {
            deadline,
            seq,
            timer_ref,
        }));
        Ok(())
    }

    /// Install one already-minted payload-free resident deadline after the
    /// scheduler reserved its exact wheel storage.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn commit_selected_resident_deadline(
        &mut self,
        timer_ref: Ref,
        deadline: u64,
        resident: Pid,
        kind: DeliveryKind,
    ) -> Result<(), (Ref, Pid)> {
        if timer_ref.local_parts(&self.identity_domain).is_none()
            || !matches!(
                kind,
                DeliveryKind::ReceiveTimeout | DeliveryKind::AwaitTimeout | DeliveryKind::FiberWake
            )
            || self.entries.capacity() == self.entries.len()
            || self.heap.capacity() == self.heap.len()
            || self.seq == u64::MAX
        {
            return Err((timer_ref, resident));
        }
        let seq = self.seq;
        self.seq += 1;
        self.entries.insert(
            timer_ref.clone(),
            LiveTimer {
                destination: SelectedTimerDestination::Pid(resident),
                payload: None,
                deadline,
                kind,
                seq,
            },
        );
        self.heap.push(Reverse(HeapSlot {
            deadline,
            seq,
            timer_ref,
        }));
        Ok(())
    }

    /// Arm one payload-free resident deadline in selected storage.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn start_selected_resident_deadline(
        &mut self,
        deadline: u64,
        resident: Pid,
        kind: DeliveryKind,
    ) -> Ref {
        assert!(matches!(
            kind,
            DeliveryKind::ReceiveTimeout | DeliveryKind::AwaitTimeout | DeliveryKind::FiberWake
        ));
        let timer_ref = self.fresh_timer_ref();
        self.entries
            .try_reserve(1)
            .expect("resident timer entry capacity");
        self.heap
            .try_reserve(1)
            .expect("resident timer deadline capacity");
        let seq = self.seq;
        self.seq = self
            .seq
            .checked_add(1)
            .expect("timer insertion sequence exhausted");
        self.entries.insert(
            timer_ref.clone(),
            LiveTimer {
                destination: SelectedTimerDestination::Pid(resident),
                payload: None,
                deadline,
                kind,
                seq,
            },
        );
        self.heap.push(Reverse(HeapSlot {
            deadline,
            seq,
            timer_ref: timer_ref.clone(),
        }));
        timer_ref
    }

    /// Remaining milliseconds until the timer fires, or `None` if the ref is
    /// not a live timer (already fired / cancelled / never existed).
    ///
    /// Non-destructive: backs `read_timer`. Saturates at 0 for a past-due
    /// timer that has not yet been swept by [`TimerWheel::expire`].
    pub fn read(&self, r: &Ref, now: u64) -> Option<u64> {
        r.local_parts(&self.identity_domain)?;
        self.entries
            .get(r)
            .map(|live| live.deadline.saturating_sub(now))
    }

    /// Cancel a timer, returning the remaining milliseconds it had left, or
    /// `None` if the ref is not a live timer.
    ///
    /// The heap slot is removed lazily when it reaches the root, so a
    /// cancellation whose deadline is far away leaves a tombstone behind.
    /// `compact_stale_slots` bounds how many can accumulate.
    pub fn cancel(&mut self, r: &Ref, now: u64) -> Option<u64> {
        r.local_parts(&self.identity_domain)?;
        let left = self
            .entries
            .remove(r)
            .map(|live| live.deadline.saturating_sub(now))?;
        self.compact_stale_slots();
        Some(left)
    }

    /// Rebuild the heap from the live entries when tombstones outnumber them.
    ///
    /// Lazy deletion only reclaims a cancelled or superseded slot once its own
    /// deadline reaches the heap root, so a workload that repeatedly arms and
    /// cancels a far-future timer -- a `gen_server:call` deadline that the
    /// reply beats, the canonical case -- grows the heap without bound while
    /// the live set stays small. Every heap operation then pays
    /// `O(log n_total)` instead of `O(log n_live)`, and the tombstones hold
    /// their `Ref` allocations alive.
    ///
    /// Rebuilding costs `O(n_live)` and only runs once the heap has at least
    /// [`COMPACTION_FLOOR`] slots AND at least twice as many slots as live
    /// timers, so each rebuild follows at least `n_live` tombstone-creating
    /// operations: the amortized cost per cancel or supersede stays `O(1)` and
    /// the heap stays within a constant factor of the live set.
    ///
    /// OTP has no equivalent because it does not use lazy deletion: `access_btm`
    /// unlinks a cancelled timer from its service tree immediately
    /// (`erl_hl_timer.c`, `hlt_delete_timer` / `cancel_tw_timer`).
    fn compact_stale_slots(&mut self) {
        if self.heap.len() < COMPACTION_FLOOR || self.heap.len() < self.entries.len() * 2 {
            return;
        }
        self.heap = self
            .entries
            .iter()
            .map(|(timer_ref, live)| {
                Reverse(HeapSlot {
                    deadline: live.deadline,
                    seq: live.seq,
                    timer_ref: timer_ref.clone(),
                })
            })
            .collect();
    }

    /// Drain every timer whose deadline is `<= now`, in deadline order.
    ///
    /// Cancelled and superseded heap slots are discarded. Destination lookup,
    /// message shaping, delivery, and process wakeup remain the caller's job.
    ///
    /// # Panics
    ///
    /// Both `expect`s below encode internal invariants, not conditions
    /// reachable through public-API misuse: `self.heap.pop()` always
    /// succeeds because it immediately follows a successful `self.heap.peek()`
    /// with no intervening mutation, and `self.entries.remove(&slot.timer_ref)`
    /// always succeeds because the preceding `is_current` check just
    /// confirmed that key is present, on a `&mut self` method nothing else
    /// can run in between.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn expire(&mut self, now: u64) -> Vec<FiredTimer> {
        let mut fired = Vec::new();
        while let Some(Reverse(slot)) = self.heap.peek() {
            if slot.deadline > now {
                break;
            }
            let Reverse(slot) = self.heap.pop().expect("peek succeeded");
            let is_current = self
                .entries
                .get(&slot.timer_ref)
                .is_some_and(|live| live.seq == slot.seq);
            if !is_current {
                continue;
            }
            let live = self
                .entries
                .remove(&slot.timer_ref)
                .expect("current heap slot has a live timer");
            fired.push(FiredTimer {
                dest: live.dest.into_term(),
                msg: live.msg.into_term(),
                timer_ref: slot.timer_ref,
                kind: live.kind,
            });
        }
        fired
    }

    /// Remove the next due selected timer without overtaking its successor.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn take_next_expired(&mut self, now: u64) -> Option<FiredTimer> {
        loop {
            let Reverse(slot) = self.heap.peek()?;
            if slot.deadline > now {
                return None;
            }
            let Reverse(slot) = self.heap.pop().expect("peek succeeded");
            let is_current = self
                .entries
                .get(&slot.timer_ref)
                .is_some_and(|live| live.seq == slot.seq);
            if !is_current {
                continue;
            }
            let mut live = self
                .entries
                .remove(&slot.timer_ref)
                .expect("current heap slot has a live timer");
            return Some(FiredTimer {
                destination: live.destination,
                payload: live.payload.take(),
                timer_ref: slot.timer_ref,
                kind: live.kind,
            });
        }
    }

    /// Monotonic-ms deadline of the soonest live timer.
    ///
    /// Leading cancelled or superseded slots are removed before returning.
    pub fn next_deadline(&mut self) -> Option<u64> {
        while let Some(Reverse(slot)) = self.heap.peek() {
            let is_current = self
                .entries
                .get(&slot.timer_ref)
                .is_some_and(|live| live.seq == slot.seq);
            if is_current {
                return Some(slot.deadline);
            }
            let _ = self.heap.pop();
        }
        None
    }

    /// Mint a fresh timer ref using the wheel's configured node and scheduler.
    fn fresh_timer_ref(&self) -> Ref {
        let counter = dreamvm_term::next_ref_counter();
        let thread_id = self.arming_home.map(|home| home + 1).unwrap_or(0);
        let words = dreamvm_term::ref_counter_words_with_thread_id(counter, thread_id);
        self.identity_domain
            .mint_ref(words)
            .expect("fresh_timer_ref: VM-owned reference words satisfy OTP bounds")
    }
}

/// The wheel may be moved to its owning scheduler and shared immutably. Mutation
/// still requires exclusive access through `&mut TimerWheel`.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TimerWheel>();
};

/// Shared epoch for millisecond deadlines and `erlang:monotonic_time`.
fn mono_epoch() -> std::time::Instant {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    *EPOCH.get_or_init(std::time::Instant::now)
}

/// Milliseconds elapsed since DREAM's process-wide monotonic epoch, or the
/// virtual monotonic time when a [`VirtualClock`] is installed and enabled on
/// this thread.
///
/// The timer BIFs and scheduler share this clock. The wheel itself remains
/// clock-independent and accepts explicit timestamps.
pub fn now_ms() -> u64 {
    if let Some(mono_ns) = virtual_mono_ns() {
        // DREAM's monotonic epoch begins at zero. Virtual-clock controls only
        // move forward, but clamp defensively rather than turning an invalid
        // negative value into `u64::MAX` and expiring every live timer.
        return u64::try_from(mono_ns.max(0) / 1_000_000).unwrap_or(u64::MAX);
    }
    u64::try_from(mono_epoch().elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Nanoseconds elapsed since the same monotonic epoch as [`now_ms`], or the
/// virtual monotonic time when a [`VirtualClock`] is installed and enabled on
/// this thread.
///
/// Values saturate at `i64::MAX` instead of wrapping if the process remains up
/// longer than the representable range.
pub fn now_ns() -> i64 {
    if let Some(mono_ns) = virtual_mono_ns() {
        return mono_ns;
    }
    elapsed_ns_i64(mono_epoch().elapsed())
}

fn elapsed_ns_i64(elapsed: std::time::Duration) -> i64 {
    i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX)
}

/// The real monotonic epoch nanoseconds, ignoring any installed virtual clock.
///
/// Used to capture a stable `system_time - monotonic` offset that must not shift
/// when a test VM freezes time: the wall-clock BIFs report `virtual monotonic +
/// this offset`, so the offset itself is always a real-clock anchor.
#[must_use]
pub fn real_now_ns() -> i64 {
    elapsed_ns_i64(mono_epoch().elapsed())
}

// ---------------------------------------------------------------------------
// Virtual clock (testing-experience pillar 3)
// ---------------------------------------------------------------------------

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

/// A per-VM injectable monotonic time source for test-capability VMs.
///
/// The monotonic value is the single source of truth: `erlang:monotonic_time`,
/// timer arming, and timer firing all read it through [`now_ns`] / [`now_ms`],
/// and the wall-clock BIFs derive `system_time = monotonic + time_offset` from
/// it. Production VMs never construct one, so [`now_ns`] / [`now_ms`] keep their
/// `Instant`-epoch path behind a single thread-local check.
///
/// All fields are atomics so [`freeze`](Self::freeze) / [`advance`](Self::advance)
/// can run from a control thread while schedulers read on their own threads; the
/// read happens at slot boundaries where VM state is coherent.
#[derive(Debug)]
pub struct VirtualClock {
    enabled: AtomicBool,
    mono_ns: AtomicI64,
    /// Timeout-compression mode. When set (and the clock enabled), an idle
    /// scheduler jumps virtual now straight to the next timer deadline instead
    /// of parking, so a retry loop's sleeps collapse to milliseconds with no
    /// explicit `advance`. Off by default; a production VM never sets it.
    compression: AtomicBool,
}

impl Default for VirtualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualClock {
    /// A disabled virtual clock. Until [`freeze`](Self::freeze), reads fall
    /// through to the real monotonic epoch.
    #[must_use]
    pub fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            mono_ns: AtomicI64::new(0),
            compression: AtomicBool::new(false),
        }
    }

    /// Whether this clock is currently overriding real time.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// The current virtual monotonic nanoseconds (meaningful only while
    /// enabled).
    #[must_use]
    pub fn mono_ns(&self) -> i64 {
        self.mono_ns.load(Ordering::Acquire)
    }

    /// Freeze time at the current real monotonic instant. Subsequent reads
    /// return this value until [`advance`](Self::advance) moves it or
    /// [`unfreeze`](Self::unfreeze) restores real time.
    pub fn freeze(&self) {
        // Read the real epoch (never the virtual value) so freezing pins the
        // clock to wall-time-now regardless of prior state.
        let now = elapsed_ns_i64(mono_epoch().elapsed());
        self.mono_ns.store(now, Ordering::Release);
        self.enabled.store(true, Ordering::Release);
    }

    /// Advance virtual time by `delta_ns`. Enables the clock if it was not
    /// already frozen, pinning the base at the current real instant first so a
    /// bare `advance` behaves as freeze-then-advance. Virtual time never
    /// rewinds and saturates at [`i64::MAX`] instead of wrapping.
    pub fn advance(&self, delta_ns: u64) {
        if !self.is_enabled() {
            self.freeze();
        }
        let delta_ns = i64::try_from(delta_ns).unwrap_or(i64::MAX);
        let _ = self
            .mono_ns
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                Some(current.saturating_add(delta_ns))
            });
    }

    /// Restore real time: subsequent reads fall through to the monotonic epoch.
    /// Also leaves compression mode.
    pub fn unfreeze(&self) {
        self.compression.store(false, Ordering::Release);
        self.enabled.store(false, Ordering::Release);
    }

    /// Whether timeout-compression mode is engaged.
    #[must_use]
    pub fn is_compression_enabled(&self) -> bool {
        self.compression.load(Ordering::Acquire)
    }

    /// Enable or disable timeout-compression mode. Compression is only
    /// meaningful while the clock is enabled ([`freeze`](Self::freeze)); the
    /// test-side verb freezes first.
    pub fn set_compression(&self, on: bool) {
        self.compression.store(on, Ordering::Release);
    }

    /// Jump virtual monotonic time forward to `target_ms` (absolute monotonic
    /// milliseconds) if it lies ahead of the current value. Returns whether the
    /// clock moved. Monotonic: it never rewinds, so a concurrent
    /// [`advance`](Self::advance) cannot be undone.
    ///
    /// This is the timeout-compression primitive: the scheduler calls it to
    /// skip idle virtual time straight to the next timer deadline.
    pub fn advance_to_mono_ms(&self, target_ms: u64) -> bool {
        let target_ns = i64::try_from(target_ms)
            .unwrap_or(i64::MAX)
            .saturating_mul(1_000_000);
        let prev = self.mono_ns.fetch_max(target_ns, Ordering::AcqRel);
        target_ns > prev
    }
}

thread_local! {
    /// The virtual clock the scheduler installed for the VM running on this
    /// thread this slot, if that VM is a test-capability VM. `None` on every
    /// production thread, which is why the production time path pays only one
    /// thread-local read.
    static VIRTUAL_CLOCK: std::cell::RefCell<Option<Arc<VirtualClock>>> =
        const { std::cell::RefCell::new(None) };
}

/// Install `clock` as this thread's virtual clock. A test VM's scheduler
/// installs a clock before running each slice; a production VM does not.
pub fn set_virtual_clock(clock: Arc<VirtualClock>) {
    VIRTUAL_CLOCK.with(|slot| *slot.borrow_mut() = Some(clock));
}

/// Clear this thread's virtual clock.
pub fn clear_virtual_clock() {
    VIRTUAL_CLOCK.with(|slot| *slot.borrow_mut() = None);
}

/// The current virtual monotonic ns, or `None` when no enabled virtual clock is
/// installed on this thread (the production fast path).
fn virtual_mono_ns() -> Option<i64> {
    VIRTUAL_CLOCK.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|clock| clock.is_enabled())
            .map(|clock| clock.mono_ns())
    })
}

/// Whether an enabled virtual clock is installed on this thread. The wall-clock
/// BIFs consult this to decide between `monotonic + time_offset` and the real
/// OS wall clock.
#[must_use]
pub fn virtual_clock_enabled() -> bool {
    VIRTUAL_CLOCK.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|clock| clock.is_enabled())
    })
}

#[cfg(test)]
mod virtual_clock_tests {
    use std::sync::Arc;

    use super::{
        VirtualClock, clear_virtual_clock, now_ms, now_ns, set_virtual_clock, virtual_clock_enabled,
    };

    /// Each test runs on its own harness thread, but clear defensively so an
    /// installed clock never leaks into another test sharing the thread.
    struct Installed;
    impl Drop for Installed {
        fn drop(&mut self) {
            clear_virtual_clock();
        }
    }

    #[test]
    fn no_installed_clock_reads_real_time() {
        let _guard = Installed;
        assert!(!virtual_clock_enabled());
        // Two reads of the real monotonic clock are non-decreasing.
        let a = now_ns();
        let b = now_ns();
        assert!(b >= a);
    }

    #[test]
    fn a_disabled_installed_clock_still_reads_real_time() {
        let _guard = Installed;
        set_virtual_clock(Arc::new(VirtualClock::new()));
        assert!(!virtual_clock_enabled());
        let a = now_ns();
        let b = now_ns();
        assert!(b >= a);
    }

    #[test]
    fn freeze_pins_monotonic_time() {
        let _guard = Installed;
        let clock = Arc::new(VirtualClock::new());
        set_virtual_clock(Arc::clone(&clock));
        clock.freeze();
        assert!(virtual_clock_enabled());
        let frozen = now_ns();
        // Repeated reads return the same frozen value.
        assert_eq!(now_ns(), frozen);
        assert_eq!(now_ns(), frozen);
        assert_eq!(now_ms(), u64::try_from(frozen / 1_000_000).unwrap());
    }

    #[test]
    fn advance_moves_monotonic_time_by_exactly_the_delta() {
        let _guard = Installed;
        let clock = Arc::new(VirtualClock::new());
        set_virtual_clock(Arc::clone(&clock));
        clock.freeze();
        let base = now_ns();
        clock.advance(5_000_000_000); // 5 s
        assert_eq!(now_ns(), base + 5_000_000_000);
        assert_eq!(
            now_ms(),
            u64::try_from((base + 5_000_000_000) / 1_000_000).unwrap()
        );
    }

    #[test]
    fn advance_without_freeze_behaves_as_freeze_then_advance() {
        let _guard = Installed;
        let clock = Arc::new(VirtualClock::new());
        set_virtual_clock(Arc::clone(&clock));
        clock.advance(1_000_000_000);
        assert!(virtual_clock_enabled());
        // Time is now frozen at (real base + 1s); it does not keep ticking.
        let pinned = now_ns();
        assert_eq!(now_ns(), pinned);
    }

    #[test]
    fn advance_saturates_instead_of_wrapping_negative() {
        let _guard = Installed;
        let clock = Arc::new(VirtualClock::new());
        set_virtual_clock(Arc::clone(&clock));
        clock.advance(u64::MAX);
        assert_eq!(now_ns(), i64::MAX);
        assert_eq!(now_ms(), (i64::MAX / 1_000_000) as u64);
    }

    #[test]
    fn unfreeze_restores_real_time() {
        let _guard = Installed;
        let clock = Arc::new(VirtualClock::new());
        set_virtual_clock(Arc::clone(&clock));
        clock.freeze();
        clock.advance(1_000_000_000);
        clock.unfreeze();
        assert!(!virtual_clock_enabled());
        let a = now_ns();
        let b = now_ns();
        assert!(b >= a);
    }

    #[test]
    fn advance_to_mono_ms_jumps_forward_and_reports_movement() {
        let _guard = Installed;
        let clock = Arc::new(VirtualClock::new());
        set_virtual_clock(Arc::clone(&clock));
        clock.freeze();
        let base_ms = now_ms();
        let target_ms = base_ms + 30_000;

        // A forward jump moves the clock and reports that it did.
        assert!(clock.advance_to_mono_ms(target_ms));
        assert_eq!(now_ms(), target_ms);

        // A target at or behind the current value is a no-op that never rewinds.
        assert!(!clock.advance_to_mono_ms(target_ms));
        assert!(!clock.advance_to_mono_ms(base_ms));
        assert_eq!(now_ms(), target_ms);
    }

    #[test]
    fn compression_flag_toggles_and_unfreeze_clears_it() {
        let clock = VirtualClock::new();
        assert!(!clock.is_compression_enabled());
        clock.freeze();
        clock.set_compression(true);
        assert!(clock.is_compression_enabled());
        // Leaving the freeze also leaves compression.
        clock.unfreeze();
        assert!(!clock.is_compression_enabled());
        assert!(!clock.is_enabled());
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_term::{Pid, ReprView};
    use erly_symbols::{Atom, Pid as ErlPid};

    fn timer_wheel() -> TimerWheel {
        TimerWheel::new_in_domain(VmIdentityDomain::new())
    }

    /// A pid destination `Term` for tests.
    fn pid(id: u32) -> Term {
        Term::pid(Pid::external(ErlPid::new(
            Atom::known("nonode@nohost"),
            id,
            0,
            0,
        )))
    }

    fn int_msg(n: i64) -> Term {
        Term::int(n)
    }

    /// Convenience: start a wrapped (start_timer-style) timer. Detaches the
    /// dest/msg off-heap the way the BIF call site does.
    fn start_wrapped(w: &mut TimerWheel, now: u64, delay: u64, dest: Term, msg: Term) -> Ref {
        w.start(
            now,
            delay,
            OffHeapTerm::detach(&dest),
            OffHeapTerm::detach(&msg),
            DeliveryKind::Wrapped,
        )
    }

    /// Convenience: start a bare (send_after-style) timer.
    fn start_bare(w: &mut TimerWheel, now: u64, delay: u64, dest: Term, msg: Term) -> Ref {
        w.start(
            now,
            delay,
            OffHeapTerm::detach(&dest),
            OffHeapTerm::detach(&msg),
            DeliveryKind::Bare,
        )
    }

    #[test]
    fn repeated_arm_and_cancel_does_not_grow_the_heap_without_bound() {
        // The `gen_server:call` shape: arm a far-future deadline, have the reply
        // beat it, cancel, repeat. Lazy deletion alone never reclaims any of
        // these slots because none of their deadlines reaches the heap root, so
        // without compaction the heap grows one slot per iteration forever.
        let mut w = timer_wheel();
        // One long-lived timer so the live set is never empty.
        let keep = start_wrapped(&mut w, 0, 1_000_000, pid(1), int_msg(1));
        for _ in 0..10_000 {
            let r = start_wrapped(&mut w, 0, 5_000, pid(2), int_msg(2));
            assert_eq!(w.cancel(&r, 0), Some(5_000));
        }
        assert_eq!(w.len(), 1, "only the long-lived timer stays live");
        assert!(
            w.heap.len() <= COMPACTION_FLOOR,
            "heap retained {} tombstones for 1 live timer",
            w.heap.len()
        );
        // Compaction preserves the survivor exactly: same remaining time, same
        // deadline ordering, and it still fires.
        assert_eq!(w.read(&keep, 0), Some(1_000_000));
        assert_eq!(w.next_deadline(), Some(1_000_000));
        let fired = w.expire(1_000_000);
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].timer_ref, keep);
    }

    #[test]
    fn compaction_preserves_deadline_and_insertion_order() {
        // Rebuilding the heap must not disturb the `(deadline, seq)` ordering:
        // interleave survivors with cancelled slots until compaction has run,
        // then check the survivors still fire soonest-first and FIFO within a
        // shared deadline.
        let mut w = timer_wheel();
        let mut survivors = Vec::new();
        for i in 0..40u64 {
            // Two survivors share deadline 500 to pin the insertion-order tiebreak.
            let deadline = if i < 2 { 500 } else { 1_000 + i };
            survivors.push(start_wrapped(
                &mut w,
                0,
                deadline,
                pid(1),
                int_msg(i as i64),
            ));
            let doomed = start_wrapped(&mut w, 0, 900_000, pid(2), int_msg(-1));
            w.cancel(&doomed, 0);
        }
        assert!(
            w.heap.len() < 80,
            "compaction should have run, heap is {}",
            w.heap.len()
        );
        let fired: Vec<Ref> = w
            .expire(u64::MAX)
            .into_iter()
            .map(|f| f.timer_ref)
            .collect();
        assert_eq!(fired, survivors, "deadline then insertion order preserved");
    }

    #[test]
    fn superseding_a_ref_reclaims_the_replaced_slot() {
        // `start_with_ref` replacing an existing registration is the other
        // tombstone source; it must compact on the same rule.
        let mut w = timer_wheel();
        let r = start_bare(&mut w, 0, 900_000, pid(1), int_msg(0));
        for _ in 0..10_000 {
            w.start_with_ref(
                r.clone(),
                0,
                900_000,
                OffHeapTerm::detach(&pid(1)),
                OffHeapTerm::detach(&int_msg(7)),
                DeliveryKind::Bare,
            )
            .expect("VM-owned ref");
        }
        assert_eq!(w.len(), 1);
        assert!(
            w.heap.len() <= COMPACTION_FLOOR,
            "heap retained {} superseded slots",
            w.heap.len()
        );
        // The surviving registration is the LAST one written, not an earlier slot.
        assert_eq!(w.read(&r, 0), Some(900_000));
        let fired = w.expire(900_000);
        assert_eq!(fired.len(), 1, "a superseded slot must not fire twice");
    }

    #[test]
    fn arming_home_round_trips_through_the_minted_ref() {
        // Default (N=1) wheel: no home stamp -> the word-one thread field is 0 and
        // `arming_home_of_ref` reads "no home" (byte-identical mint shape).
        let mut w = timer_wheel();
        assert_eq!(w.arming_home(), None);
        let r0 = start_wrapped(&mut w, 0, 100, pid(1), int_msg(9));
        assert_eq!(
            r0.ids().get(1).copied().map(|word| word & 0xffff),
            Some(0),
            "N=1 mint stamps thread id 0"
        );
        assert_eq!(arming_home_of_ref(&r0), None);

        // N>1 wheel homed on scheduler 3: the mint stamps `home + 1` in OTP's
        // one-based thread-id field, and `arming_home_of_ref` recovers 3.
        let mut w3 = timer_wheel();
        w3.set_arming_home(3);
        let r3 = start_wrapped(&mut w3, 0, 100, pid(1), int_msg(9));
        assert_eq!(
            r3.ids().get(1).copied().map(|word| word & 0xffff),
            Some(4),
            "home 3 stamps thread id 4"
        );
        assert_eq!(arming_home_of_ref(&r3), Some(3));

        // Home 0 must NOT collide with the "no home" sentinel: it stamps 1.
        let mut w0 = timer_wheel();
        w0.set_arming_home(0);
        let r = start_wrapped(&mut w0, 0, 100, pid(1), int_msg(9));
        assert_eq!(arming_home_of_ref(&r), Some(0));

        // The wheel still finds its own homed timer by the exact minted ref (the
        // local fast path keys on the same thread-id-tagged ref).
        assert_eq!(w3.read(&r3, 0), Some(100));
        assert_eq!(w3.cancel(&r3, 0), Some(100));
        assert!(w3.read(&r3, 0).is_none());
    }

    #[test]
    #[should_panic(expected = "scheduler home must fit")]
    fn arming_home_rejects_an_unrepresentable_reference_word() {
        timer_wheel().set_arming_home(u16::MAX as usize);
    }

    #[test]
    fn start_then_expire_delivers_the_entry() {
        let mut w = timer_wheel();
        let r = start_wrapped(&mut w, 1_000, 500, pid(7), int_msg(42));
        assert_eq!(w.len(), 1);

        // Not due yet at now=1499.
        assert!(w.expire(1_499).is_empty());
        assert_eq!(w.len(), 1);

        // Due at the deadline (1500).
        let fired = w.expire(1_500);
        assert_eq!(fired.len(), 1);
        let fired = &fired[0];
        assert!(matches!(fired.dest.view(), ReprView::Pid(_)));
        assert!(matches!(fired.msg.view(), ReprView::Int(42)));
        assert_eq!(fired.timer_ref, r);
        assert_eq!(fired.kind, DeliveryKind::Wrapped);
        assert!(w.is_empty(), "fired timer must leave the wheel");
    }

    #[test]
    fn expire_drains_all_due_in_deadline_order() {
        let mut w = timer_wheel();
        // Register out of deadline order.
        let _r_late = start_wrapped(&mut w, 0, 300, pid(1), int_msg(3));
        let _r_early = start_wrapped(&mut w, 0, 100, pid(1), int_msg(1));
        let _r_mid = start_wrapped(&mut w, 0, 200, pid(1), int_msg(2));

        let fired = w.expire(250);
        // Two due (100, 200), one not (300).
        assert_eq!(fired.len(), 2);
        let payloads: Vec<i64> = fired
            .iter()
            .map(|fired| match fired.msg.view() {
                ReprView::Int(n) => n,
                _ => panic!("expected int"),
            })
            .collect();
        assert_eq!(payloads, vec![1, 2], "must drain in deadline order");
        assert_eq!(w.len(), 1, "the 300ms timer remains");
    }

    #[test]
    fn equal_deadline_timers_fire_in_insertion_order() {
        let mut w = timer_wheel();
        for payload in [1, 2, 3] {
            start_bare(&mut w, 0, 100, pid(1), int_msg(payload));
        }

        let payloads: Vec<_> = w
            .expire(100)
            .into_iter()
            .map(|fired| match fired.msg.view() {
                ReprView::Int(value) => value,
                _ => panic!("expected integer payload"),
            })
            .collect();
        assert_eq!(payloads, vec![1, 2, 3]);
    }

    #[test]
    fn read_is_non_destructive_and_returns_remaining() {
        let mut w = timer_wheel();
        let r = start_wrapped(&mut w, 1_000, 500, pid(1), int_msg(0));

        assert_eq!(w.read(&r, 1_000), Some(500));
        assert_eq!(w.read(&r, 1_200), Some(300));
        // Still present after reads.
        assert_eq!(w.len(), 1);
        // Past-due but unswept: saturates at 0, still readable.
        assert_eq!(w.read(&r, 2_000), Some(0));
    }

    #[test]
    fn cancel_returns_remaining_and_removes() {
        let mut w = timer_wheel();
        let r = start_wrapped(&mut w, 1_000, 500, pid(1), int_msg(0));

        assert_eq!(w.cancel(&r, 1_200), Some(300));
        assert!(w.is_empty());
        // Second cancel: gone.
        assert_eq!(w.cancel(&r, 1_200), None);
    }

    #[test]
    fn cancel_after_fire_returns_none() {
        let mut w = timer_wheel();
        let r = start_wrapped(&mut w, 0, 100, pid(1), int_msg(0));
        let fired = w.expire(100);
        assert_eq!(fired.len(), 1);
        // OTP: cancel_timer on an already-fired ref returns `false` -> None here.
        assert_eq!(w.cancel(&r, 100), None);
        assert_eq!(w.read(&r, 100), None);
    }

    #[test]
    fn read_or_cancel_unknown_ref_returns_none() {
        let mut w = timer_wheel();
        // Mint a ref that was never registered with this wheel, simulating an
        // unknown ref. Use a separate wheel to get a ref without registering.
        let mut other = timer_wheel();
        let r = other.start(
            0,
            0,
            OffHeapTerm::detach(&pid(99)),
            OffHeapTerm::detach(&int_msg(0)),
            DeliveryKind::Bare,
        );
        assert_eq!(w.read(&r, 0), None);
        assert_eq!(w.cancel(&r, 0), None);
    }

    #[test]
    fn cancelled_timer_is_not_redelivered_by_expire() {
        let mut w = timer_wheel();
        let r = start_wrapped(&mut w, 0, 100, pid(1), int_msg(0));
        assert_eq!(w.cancel(&r, 50), Some(50));
        // The heap still holds a tombstone; expire must skip it.
        let fired = w.expire(200);
        assert!(fired.is_empty(), "cancelled timer must not fire");
    }

    #[test]
    fn replacing_a_live_caller_supplied_ref_supersedes_its_old_heap_slot() {
        let mut w = timer_wheel();
        let r = start_bare(&mut w, 0, 10, pid(1), int_msg(1));
        w.start_with_ref(
            r.clone(),
            0,
            20,
            OffHeapTerm::detach(&pid(1)),
            OffHeapTerm::detach(&int_msg(2)),
            DeliveryKind::Bare,
        )
        .expect("the replacement ref belongs to this timer wheel's VM");

        assert_eq!(w.len(), 1);
        assert_eq!(w.next_deadline(), Some(20));
        assert!(w.expire(10).is_empty());
        let fired = w.expire(20);
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].timer_ref, r);
        assert!(matches!(fired[0].msg.view(), ReprView::Int(2)));
    }

    #[test]
    fn reusing_a_cancelled_ref_does_not_revive_its_tombstone() {
        let mut w = timer_wheel();
        let r = start_bare(&mut w, 0, 10, pid(1), int_msg(1));
        assert_eq!(w.cancel(&r, 0), Some(10));
        w.start_with_ref(
            r.clone(),
            0,
            20,
            OffHeapTerm::detach(&pid(1)),
            OffHeapTerm::detach(&int_msg(2)),
            DeliveryKind::Bare,
        )
        .expect("the reused ref belongs to this timer wheel's VM");

        assert!(w.expire(10).is_empty());
        assert_eq!(w.read(&r, 10), Some(10));
        let fired = w.expire(20);
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].timer_ref, r);
        assert!(matches!(fired[0].msg.view(), ReprView::Int(2)));
    }

    #[test]
    fn next_deadline_skips_tombstones_and_reports_soonest() {
        let mut w = timer_wheel();
        let r_soon = start_wrapped(&mut w, 0, 100, pid(1), int_msg(0));
        let _r_later = start_wrapped(&mut w, 0, 500, pid(1), int_msg(1));
        assert_eq!(w.next_deadline(), Some(100));

        // Cancel the soonest; next_deadline must skip its tombstone.
        w.cancel(&r_soon, 0);
        assert_eq!(w.next_deadline(), Some(500));
    }

    #[test]
    fn receive_timeout_kind_round_trips_through_expire() {
        // The wheel is delivery-kind agnostic: a `ReceiveTimeout` timer fires
        // in deadline order and reports its kind so the process owner can
        // resume (rather than deliver) the target. The payload is unused for
        // this kind; `Repr::Nil` is the placeholder the table ignores.
        let mut w = timer_wheel();
        let r = w.start_abs(
            100,
            OffHeapTerm::detach(&pid(1)),
            OffHeapTerm::detach(&Term::nil()),
            DeliveryKind::ReceiveTimeout,
        );
        let fired = w.expire(100);
        assert_eq!(fired.len(), 1, "receive-after timer must fire at deadline");
        let fired = &fired[0];
        assert_eq!(fired.timer_ref, r, "fired ref must match the armed ref");
        assert_eq!(
            fired.kind,
            DeliveryKind::ReceiveTimeout,
            "the wheel must carry the ReceiveTimeout kind through to expiry"
        );
    }

    #[test]
    fn zero_delay_fires_on_next_expire() {
        let mut w = timer_wheel();
        let _r = start_wrapped(&mut w, 1_000, 0, pid(1), int_msg(9));
        let fired = w.expire(1_000);
        assert_eq!(fired.len(), 1, "delay_ms=0 is due immediately");
    }

    #[test]
    fn start_abs_uses_absolute_deadline() {
        let mut w = timer_wheel();
        let _r = w.start_abs(
            1_500,
            OffHeapTerm::detach(&pid(1)),
            OffHeapTerm::detach(&int_msg(0)),
            DeliveryKind::Wrapped,
        );
        assert!(w.expire(1_499).is_empty());
        assert_eq!(w.expire(1_500).len(), 1);
    }

    // -----------------------------------------------------------------------
    // send_after: bare delivery kind
    // -----------------------------------------------------------------------

    /// `send_after` timers must carry `DeliveryKind::Bare` and fire the raw
    /// message (not wrapped in `{timeout, Ref, Msg}`). The distinction is
    /// recorded in the fired value; the caller (scheduler or standalone owner)
    /// uses it to decide the message shape.
    #[test]
    fn send_after_bare_delivery_kind_is_preserved() {
        let mut w = timer_wheel();
        let r = start_bare(&mut w, 0, 100, pid(3), int_msg(99));
        let fired = w.expire(100);
        assert_eq!(fired.len(), 1);
        let fired = &fired[0];
        assert!(matches!(fired.dest.view(), ReprView::Pid(_)));
        assert!(matches!(fired.msg.view(), ReprView::Int(99)));
        assert_eq!(fired.timer_ref, r);
        assert_eq!(
            fired.kind,
            DeliveryKind::Bare,
            "send_after must yield Bare kind"
        );
    }

    #[test]
    fn send_after_cancel_works_same_as_start_timer() {
        let mut w = timer_wheel();
        let r = start_bare(&mut w, 1_000, 500, pid(4), int_msg(0));
        assert_eq!(w.cancel(&r, 1_200), Some(300));
        assert!(w.is_empty());
    }

    #[test]
    fn wrapped_and_bare_timers_can_coexist() {
        let mut w = timer_wheel();
        let _rw = start_wrapped(&mut w, 0, 100, pid(1), int_msg(1));
        let _rb = start_bare(&mut w, 0, 100, pid(2), int_msg(2));
        let fired = w.expire(100);
        assert_eq!(fired.len(), 2);
        let kinds: Vec<_> = fired.iter().map(|fired| fired.kind).collect();
        assert!(kinds.contains(&DeliveryKind::Wrapped));
        assert!(kinds.contains(&DeliveryKind::Bare));
    }

    // Exercise scheduler-owned churn and the global reference allocator.

    /// Tiny deterministic LCG so the stress interleaving is reproducible (no
    /// dev-dependency, no flakiness). Numerical Recipes constants.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    #[test]
    fn interleaved_arm_cancel_read_expire_preserves_invariants() {
        // Drive a long, mixed workload against one wheel and check it against a
        // shadow model: the set of live (ref -> deadline) timers we expect. Any
        // lost cancel (a cancelled timer that later fires), double-fire (a ref in
        // two expire batches), or read that disagrees with the model is caught.
        let mut w = timer_wheel();
        let mut rng = Lcg(0xDEADBEEF);
        let mut live: HashMap<Vec<u32>, (Ref, u64)> = HashMap::new();
        let mut ever_fired: std::collections::HashSet<Vec<u32>> = std::collections::HashSet::new();
        let mut now: u64 = 0;

        for _ in 0..20_000 {
            match rng.below(4) {
                // Arm a fresh timer somewhere in [now, now+500).
                0 => {
                    let deadline = now + rng.below(500);
                    let r = w.start_abs(
                        deadline,
                        OffHeapTerm::detach(&pid(1)),
                        OffHeapTerm::detach(&int_msg(0)),
                        DeliveryKind::Bare,
                    );
                    let key = r.ids().to_vec();
                    assert!(
                        !ever_fired.contains(&key),
                        "a freshly-minted ref must never collide with an already-fired ref"
                    );
                    assert!(
                        live.insert(key, (r, deadline)).is_none(),
                        "minted ref must be unique"
                    );
                }
                // Cancel a live (or already-dead) timer and check the return.
                1 => {
                    if let Some(key) = live.keys().next().cloned() {
                        let (r, deadline) = live.get(&key).expect("selected ref must be live");
                        let r = r.clone();
                        let expect = deadline.saturating_sub(now);
                        assert_eq!(
                            w.cancel(&r, now),
                            Some(expect),
                            "cancel of a live timer returns its remaining ms"
                        );
                        live.remove(&key);
                        // Second cancel of the same ref is a no-op.
                        assert_eq!(w.cancel(&r, now), None, "double-cancel returns None");
                    }
                }
                // Read a live timer; the wheel must not lie about remaining time.
                2 => {
                    if let Some((r, deadline)) = live.values().next() {
                        assert_eq!(
                            w.read(r, now),
                            Some(deadline.saturating_sub(now)),
                            "read must report the true remaining ms and not mutate"
                        );
                    }
                }
                // Advance the clock and expire everything now due.
                _ => {
                    now += rng.below(120);
                    let fired = w.expire(now);
                    for fired in fired {
                        let r = fired.timer_ref;
                        let key = r.ids().to_vec();
                        // Fired timers must have been live and actually due.
                        let deadline = live
                            .remove(&key)
                            .map(|(_, deadline)| deadline)
                            .expect("expire must only fire refs we believe are live (no lost cancel / phantom fire)");
                        assert!(
                            deadline <= now,
                            "a fired timer must be at or past its deadline"
                        );
                        assert!(
                            ever_fired.insert(key),
                            "a timer must never fire twice (no double-fire)"
                        );
                    }
                }
            }

            // Structural invariant every step: the wheel's live count equals the
            // shadow model's. A leaked tombstone that resurrected, or a dropped
            // live entry, would break this.
            assert_eq!(
                w.len(),
                live.len(),
                "wheel live-count must track the shadow model exactly"
            );
        }

        // Drain the tail: everything still live fires exactly once, nothing else.
        let drained = w.expire(u64::MAX);
        assert_eq!(
            drained.len(),
            live.len(),
            "the final drain fires every remaining live timer"
        );
        for fired in drained {
            let r = fired.timer_ref;
            let key = r.ids().to_vec();
            assert!(live.remove(&key).is_some(), "drained ref was live");
            assert!(ever_fired.insert(key), "no double-fire in the final drain");
        }
        assert!(live.is_empty(), "no live timer left unaccounted for");
        assert!(w.is_empty(), "wheel is fully drained");
    }

    #[test]
    fn concurrent_wheels_mint_globally_unique_refs() {
        // Mirror the scheduler layout: each thread owns one wheel while all
        // wheels mint from the shared reference counter. Their combined ref set
        // must remain unique under concurrent arm/cancel/read/expire churn.
        const THREADS: usize = 8;
        const PER_THREAD: usize = 4_000;

        let handles: Vec<_> = (0..THREADS)
            .map(|t| {
                std::thread::spawn(move || {
                    let mut w = timer_wheel();
                    let mut rng = Lcg(0x1000 + t as u64);
                    let mut minted: Vec<Ref> = Vec::with_capacity(PER_THREAD);
                    let mut now: u64 = 0;
                    for _ in 0..PER_THREAD {
                        let r = w.start_abs(
                            now + rng.below(200),
                            OffHeapTerm::detach(&pid(t as u32)),
                            OffHeapTerm::detach(&int_msg(t as i64)),
                            DeliveryKind::Bare,
                        );
                        minted.push(r.clone());
                        // Exercise the rest of the surface so the wheel churns
                        // under real thread scheduling, not just the mint path.
                        match rng.below(3) {
                            0 => {
                                let _ = w.cancel(&r, now);
                            }
                            1 => {
                                let _ = w.read(&r, now);
                            }
                            _ => {
                                now += rng.below(40);
                                let _ = w.expire(now);
                            }
                        }
                    }
                    minted
                })
            })
            .collect();

        let mut all: std::collections::HashSet<Vec<u32>> = std::collections::HashSet::new();
        let mut total = 0usize;
        for h in handles {
            let refs = h.join().expect("stress thread must not panic");
            total += refs.len();
            for r in refs {
                assert!(
                    all.insert(r.ids().to_vec()),
                    "two concurrently-minted timer refs collided -- the shared ref \
                     counter is not race-free"
                );
            }
        }
        assert_eq!(
            total,
            THREADS * PER_THREAD,
            "every thread minted its full quota"
        );
        assert_eq!(
            all.len(),
            THREADS * PER_THREAD,
            "all timer refs across all wheels are globally unique"
        );
    }

    #[test]
    fn nanosecond_clock_conversion_saturates_instead_of_wrapping() {
        assert_eq!(elapsed_ns_i64(std::time::Duration::from_nanos(7)), 7);
        assert_eq!(
            elapsed_ns_i64(std::time::Duration::from_secs(u64::MAX)),
            i64::MAX
        );
    }
}
