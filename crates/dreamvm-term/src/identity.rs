//! In-VM wrappers over `erly_symbols` identity types.
//!
//! These wrappers carry DREAM-specific in-VM layout while delegating identity
//! semantics to the canonical `erly-symbols` types. Equality, ordering, and
//! hashing are defined on the wrapped canonical value.
//!
//! Each wrapper is `#[repr(transparent)]` over its inner type because
//! the layouts match and the wrappers add no fields.

pub use erly_symbols::NodeName;

/// In-VM wrapper around `erly_symbols::Pid`.
///
/// Identity semantics delegate to the canonical `erly_symbols::Pid`.
/// Runtime APIs use this wrapper when a pid is stored in a [`crate::Term`].
/// Process-table APIs use `erly_symbols::Pid` directly. Convert between the
/// two with [`Pid::new`], [`Pid::inner`], or the `From` implementations.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct Pid(erly_symbols::Pid);

impl Pid {
    /// Construct an in-VM `Pid` from a canonical `erly_symbols::Pid`.
    pub fn new(inner: erly_symbols::Pid) -> Self {
        Self(inner)
    }

    /// The canonical pid.
    pub fn inner(&self) -> &erly_symbols::Pid {
        &self.0
    }

    /// Unwrap to the canonical pid.
    pub fn into_inner(self) -> erly_symbols::Pid {
        self.0
    }
}

impl From<erly_symbols::Pid> for Pid {
    fn from(p: erly_symbols::Pid) -> Self {
        Self(p)
    }
}

impl From<Pid> for erly_symbols::Pid {
    fn from(p: Pid) -> Self {
        p.0
    }
}

/// The node-wide unique-reference counter.
///
/// `make_ref/0`, monitors, timers, and every other reference source draw from
/// this same space. Separate counters can mint byte-identical references when
/// node and creation fields are equal, so uniqueness is a node-level contract.
///
/// OTP mints refs from per-scheduler state (`erl_bif_unique.h`
/// `erts_sched_make_ref_in_array`). DREAM currently uses one process-wide
/// atomic so independently driven scheduler and native paths cannot collide.
/// `Relaxed` ordering is sufficient: uniqueness depends only on the atomic
/// modification order, not on publishing any accompanying memory.
///
/// Pinned OTP 29.0.1 increments the underlying 64-bit source without a
/// separate exhaustion branch, so it cycles only at mathematical exhaustion.
/// The stored value is the last issued counter, rather than the next counter.
/// That leaves `u64::MAX` available as the final identity while allowing the
/// next request to fail before wrapping back to zero. Reusing a live reference
/// identity would be unsound once magic-resource recovery keys allocations by
/// reference, so exhausting this effectively unreachable space is a fatal VM
/// invariant instead of a wrapping operation.
static REF_COUNTER: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn try_next_ref_counter(counter: &core::sync::atomic::AtomicU64) -> Option<u64> {
    counter
        .fetch_update(
            core::sync::atomic::Ordering::Relaxed,
            core::sync::atomic::Ordering::Relaxed,
            |last| last.checked_add(1),
        )
        .ok()
        .map(|last| last + 1)
}

/// Draw the next node-wide reference counter value.
///
/// Returns a fresh `u64` shared across all ref spaces in the node. Callers
/// that need the OTP wire shape split it into id words with
/// [`ref_counter_words`].
pub fn next_ref_counter() -> u64 {
    try_next_ref_counter(&REF_COUNTER)
        .expect("DREAM reference identity space exhausted before counter reuse")
}

const REF0_COUNTER_MASK: u32 = (1 << 18) - 1;
const REF1_THREAD_ID_MASK: u32 = (1 << 16) - 1;
const REF1_PID_MARKER: u32 = 1 << 16;
const REF1_MAGIC_MARKER: u32 = 1 << 17;
const REF1_COUNTER_MASK: u32 = !(REF1_THREAD_ID_MASK | REF1_PID_MARKER | REF1_MAGIC_MARKER);

/// Map a unique 64-bit counter to OTP's three ordinary-reference id words.
///
/// OTP 29's `erts_set_ref_numbers` shuffles the counter so the first word
/// contains only the low 18 bits, the second word contains counter bits 18
/// through 31, and the third word contains bits 32 through 63. The unused low
/// bits in word one are reserved for a scheduler/thread id and the two marker
/// bits distinguish pid and magic references.
///
/// DREAM's process-wide counter does not need a scheduler id for uniqueness,
/// so ordinary callers use zero in that field. The mapping remains injective
/// across the complete `u64` range.
///
/// OTP source: `erts/emulator/beam/erl_bif_unique.h::erts_set_ref_numbers`
/// and `erts/emulator/beam/erl_term.h::{REF_MASK,ERTS_REF_NUMBERS}`.
pub fn ref_counter_words(counter: u64) -> [u32; 3] {
    let low = counter as u32;
    [
        low & REF0_COUNTER_MASK,
        low & REF1_COUNTER_MASK,
        (counter >> 32) as u32,
    ]
}

/// Map a counter to OTP reference words and add its one-based thread id.
///
/// This is used by scheduler-owned timer references. OTP reserves the low 16
/// bits of word one for `ErtsSchedulerData::thr_id`; zero means no scheduler
/// stamp. The counter mapping remains unchanged and therefore remains unique.
pub fn ref_counter_words_with_thread_id(counter: u64, thread_id: u16) -> [u32; 3] {
    let mut words = ref_counter_words(counter);
    words[1] |= u32::from(thread_id);
    words
}

/// Map a counter to OTP magic-reference words.
///
/// Magic references use the ordinary counter mapping plus OTP's magic marker
/// in word one. DREAM uses this shape for compiled-object and Rustler resource
/// references while the opaque payload remains attached to the in-memory term.
pub fn magic_ref_counter_words(counter: u64) -> [u32; 3] {
    let mut words = ref_counter_words(counter);
    words[1] |= REF1_MAGIC_MARKER;
    words
}

/// In-VM wrapper around `erly_symbols::Ref`.
///
/// Identity semantics delegate to the canonical `erly_symbols::Ref`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Ref(erly_symbols::Ref);

impl Ref {
    /// Construct an in-VM `Ref` from a canonical `erly_symbols::Ref`.
    pub fn new(inner: erly_symbols::Ref) -> Self {
        Self(inner)
    }

    /// The canonical ref.
    pub fn inner(&self) -> &erly_symbols::Ref {
        &self.0
    }

    /// Unwrap to the canonical ref.
    pub fn into_inner(self) -> erly_symbols::Ref {
        self.0
    }
}

impl From<erly_symbols::Ref> for Ref {
    fn from(r: erly_symbols::Ref) -> Self {
        Self(r)
    }
}

impl From<Ref> for erly_symbols::Ref {
    fn from(r: Ref) -> Self {
        r.0
    }
}

/// In-VM wrapper around `erly_symbols::Port`.
///
/// Identity semantics delegate to the canonical `erly_symbols::Port`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct Port(erly_symbols::Port);

impl Port {
    /// Construct an in-VM `Port` from a canonical `erly_symbols::Port`.
    pub fn new(inner: erly_symbols::Port) -> Self {
        Self(inner)
    }

    /// The canonical port.
    pub fn inner(&self) -> &erly_symbols::Port {
        &self.0
    }

    /// Unwrap to the canonical port.
    pub fn into_inner(self) -> erly_symbols::Port {
        self.0
    }
}

impl From<erly_symbols::Port> for Port {
    fn from(p: erly_symbols::Port) -> Self {
        Self(p)
    }
}

impl From<Port> for erly_symbols::Port {
    fn from(p: Port) -> Self {
        p.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::Arc;

    fn counter_from_words(words: [u32; 3]) -> u64 {
        (u64::from(words[2]) << 32)
            | u64::from(words[1] & REF1_COUNTER_MASK)
            | u64::from(words[0] & REF0_COUNTER_MASK)
    }

    /// Pin OTP 29's exact bit shuffle at every meaningful boundary.
    #[test]
    fn ref_counter_words_match_otp_29_layout() {
        assert_eq!(ref_counter_words(0), [0, 0, 0]);
        assert_eq!(ref_counter_words(1), [1, 0, 0]);
        assert_eq!(ref_counter_words((1 << 18) - 1), [REF0_COUNTER_MASK, 0, 0]);
        assert_eq!(ref_counter_words(1 << 18), [0, 1 << 18, 0]);
        assert_eq!(
            ref_counter_words(u32::MAX as u64),
            [REF0_COUNTER_MASK, REF1_COUNTER_MASK, 0]
        );
        assert_eq!(ref_counter_words(1_u64 << 32), [0, 0, 1]);
        assert_eq!(
            ref_counter_words(u64::MAX),
            [REF0_COUNTER_MASK, REF1_COUNTER_MASK, u32::MAX]
        );
    }

    /// The OTP bit shuffle must preserve every counter bit and never collide.
    #[test]
    fn ref_counter_words_round_trip_boundaries() {
        let counters = [
            0,
            1,
            (1 << 18) - 1,
            1 << 18,
            (1 << 18) + 1,
            u32::MAX as u64,
            1_u64 << 32,
            (1_u64 << 32) + 1,
            u64::MAX - 1,
            u64::MAX,
        ];
        let mut seen = HashSet::new();
        for counter in counters {
            let words = ref_counter_words(counter);
            assert!(
                seen.insert(words),
                "duplicate words for {counter}: {words:?}"
            );
            assert_eq!(counter_from_words(words), counter);
        }
    }

    #[test]
    fn timer_thread_and_magic_markers_do_not_replace_counter_bits() {
        let counter = u64::MAX;
        let timer = ref_counter_words_with_thread_id(counter, u16::MAX);
        assert_eq!(timer[1] & REF1_THREAD_ID_MASK, u32::from(u16::MAX));
        assert_eq!(counter_from_words(timer), counter);

        let magic = magic_ref_counter_words(counter);
        assert_ne!(magic[1] & REF1_MAGIC_MARKER, 0);
        assert_eq!(counter_from_words(magic), counter);
    }

    #[test]
    fn first_ref_is_one_and_exhaustion_never_reuses_zero() {
        use core::sync::atomic::AtomicU64;

        let counter = AtomicU64::new(0);
        assert_eq!(try_next_ref_counter(&counter), Some(1));

        let exhausted = AtomicU64::new(u64::MAX);
        assert_eq!(try_next_ref_counter(&exhausted), None);
        assert_eq!(
            exhausted.load(core::sync::atomic::Ordering::Relaxed),
            u64::MAX
        );
    }

    /// `next_ref_counter` is the single node-wide source: successive draws are
    /// strictly increasing and never repeat. (The cross-space collision
    /// regression lives in `dreamvm-bif-erlang`, where all three minting
    /// surfaces are reachable; this pins the shared source in isolation.)
    #[test]
    fn next_ref_counter_is_strictly_increasing_and_unique() {
        let mut seen = HashSet::new();
        let mut prev = next_ref_counter();
        assert!(seen.insert(prev));
        for _ in 0..10_000 {
            let n = next_ref_counter();
            assert!(n > prev, "next_ref_counter not increasing: {n} <= {prev}");
            assert!(seen.insert(n), "next_ref_counter repeated value {n}");
            prev = n;
        }
    }

    #[test]
    fn concurrent_ref_counter_draws_are_unique_and_nonreusing() {
        use core::sync::atomic::AtomicU64;

        const THREADS: usize = 8;
        const PER_THREAD: usize = 4_096;

        let counter = Arc::new(AtomicU64::new(0));
        let drawers = (0..THREADS)
            .map(|_| {
                let counter = Arc::clone(&counter);
                std::thread::spawn(move || {
                    (0..PER_THREAD)
                        .map(|_| {
                            try_next_ref_counter(&counter)
                                .expect("the bounded test counter cannot exhaust")
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();

        let mut issued = drawers
            .into_iter()
            .flat_map(|thread| thread.join().expect("reference-counter drawer"))
            .collect::<Vec<_>>();
        issued.sort_unstable();

        assert_eq!(issued.len(), THREADS * PER_THREAD);
        assert_eq!(issued.first(), Some(&1));
        assert_eq!(issued.last(), Some(&((THREADS * PER_THREAD) as u64)));
        assert!(
            issued.windows(2).all(|pair| pair[0] + 1 == pair[1]),
            "concurrent draws must cover one gap-free, nonreusing sequence"
        );
    }

    #[test]
    fn ref_counter_fails_before_reusing_an_identity() {
        use core::sync::atomic::AtomicU64;

        let counter = Arc::new(AtomicU64::new(u64::MAX - 1));
        let contenders = (0..8)
            .map(|_| {
                let counter = Arc::clone(&counter);
                std::thread::spawn(move || try_next_ref_counter(&counter))
            })
            .collect::<Vec<_>>();
        let outcomes = contenders
            .into_iter()
            .map(|thread| thread.join().expect("reference-counter contender"))
            .collect::<Vec<_>>();

        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| **outcome == Some(u64::MAX))
                .count(),
            1,
            "exactly one contender may issue the final identity"
        );
        assert_eq!(
            outcomes.iter().filter(|outcome| outcome.is_none()).count(),
            7,
            "all later contenders must observe exhaustion"
        );
        assert_eq!(
            counter.load(core::sync::atomic::Ordering::Relaxed),
            u64::MAX,
            "exhaustion must leave the final issued identity installed"
        );
    }
}
