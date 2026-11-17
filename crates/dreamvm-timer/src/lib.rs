//! One-shot process timers for DREAM's selected runtime.
//!
//! [`TimerWheel`] orders deadlines and owns detached payloads. Its scheduler
//! supplies monotonic milliseconds, reserves storage before a selected build,
//! then commits an [`OwnedTerm`] payload. Expiry
//! yields a [`FiredTimer`] whose route and payload remain separate until the
//! scheduler installs the message under the destination root inventory.
//!
//! # Example
//!
//! ```
//! use dreamvm_term::{OwnedTerm, VmIdentityDomain};
//! use dreamvm_timer::{DeliveryKind, SelectedTimerDestination, TimerWheel};
//!
//! let domain = VmIdentityDomain::new();
//! let pid = domain.mint_pid(7, 0).unwrap();
//! let mut timers = TimerWheel::new_in_domain(domain);
//! let timer_ref = timers.reserve_selected_ref();
//! timers.reserve_selected_insertion().unwrap();
//! timers.commit_selected(
//!     timer_ref.clone(), 1_250,
//!     SelectedTimerDestination::Pid(pid),
//!     OwnedTerm::portable_small(42).unwrap(),
//!     DeliveryKind::Bare,
//! ).unwrap();
//! assert_eq!(timers.read(&timer_ref, 1_100), Some(150));
//! assert!(timers.take_next_expired(1_249).is_none());
//! assert_eq!(timers.take_next_expired(1_250).unwrap().into_parts().2, timer_ref);
//! ```
//!
//! The wheel does not validate BEAM timer arguments, resolve registered
//! names, deliver messages, or wake processes. The BIF and scheduler layers
//! own those operations. [`now_ms`] and [`now_ns`] share the process-wide
//! monotonic epoch used by timer BIFs; [`VirtualClock`] supplies deterministic
//! time to test VMs.

use hashbrown::HashMap;
use std::cmp::{Ordering as CmpOrdering, Reverse};
use std::collections::BinaryHeap;
use std::sync::{Arc, OnceLock, Weak};

use dreamvm_term::{OwnedTerm, Pid};
use dreamvm_term::{Ref, VmIdentityDomain};
use erly_symbols::Atom;

// The wheel keeps the standard randomized hash policy for canonical refs.
type TimerEntries = HashMap<Ref, LiveTimer, std::collections::hash_map::RandomState>;
type TimerMapReserveError = hashbrown::TryReserveError;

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

#[cfg(test)]
mod selected_tests {
    use super::*;

    fn timer_wheel() -> TimerWheel {
        TimerWheel::new_in_domain(VmIdentityDomain::new())
    }

    #[test]
    fn checked_receive_cancellation_preserves_other_deadline_owners() {
        let domain = VmIdentityDomain::new();
        let pid = domain.mint_pid(71, 0).unwrap();
        let other = domain.mint_pid(72, 0).unwrap();
        let mut wheel = TimerWheel::new_in_domain(domain);
        for kind in [
            DeliveryKind::ReceiveTimeout,
            DeliveryKind::AwaitTimeout,
            DeliveryKind::FiberWake,
        ] {
            let reference = wheel.start_selected_resident_deadline(100, pid.clone(), kind);
            assert!(!wheel.cancel_receive_timeout(&reference, &other));
            assert_eq!(wheel.read(&reference, 0), Some(100));
            if kind == DeliveryKind::ReceiveTimeout {
                assert!(wheel.cancel_receive_timeout(&reference, &pid));
                assert!(!wheel.cancel_receive_timeout(&reference, &pid));
                assert_eq!(wheel.read(&reference, 0), None);
            } else {
                assert!(!wheel.cancel_receive_timeout(&reference, &pid));
                assert_eq!(wheel.read(&reference, 0), Some(100));
                assert_eq!(wheel.cancel(&reference, 0), Some(100));
            }
        }
    }

    #[test]
    fn retirement_receipt_observes_only_original_wheel_destruction() {
        let mut original = timer_wheel();
        let mut other = timer_wheel();
        assert!(original.retirement_owner.is_none());
        let receipt = original.retirement_receipt();
        let observer = receipt.clone();
        let other_receipt = other.retirement_receipt();
        let reference = original.reserve_selected_ref();
        original.reserve_selected_insertion().unwrap();
        let destination = original.identity_domain.mint_pid(11, 0).unwrap();
        original
            .commit_selected(
                reference.clone(),
                17,
                SelectedTimerDestination::Pid(destination),
                OwnedTerm::portable_small(41).unwrap(),
                DeliveryKind::Bare,
            )
            .unwrap();
        assert!(!receipt.is_retired());
        drop(other);
        assert!(other_receipt.is_retired());
        assert!(!observer.is_retired());
        assert_eq!(original.read(&reference, 0), Some(17));
        drop(original);
        assert!(receipt.is_retired());
        assert!(observer.is_retired());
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
    fn bounded_cancel_preserves_refusal_and_retires_once_after_acceptance() {
        #[derive(Debug, Default)]
        struct Retirement(std::sync::atomic::AtomicUsize);
        impl RecipientTimerRetirement for Retirement {
            fn retire_active_timer(&self, _: &Ref) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let mut wheel = timer_wheel();
        let destination = wheel.identity_domain.mint_pid(13, 0).unwrap();
        let reference = wheel.reserve_selected_ref();
        wheel.reserve_selected_insertion().unwrap();
        let retirement = Arc::new(Retirement::default());
        let erased: Arc<dyn RecipientTimerRetirement> = retirement.clone();
        wheel
            .commit_selected_message_with_recipient(
                reference.clone(),
                100,
                SelectedTimerDestination::Pid(destination),
                SelectedTimerMessage::Term(OwnedTerm::portable_small(47).unwrap()),
                DeliveryKind::Bare,
                Some(Arc::downgrade(&erased)),
            )
            .unwrap();
        assert_eq!(wheel.cancel_up_to(&reference, 10, 89), Err(90));
        assert_eq!(wheel.read(&reference, 10), Some(90));
        assert_eq!(retirement.0.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert_eq!(wheel.cancel_up_to(&reference, 10, 90), Ok(Some(90)));
        assert_eq!(wheel.cancel_up_to(&reference, 10, 90), Ok(None));
        assert!(wheel.take_next_expired(100).is_none());
        assert_eq!(retirement.0.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    #[test]
    fn selected_cancel_removes_the_owned_timer_before_expiry() {
        let mut wheel = timer_wheel();
        wheel.set_arming_home(3);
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

        assert_eq!(timer_ref.node_atom().as_str(), "nonode@nohost");
        assert_eq!(arming_home_of_ref(&timer_ref), Some(3));
        assert_eq!(wheel.read(&timer_ref, 19), Some(10));
        assert_eq!(wheel.len(), 1);

        // A timer's local key survives the same VM's node publication.
        let incarnation = wheel
            .identity_domain
            .begin_distribution_incarnation()
            .unwrap();
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            erly_symbols::NodeName::from_atom(Atom::known("selected_timer_identity@host"))
                .expect("valid fixture node name"),
            7,
        )
        .unwrap();
        wheel
            .identity_domain
            .activate_distribution(&incarnation, &mut reservation)
            .unwrap();
        assert_eq!(
            timer_ref.node_atom().as_str(),
            "selected_timer_identity@host"
        );
        assert_eq!(wheel.read(&timer_ref, 19), Some(10));
        let wire = timer_ref.to_erly();
        assert_eq!(wire.creation(), 7);
        let current = wheel
            .identity_domain
            .classify_ref(wire.clone(), None)
            .unwrap();
        assert_eq!(current, timer_ref);
        assert_eq!(arming_home_of_ref(&current), Some(3));
        assert_eq!(wheel.read(&current, 19), Some(10));
        assert_eq!(wheel.len(), 1);
        let stale_wire = erly_symbols::Ref::new(wire.node().clone(), 6, wire.ids()).unwrap();
        let stale = wheel
            .identity_domain
            .classify_ref(stale_wire, None)
            .unwrap();
        assert_eq!(wheel.read(&stale, 19), None);
        assert_eq!(wheel.cancel(&stale, 19), None);
        assert_eq!(wheel.len(), 1);
        assert_eq!(wheel.cancel(&current, 19), Some(10));
        assert_eq!(wheel.read(&timer_ref, 19), None);
        assert!(wheel.take_next_expired(29).is_none());
    }

    #[test]
    fn selected_pause_moves_exact_payload_and_rearms_remaining_time() {
        let mut wheel = timer_wheel();
        let recipient = wheel.identity_domain.mint_pid(17, 0).unwrap();
        let reference = wheel.reserve_selected_ref();
        wheel.reserve_selected_insertion().unwrap();
        wheel
            .commit_selected(
                reference.clone(),
                100,
                SelectedTimerDestination::Pid(recipient.clone()),
                OwnedTerm::portable_small(41).unwrap(),
                DeliveryKind::Wrapped,
            )
            .unwrap();
        let other = wheel.identity_domain.mint_pid(19, 0).unwrap();
        assert!(
            wheel
                .take_selected_for_pause(&reference, &other, 30)
                .is_none()
        );
        assert_eq!(wheel.read(&reference, 30), Some(70));
        let paused = wheel
            .take_selected_for_pause(&reference, &recipient, 30)
            .unwrap();
        assert_eq!(paused.original_ref(), &reference);
        assert_eq!(paused.remaining_ms(), 70);
        paused.assert_detached_root_contract();
        assert_eq!(wheel.read(&reference, 30), None);
        assert_eq!(wheel.cancel(&reference, 30), None);
        assert!(wheel.take_next_expired(100).is_none());

        let mut foreign = timer_wheel();
        foreign.reserve_selected_insertion().unwrap();
        let paused = foreign.commit_selected_rearm(paused, 1_000).unwrap_err();
        assert_eq!(paused.remaining_ms(), 70);
        assert_eq!(paused.original_ref(), &reference);
        let sequence = wheel.seq;
        wheel.seq = u64::MAX;
        let paused = wheel.commit_selected_rearm(paused, 1_000).unwrap_err();
        assert_eq!(paused.remaining_ms(), 70);
        assert_eq!(paused.original_ref(), &reference);
        wheel.seq = sequence;
        wheel.reserve_selected_insertion().unwrap();
        let replacement = wheel.commit_selected_rearm(paused, 1_000).unwrap();
        assert_ne!(replacement, reference);
        assert_eq!(wheel.read(&reference, 1_000), None);
        assert_eq!(wheel.read(&replacement, 1_000), Some(70));
        assert!(wheel.take_next_expired(1_069).is_none());
        let (destination, payload, fired_ref, kind) =
            wheel.take_next_expired(1_070).unwrap().into_parts();
        assert_eq!(destination, SelectedTimerDestination::Pid(recipient));
        assert!(payload.is_some());
        assert_eq!(kind, DeliveryKind::Wrapped);
        assert_eq!(fired_ref, replacement);
        assert!(wheel.take_next_expired(u64::MAX).is_none());
    }

    #[test]
    fn deferred_timeout_keeps_public_reference_through_repeated_pause_and_rearm() {
        let mut wheel = timer_wheel();
        let recipient = wheel.identity_domain.mint_pid(17, 0).unwrap();
        let original = wheel.reserve_selected_ref();
        wheel.reserve_selected_insertion().unwrap();
        wheel
            .commit_selected_message(
                original.clone(),
                100,
                SelectedTimerDestination::Pid(recipient.clone()),
                SelectedTimerMessage::DeferredTimeout {
                    envelope_ref: original.clone(),
                    message: OwnedTerm::portable_atom(Atom::known("ok")),
                },
                DeliveryKind::Wrapped,
            )
            .unwrap();
        let mut current = original.clone();
        for now in [10, 20, 30] {
            let paused = wheel
                .take_selected_for_pause(&current, &recipient, now)
                .unwrap();
            assert_eq!(wheel.read(&current, now), None);
            wheel.reserve_selected_insertion().unwrap();
            let next = wheel.commit_selected_rearm(paused, now + 1).unwrap();
            assert_ne!(next, current);
            current = next;
        }
        let (_, payload, fired_ref, kind) = wheel.take_next_expired(103).unwrap().into_parts();
        assert_eq!(fired_ref, current);
        assert_ne!(fired_ref, original);
        assert_eq!(kind, DeliveryKind::Wrapped);
        let Some(SelectedTimerMessage::DeferredTimeout {
            envelope_ref,
            message,
        }) = payload
        else {
            panic!("rearm preserves deferred timeout custody");
        };
        assert_eq!(envelope_ref, original);
        assert_eq!(message.as_portable_atom(), Some(&Atom::known("ok")));
        assert!(wheel.take_next_expired(u64::MAX).is_none());
    }

    #[test]
    fn selected_pause_cannot_revive_fired_or_cancelled_deadlines() {
        let mut wheel = timer_wheel();
        let recipient = wheel.identity_domain.mint_pid(17, 0).unwrap();
        let cancelled = wheel.start_selected_resident_deadline(
            10,
            recipient.clone(),
            DeliveryKind::ReceiveTimeout,
        );
        assert_eq!(wheel.cancel(&cancelled, 5), Some(5));
        assert!(
            wheel
                .take_selected_for_pause(&cancelled, &recipient, 6)
                .is_none()
        );
        let fired = wheel.start_selected_resident_deadline(
            10,
            recipient.clone(),
            DeliveryKind::ReceiveTimeout,
        );
        assert!(wheel.take_next_expired(10).is_some());
        assert!(
            wheel
                .take_selected_for_pause(&fired, &recipient, 11)
                .is_none()
        );
        let due = wheel.start_selected_resident_deadline(
            12,
            recipient.clone(),
            DeliveryKind::ReceiveTimeout,
        );
        let paused = wheel.take_selected_for_pause(&due, &recipient, 13).unwrap();
        assert_eq!(paused.remaining_ms(), 0);
        wheel.reserve_selected_insertion().unwrap();
        let replacement = wheel.commit_selected_rearm(paused, 1_000).unwrap();
        let (_, payload, reference, kind) = wheel.take_next_expired(1_000).unwrap().into_parts();
        assert_eq!(reference, replacement);
        assert!(payload.is_none());
        assert_eq!(kind, DeliveryKind::ReceiveTimeout);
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

/// Scalar selected destination retained by one scheduler-owned timer.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedTimerDestination {
    /// Exact local process identity.
    Pid(Pid),
    /// Registered process name, resolved only when the timer fires.
    Name(Atom),
}

/// Detached message custody retained unchanged through pause and rearm.
///
/// A deferred timeout carries its public envelope reference separately from
/// the wheel reference, which changes when the recipient resumes. Its message
/// is a portable scalar whose envelope can be built in the recipient heap.
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedTimerMessage {
    /// An already prepared message, including an eagerly sealed timeout tuple.
    Term(OwnedTerm),
    /// A scalar timeout message awaiting recipient-side tuple construction.
    DeferredTimeout {
        envelope_ref: Ref,
        message: OwnedTerm,
    },
}

/// One selected timer removed from the wheel at its deadline.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a fired selected timer must settle or retire"]
pub struct FiredTimer {
    destination: SelectedTimerDestination,
    payload: Option<SelectedTimerPayload>,
    timer_ref: Ref,
    kind: DeliveryKind,
}

impl FiredTimer {
    /// Split one fired timer into its scalar route and optional canonical body.
    #[doc(hidden)]
    pub fn into_parts(
        mut self,
    ) -> (
        SelectedTimerDestination,
        Option<SelectedTimerMessage>,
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

/// Exact active-membership retirement for a recipient-owned BIF timer.
///
/// Implementations remove only the matching active entry from the original
/// recipient cohort. They do not run user code or retire a paused payload.
#[doc(hidden)]
pub trait RecipientTimerRetirement: std::fmt::Debug + Send + Sync {
    fn retire_active_timer(&self, reference: &Ref);
}

/// One exact timer removed from its wheel by the recipient's suspend owner.
///
/// The original reference is no longer readable or cancellable. The sole
/// detached payload moves here until final release or recipient retirement.
/// Rearming mints a new internal reference without rebuilding the payload.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a paused timer must be rearmed or retired with its recipient"]
pub struct PausedTimer {
    original_ref: Ref,
    destination: SelectedTimerDestination,
    payload: Option<SelectedTimerPayload>,
    remaining_ms: u64,
    sequence: u64,
    kind: DeliveryKind,
}

impl PausedTimer {
    /// Original wheel identity, retained for owner-qualified cohort matching.
    pub fn original_ref(&self) -> &Ref {
        &self.original_ref
    }

    /// Milliseconds preserved at the original pause boundary.
    pub fn remaining_ms(&self) -> u64 {
        self.remaining_ms
    }

    /// Original deadline purpose, unchanged through pause and rearm.
    pub fn kind(&self) -> DeliveryKind {
        self.kind
    }

    /// Original wheel insertion sequence for equal-deadline cohort rearm.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Exhaustive proof that this moved timer retains no resident word roots.
    #[doc(hidden)]
    pub fn assert_detached_root_contract(&self) {
        let Self {
            original_ref,
            destination,
            payload,
            remaining_ms,
            sequence,
            kind,
        } = self;
        let _: &Ref = original_ref;
        let _: &SelectedTimerDestination = destination;
        let _: &Option<SelectedTimerPayload> = payload;
        let _: &u64 = remaining_ms;
        let _: &u64 = sequence;
        let _: &DeliveryKind = kind;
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

/// Contained canonical timer body outside every resident heap.
struct SelectedTimerPayload(Option<SelectedTimerMessage>);

impl std::fmt::Debug for SelectedTimerPayload {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedTimerPayload")
            .finish_non_exhaustive()
    }
}

impl SelectedTimerPayload {
    fn new(source: SelectedTimerMessage) -> Self {
        Self(Some(source))
    }

    fn into_inner(mut self) -> SelectedTimerMessage {
        self.0
            .take()
            .expect("a selected timer payload remains installed")
    }
}

impl Drop for SelectedTimerPayload {
    fn drop(&mut self) {
        if let Err(replacement) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.0.take())))
        {
            std::mem::forget(replacement);
        }
    }
}

#[derive(Debug)]
struct LiveTimer {
    destination: SelectedTimerDestination,
    payload: Option<SelectedTimerPayload>,
    deadline: u64,
    kind: DeliveryKind,
    seq: u64,
    recipient: Option<Weak<dyn RecipientTimerRetirement>>,
}

impl LiveTimer {
    fn assert_detached_root_contract(&self) {
        let Self {
            destination,
            payload,
            deadline,
            kind,
            seq,
            recipient,
        } = self;
        let _: &SelectedTimerDestination = destination;
        let _: &Option<SelectedTimerPayload> = payload;
        let _: &u64 = deadline;
        let _: &DeliveryKind = kind;
        let _: &u64 = seq;
        let _: &Option<Weak<dyn RecipientTimerRetirement>> = recipient;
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

/// Immutable observation that one original timer wheel has retired.
///
/// This receipt grants no wheel access, cancellation, delivery or lifecycle
/// authority. Receiver closure is not retirement. Only destruction of the
/// original wheel after its retained entries and backing makes it retired.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct TimerWheelRetirementReceipt {
    owner: Weak<()>,
}

impl TimerWheelRetirementReceipt {
    /// Whether the exact original wheel and all its retained entries retired.
    #[must_use]
    pub fn is_retired(&self) -> bool {
        self.owner.strong_count() == 0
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
    entries: TimerEntries,
    /// Monotone insertion counter; FIFO tiebreak among equal deadlines.
    seq: u64,
    /// VM authority that mints every fresh Internal timer reference.
    identity_domain: VmIdentityDomain,
    /// `0`-based home index stamped into freshly minted timer references.
    arming_home: Option<u16>,
    // Rust drops fields in declaration order. This sole owner must remain
    // last, after every original wheel entry and retained backing.
    retirement_owner: Option<Arc<()>>,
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
    /// Observe eventual destruction of this exact original wheel.
    ///
    /// The optional owner token is created only when an owner-transfer
    /// producer needs this proof. Ordinary timer operations allocate nothing
    /// for it. Its immutable weak observers never control the wheel.
    #[doc(hidden)]
    pub fn retirement_receipt(&mut self) -> TimerWheelRetirementReceipt {
        let owner = self.retirement_owner.get_or_insert_with(|| Arc::new(()));
        TimerWheelRetirementReceipt {
            owner: Arc::downgrade(owner),
        }
    }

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
            retirement_owner,
        } = self;
        let _: &BinaryHeap<Reverse<HeapSlot>> = heap;
        let _: &TimerEntries = entries;
        let _: &u64 = seq;
        let _: &VmIdentityDomain = identity_domain;
        let _: &Option<u16> = arming_home;
        let _: &Option<Arc<()>> = retirement_owner;
        let _: fn(&HeapSlot) = HeapSlot::assert_detached_root_contract;
        let _: fn(&LiveTimer) = LiveTimer::assert_detached_root_contract;
        TimerRootAuthority { _private: () }
    }

    /// Create an empty wheel inside an established VM identity domain.
    #[doc(hidden)]
    pub fn new_in_domain(identity_domain: VmIdentityDomain) -> Self {
        Self {
            heap: BinaryHeap::new(),
            entries: TimerEntries::with_hasher(std::collections::hash_map::RandomState::new()),
            seq: 0,
            identity_domain,
            arming_home: None,
            retirement_owner: None,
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

    /// Mint one selected timer reference before its payload build starts.
    ///
    /// Minting does not install a live wheel entry. A rejected payload build
    /// may abandon the unique identity without leaving a readable timer.
    #[doc(hidden)]
    pub fn reserve_selected_ref(&self) -> Ref {
        self.fresh_timer_ref()
    }

    /// Reserve the host collections needed by one selected timer insertion.
    ///
    /// The scheduler calls this immediately before the final destination build
    /// and performs no intervening timer operation. A successful reservation
    /// therefore makes [`Self::commit_selected`] allocation-free.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the existing insertion protocol exposes opaque capacity or sequence refusal before publication"
    )]
    pub fn reserve_selected_insertion(&mut self) -> Result<(), ()> {
        self.reserve_selected_insertions(1)
    }

    /// Admit a complete paused cohort before any of its timers rearms.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn reserve_selected_insertions(&mut self, count: usize) -> Result<(), ()> {
        let count_u64 = u64::try_from(count).map_err(|_| ())?;
        self.seq.checked_add(count_u64).ok_or(())?;
        self.entries.try_reserve(count).map_err(|_| ())?;
        self.heap.try_reserve(count).map_err(|_| ())?;
        Ok(())
    }

    /// Move only an exact live timer addressed directly to this recipient.
    ///
    /// Cancellation, prior expiry and another recipient leave no paused entry.
    /// Name-addressed timers remain ordinary fire-time resolved messages.
    #[doc(hidden)]
    pub fn take_selected_for_pause(
        &mut self,
        reference: &Ref,
        recipient: &Pid,
        now: u64,
    ) -> Option<PausedTimer> {
        reference.local_parts(&self.identity_domain)?;
        let entry = self.entries.get(reference)?;
        if !matches!(&entry.destination, SelectedTimerDestination::Pid(pid) if pid == recipient) {
            return None;
        }
        let (original_ref, live) = self.entries.remove_entry(reference)?;
        Some(PausedTimer {
            original_ref,
            destination: live.destination,
            payload: live.payload,
            remaining_ms: live.deadline.saturating_sub(now),
            sequence: live.seq,
            kind: live.kind,
        })
    }

    /// Attach the original recipient's weak active-membership capability.
    ///
    /// The caller commits cohort membership first, before publishing the arm
    /// acknowledgement. This operation allocates no storage and cannot fail.
    #[doc(hidden)]
    pub fn attach_recipient_retirement(
        &mut self,
        reference: &Ref,
        recipient: Weak<dyn RecipientTimerRetirement>,
    ) {
        let live = self
            .entries
            .get_mut(reference)
            .expect("committed recipient timer");
        assert!(
            live.recipient.is_none(),
            "one original recipient capability"
        );
        live.recipient = Some(recipient);
    }

    /// Rearm one moved timer after complete wheel capacity admission.
    ///
    /// Refusal returns its exact original payload and remaining duration.
    /// The new internal reference has this wheel's home; any reference in a
    /// wrapped message remains part of the unchanged detached payload.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn commit_selected_rearm(
        &mut self,
        paused: PausedTimer,
        now: u64,
    ) -> Result<Ref, PausedTimer> {
        if paused
            .original_ref
            .local_parts(&self.identity_domain)
            .is_none()
            || self.entries.capacity() == self.entries.len()
            || self.heap.capacity() == self.heap.len()
            || self.seq == u64::MAX
        {
            return Err(paused);
        }
        let reference = self.fresh_timer_ref();
        let deadline = now.saturating_add(paused.remaining_ms);
        self.insert_admitted_live_timer(
            reference.clone(),
            deadline,
            paused.destination,
            paused.payload,
            paused.kind,
            None,
        );
        Ok(reference)
    }

    /// Install one fully built selected message timer without allocation.
    #[doc(hidden)]
    pub fn commit_selected(
        &mut self,
        timer_ref: Ref,
        deadline: u64,
        destination: SelectedTimerDestination,
        payload: OwnedTerm,
        kind: DeliveryKind,
    ) -> Result<(), (Ref, SelectedTimerDestination, OwnedTerm)> {
        self.commit_selected_message(
            timer_ref,
            deadline,
            destination,
            SelectedTimerMessage::Term(payload),
            kind,
        )
        .map_err(|(reference, destination, payload)| {
            let SelectedTimerMessage::Term(payload) = payload else {
                unreachable!("an eager message keeps its original payload on refusal");
            };
            (reference, destination, payload)
        })
    }

    /// Install an eager message or deferred scalar envelope without allocation.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the exact timer source without allocating a replacement owner"
    )]
    pub fn commit_selected_message(
        &mut self,
        timer_ref: Ref,
        deadline: u64,
        destination: SelectedTimerDestination,
        payload: SelectedTimerMessage,
        kind: DeliveryKind,
    ) -> Result<(), (Ref, SelectedTimerDestination, SelectedTimerMessage)> {
        self.commit_selected_message_with_recipient(
            timer_ref,
            deadline,
            destination,
            payload,
            kind,
            None,
        )
    }

    /// Install a selected message with its preadmitted recipient retirement.
    /// The weak capability becomes observable only with this wheel entry.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn commit_selected_message_with_recipient(
        &mut self,
        timer_ref: Ref,
        deadline: u64,
        destination: SelectedTimerDestination,
        payload: SelectedTimerMessage,
        kind: DeliveryKind,
        recipient: Option<Weak<dyn RecipientTimerRetirement>>,
    ) -> Result<(), (Ref, SelectedTimerDestination, SelectedTimerMessage)> {
        if timer_ref.local_parts(&self.identity_domain).is_none()
            || !matches!(kind, DeliveryKind::Wrapped | DeliveryKind::Bare)
            || self.entries.capacity() == self.entries.len()
            || self.heap.capacity() == self.heap.len()
            || self.seq == u64::MAX
        {
            return Err((timer_ref, destination, payload));
        }
        self.insert_admitted_live_timer(
            timer_ref,
            deadline,
            destination,
            Some(SelectedTimerPayload::new(payload)),
            kind,
            recipient,
        );
        Ok(())
    }

    /// Install one already-minted payload-free resident deadline after the
    /// scheduler reserved its exact wheel storage.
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
        self.insert_admitted_live_timer(
            timer_ref,
            deadline,
            SelectedTimerDestination::Pid(resident),
            None,
            kind,
            None,
        );
        Ok(())
    }

    /// Arm one payload-free resident deadline in selected storage.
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
        self.insert_admitted_live_timer(
            timer_ref.clone(),
            deadline,
            SelectedTimerDestination::Pid(resident),
            None,
            kind,
            None,
        );
        timer_ref
    }

    fn insert_admitted_live_timer(
        &mut self,
        timer_ref: Ref,
        deadline: u64,
        destination: SelectedTimerDestination,
        payload: Option<SelectedTimerPayload>,
        kind: DeliveryKind,
        recipient: Option<Weak<dyn RecipientTimerRetirement>>,
    ) {
        let seq = self.seq;
        self.seq = self
            .seq
            .checked_add(1)
            .expect("timer insertion sequence exhausted");
        self.entries.insert(
            timer_ref.clone(),
            LiveTimer {
                destination,
                payload,
                deadline,
                kind,
                seq,
                recipient,
            },
        );
        self.heap.push(Reverse(HeapSlot {
            deadline,
            seq,
            timer_ref,
        }));
    }

    /// Remaining milliseconds until the timer fires, or `None` if the ref is
    /// not a live timer (already fired / cancelled / never existed).
    ///
    /// Non-destructive: backs `read_timer`. Saturates at 0 for a past-due
    /// timer that has not yet been swept by [`TimerWheel::take_next_expired`].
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
        let live = self.entries.remove(r)?;
        let left = live.deadline.saturating_sub(now);
        if let Some(recipient) = live.recipient.as_ref().and_then(Weak::upgrade) {
            recipient.retire_active_timer(r);
        }
        drop(live);
        self.compact_stale_slots();
        Some(left)
    }

    /// Cancel only when the remaining duration fits a preadmitted result.
    ///
    /// # Errors
    /// Returns the remaining duration unchanged when it exceeds `maximum`.
    /// Neither the entry nor recipient membership changes on that refusal.
    #[doc(hidden)]
    pub fn cancel_up_to(&mut self, r: &Ref, now: u64, maximum: u64) -> Result<Option<u64>, u64> {
        if r.local_parts(&self.identity_domain).is_none() {
            return Ok(None);
        }
        let hashbrown::hash_map::EntryRef::Occupied(entry) = self.entries.entry_ref(r) else {
            return Ok(None);
        };
        let remaining = entry.get().deadline.saturating_sub(now);
        if remaining > maximum {
            return Err(remaining);
        }
        let live = entry.remove();
        if let Some(recipient) = live.recipient.as_ref().and_then(Weak::upgrade) {
            recipient.retire_active_timer(r);
        }
        drop(live);
        self.compact_stale_slots();
        Ok(Some(remaining))
    }

    /// Cancel the exact recipient's payload-free receive deadline.
    ///
    /// A missing entry, another timer kind or another recipient leaves the
    /// wheel unchanged. The original heap slot follows normal lazy deletion.
    #[doc(hidden)]
    pub fn cancel_receive_timeout(&mut self, reference: &Ref, recipient: &Pid) -> bool {
        if reference.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        let hashbrown::hash_map::EntryRef::Occupied(entry) = self.entries.entry_ref(reference)
        else {
            return false;
        };
        let live = entry.get();
        if live.kind != DeliveryKind::ReceiveTimeout
            || !matches!(&live.destination, SelectedTimerDestination::Pid(pid) if pid == recipient)
            || live.payload.is_some()
            || live.recipient.is_some()
        {
            return false;
        }
        drop(entry.remove());
        self.compact_stale_slots();
        true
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
    /// Rebuilding scans the live map and only runs once the heap has at least
    /// [`COMPACTION_FLOOR`] slots AND at least twice as many slots as live
    /// timers, so each rebuild follows at least `n_live` tombstone-creating
    /// operations. If historical map capacity exceeds the current heap length,
    /// the map is first rebuilt fallibly, moving original keys and payloads.
    /// This pays one historical-capacity scan rather than repeating it on
    /// later compactions. Both replacement stores admit before any live owner
    /// moves; optional maintenance refusal preserves the original wheel.
    ///
    /// OTP has no equivalent because it does not use lazy deletion: `access_btm`
    /// unlinks a cancelled timer from its service tree immediately
    /// (`erl_hl_timer.c`, `hlt_delete_timer` / `cancel_tw_timer`).
    fn compact_stale_slots(&mut self) {
        if self.heap.len() < COMPACTION_FLOOR || self.heap.len() < self.entries.len() * 2 {
            return;
        }
        self.compact_stale_slots_with(
            |entries, count| entries.try_reserve(count),
            |heap, count| heap.try_reserve(count),
        );
    }

    fn compact_stale_slots_with(
        &mut self,
        reserve_entries: impl FnOnce(&mut TimerEntries, usize) -> Result<(), TimerMapReserveError>,
        reserve_heap: impl FnOnce(
            &mut BinaryHeap<Reverse<HeapSlot>>,
            usize,
        ) -> Result<(), std::collections::TryReserveError>,
    ) {
        let sparse_entries = if self.entries.capacity() > self.heap.len() {
            #[allow(
                clippy::mutable_key_type,
                reason = "Ref hashes immutable normalized IDs; VM lifecycle publication does not change timer keys"
            )]
            let mut entries = TimerEntries::with_hasher(self.entries.hasher().clone());
            if reserve_entries(&mut entries, self.entries.len()).is_err() {
                return;
            }
            Some(entries)
        } else {
            None
        };
        let mut compacted = BinaryHeap::new();
        if reserve_heap(&mut compacted, self.entries.len()).is_err() {
            return;
        }
        // Admit both complete replacements before moving any live owner.
        // Canonical keys hash without callbacks; the old map retires empty.
        if let Some(mut entries) = sparse_entries {
            for (timer_ref, live) in self.entries.drain() {
                entries.insert(timer_ref, live);
            }
            self.entries = entries;
        }
        for (timer_ref, live) in &self.entries {
            compacted.push(Reverse(HeapSlot {
                deadline: live.deadline,
                seq: live.seq,
                timer_ref: timer_ref.clone(),
            }));
        }
        self.heap = compacted;
    }

    /// Remove the next due selected timer without overtaking its successor.
    #[doc(hidden)]
    pub fn take_next_expired(&mut self, now: u64) -> Option<FiredTimer> {
        loop {
            let Reverse(slot) = self.heap.peek()?;
            if slot.deadline > now {
                return None;
            }
            let Reverse(slot) = self.heap.pop().expect("peek succeeded");
            let mut live = match self.entries.entry_ref(&slot.timer_ref) {
                hashbrown::hash_map::EntryRef::Occupied(entry) if entry.get().seq == slot.seq => {
                    entry.remove()
                }
                _ => continue,
            };
            if let Some(recipient) = live.recipient.take().and_then(|owner| owner.upgrade()) {
                recipient.retire_active_timer(&slot.timer_ref);
            }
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

/// Milliseconds on the installed VM clock (standalone host epoch outside a VM), or the
/// virtual monotonic time when a [`VirtualClock`] is installed and enabled on
/// this thread.
///
/// The timer BIFs and scheduler share this clock. The wheel itself remains
/// clock-independent and accepts explicit timestamps.
///
/// # Panics
/// Panics if an installed VM clock cannot be read after qualification.
pub fn now_ms() -> u64 {
    if let Some(mono_ns) = virtual_mono_ns() {
        // DREAM's monotonic epoch begins at zero. Virtual-clock controls only
        // move forward, but clamp defensively rather than turning an invalid
        // negative value into `u64::MAX` and expiring every live timer.
        return u64::try_from(mono_ns.max(0) / 1_000_000).unwrap_or(u64::MAX);
    }
    u64::try_from(real_now_ns().max(0) / 1_000_000).unwrap_or(u64::MAX)
}

/// Nanoseconds on the same clock as [`now_ms`], or the
/// virtual monotonic time when a [`VirtualClock`] is installed and enabled on
/// this thread.
///
/// Values saturate at `i64::MAX` instead of wrapping if the process remains up
/// longer than the representable range.
///
/// # Panics
/// Panics if an installed VM clock cannot be read after qualification.
pub fn now_ns() -> i64 {
    if let Some(mono_ns) = virtual_mono_ns() {
        return mono_ns;
    }
    real_now_ns()
}

fn elapsed_ns_i64(elapsed: std::time::Duration) -> i64 {
    i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX)
}

/// The installed VM monotonic nanoseconds, ignoring the virtual override.
/// Outside a VM scope, read the standalone host epoch.
///
/// # Panics
/// Panics if an installed VM clock cannot be read after qualification.
#[must_use]
fn real_now_ns() -> i64 {
    VM_CLOCK.with(|slot| match slot.borrow().as_ref() {
        Some(clock) => {
            clock
                .observe()
                .expect("installed VM clock remains readable")
                .monotonic_ns
        }
        None => standalone_host_now_ns(),
    })
}

/// Standalone host elapsed time, outside an installed VM clock scope.
fn standalone_host_now_ns() -> i64 {
    elapsed_ns_i64(mono_epoch().elapsed())
}

// ---------------------------------------------------------------------------
// Virtual clock (testing-experience pillar 3)
// ---------------------------------------------------------------------------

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
    real_clock: Option<Arc<VmClock>>,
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
            real_clock: None,
            enabled: AtomicBool::new(false),
            mono_ns: AtomicI64::new(0),
            compression: AtomicBool::new(false),
        }
    }

    /// Bind this existing override to its VM's original paired clock.
    /// Freeze and implicit advance then seed from that same monotonic owner.
    #[must_use]
    pub fn for_vm_clock(clock: Arc<VmClock>) -> Self {
        Self {
            real_clock: Some(clock),
            ..Self::new()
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
    ///
    /// # Panics
    /// Panics if its qualified VM clock becomes unreadable.
    pub fn freeze(&self) {
        // Read the real epoch (never the virtual value) so freezing pins the
        // clock to wall-time-now regardless of prior state.
        let now = match &self.real_clock {
            Some(clock) => {
                clock
                    .observe()
                    .expect("qualified VM clock remains readable")
                    .monotonic_ns
            }
            None => elapsed_ns_i64(mono_epoch().elapsed()),
        };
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
    static VM_CLOCK: std::cell::RefCell<Option<Arc<VmClock>>> =
        const { std::cell::RefCell::new(None) };
    /// The virtual clock the scheduler installed for the VM running on this
    /// thread this slot, if that VM is a test-capability VM. `None` on every
    /// production thread, which is why the production time path pays only one
    /// thread-local read.
    static VIRTUAL_CLOCK: std::cell::RefCell<Option<Arc<VirtualClock>>> =
        const { std::cell::RefCell::new(None) };
}

/// Read the original VM owner installed for this scheduler scope.
#[doc(hidden)]
pub fn current_vm_clock() -> Option<Arc<VmClock>> {
    snapshot_vm_clock()
}

/// Exchange the exact current VM owner at scheduler entry or restoration.
#[cfg(test)]
pub(crate) fn exchange_current_vm_clock(clock: Option<Arc<VmClock>>) -> Option<Arc<VmClock>> {
    VM_CLOCK.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), clock))
}

/// Borrow the current VM's published offset without a native clock read.
/// Outside a VM scope there is no offset owner. Virtual time uses this same
/// committed offset and never substitutes a second epoch.
#[doc(hidden)]
pub fn current_vm_clock_offset() -> Option<i64> {
    VM_CLOCK.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|clock| clock.committed_offset_ns())
    })
}

/// Observe the installed paired clock with the original virtual override.
/// Outside a VM scope there is no paired VM observation.
///
/// # Errors
/// Returns the original clock read or representability rejection.
#[doc(hidden)]
pub fn current_vm_clock_observation() -> Result<Option<ClockObservation>, ClockError> {
    VM_CLOCK.with(|slot| {
        let slot = slot.borrow();
        let Some(clock) = slot.as_ref() else {
            return Ok(None);
        };
        if let Some(monotonic_ns) = virtual_mono_ns() {
            let offset_ns = clock.committed_offset_ns();
            Ok(Some(ClockObservation {
                monotonic_ns,
                system_ns: monotonic_ns
                    .checked_add(offset_ns)
                    .ok_or(ClockError::Range)?,
                offset_ns,
            }))
        } else {
            clock.observe().map(Some)
        }
    })
}

/// Install the original VM clock for this scheduler scope.
pub fn set_vm_clock(clock: Arc<VmClock>) {
    VM_CLOCK.with(|slot| *slot.borrow_mut() = Some(clock));
}

/// Preserve the original clock across nested scheduler entry.
#[doc(hidden)]
pub fn snapshot_vm_clock() -> Option<Arc<VmClock>> {
    VM_CLOCK.with(|slot| slot.borrow().clone())
}

/// Restore the exact clock installed before this scheduler scope.
#[doc(hidden)]
pub fn restore_vm_clock(clock: Option<Arc<VmClock>>) {
    VM_CLOCK.with(|slot| *slot.borrow_mut() = clock);
}

/// Install `clock` as this thread's virtual clock. A test VM's scheduler
/// installs a clock before running each slice; a production VM does not.
pub fn set_virtual_clock(clock: Arc<VirtualClock>) {
    VIRTUAL_CLOCK.with(|slot| *slot.borrow_mut() = Some(clock));
}

/// Snapshot the installed clock before a nested scheduler entry.
#[doc(hidden)]
pub fn snapshot_virtual_clock() -> Option<Arc<VirtualClock>> {
    VIRTUAL_CLOCK.with(|slot| slot.borrow().clone())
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

mod clock;
pub use clock::{
    ClockCommitGuard, ClockError, ClockObservation, ClockUpdate, ClockUpdateRejection,
    HostTimeSource, OffsetChange, TimeOffsetState, TimeWarpMode, VmClock,
};

#[cfg(test)]
mod perf;
