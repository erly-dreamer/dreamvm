//! Scheduler-slot heap and stack pressure accounting.
//!
//! B5 owns allocations in `RegionSetOwner`. This thread-local record carries
//! only the current slot's soft limit and pending capacity request; it does
//! not own a region, term, or root.

use std::cell::Cell;

struct YoungAllocCells {
    cap: Cell<usize>,
    count: Cell<usize>,
    stack_words: Cell<usize>,
    pressure: Cell<bool>,
    need: Cell<Option<YoungCapacityRequest>>,
}

impl YoungAllocCells {
    const fn empty() -> Self {
        Self {
            cap: Cell::new(0),
            count: Cell::new(0),
            stack_words: Cell::new(0),
            pressure: Cell::new(false),
            need: Cell::new(None),
        }
    }
}

thread_local! {
    static YOUNG_ALLOC_STATE: YoungAllocCells = const { YoungAllocCells::empty() };
}

struct CapacityRequest {
    non_heap_need: usize,
    fits: bool,
}

#[inline]
const fn capacity_request(
    cap: usize,
    occupied: usize,
    stack_words: usize,
    words: usize,
) -> CapacityRequest {
    let non_heap_need = stack_words
        .saturating_add(words)
        .saturating_add(STACK_HEAP_RESERVED_WORDS);
    CapacityRequest {
        non_heap_need,
        fits: cap == 0 || occupied.saturating_add(non_heap_need) <= cap,
    }
}

/// Logical bytecode/GC reservation for the pinned no-frame-pointer JIT.
///
/// OTP `erl_vm.h` defines `S_RESERVED = CP_SIZE + S_REDZONE`. The selected
/// reference uses one continuation word and a three-word native redzone.
/// This is a compatibility quantity, not Rust allocation or stack safety.
pub const STACK_HEAP_RESERVED_WORDS: usize = 4;

/// Original additional words and combined reservation from one slot's checks.
///
/// `additional_words` is OTP GC_TEST's heap plus future-stack need, before
/// adding its guard. `reserved_words` also retains the requesting stack.
/// Keeping both prevents a later stopped stack from being subtracted from a
/// different request. Neither scalar grants root or allocation authority.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YoungCapacityRequest {
    additional_words: usize,
    reserved_words: usize,
}

impl YoungCapacityRequest {
    #[doc(hidden)]
    pub const fn additional_words(self) -> usize {
        self.additional_words
    }

    #[doc(hidden)]
    pub const fn reserved_words(self) -> usize {
        self.reserved_words
    }
}

/// Immutable young-heap facts captured from the active process slot.
///
/// Runtime consumers may retain this value only while they keep the original
/// slot loan and do not cross a yield, collection, or owner transfer. The
/// fields are private so callers cannot construct capacity authority from
/// unrelated heap state.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct YoungCapacitySnapshot {
    cap_words: usize,
    occupied_words: usize,
    base_stack_words: usize,
    pressure: bool,
}

impl YoungCapacitySnapshot {
    /// Configured young-heap capacity, or zero when capacity is unlimited.
    #[doc(hidden)]
    pub const fn cap_words(self) -> usize {
        self.cap_words
    }

    /// Heap occupancy captured with this snapshot.
    #[doc(hidden)]
    pub const fn occupied_words(self) -> usize {
        self.occupied_words
    }

    /// Logical stack occupancy before the selected loop frame.
    #[doc(hidden)]
    pub const fn base_stack_words(self) -> usize {
        self.base_stack_words
    }

    /// Sticky allocation-pressure state captured with this snapshot.
    #[doc(hidden)]
    pub const fn pressure(self) -> bool {
        self.pressure
    }

    /// Whether an allocation request fits using the canonical saturating
    /// arithmetic, without changing the slot's pending request or pressure.
    #[must_use]
    #[inline]
    pub const fn request_fits(self, words: usize) -> bool {
        capacity_request(
            self.cap_words,
            self.occupied_words,
            self.base_stack_words,
            words,
        )
        .fits
    }
}

/// Borrowed handle to the current thread's scheduler-slot allocation cells.
///
/// Allows a caller that holds one slot loan across many heap checks or
/// allocations to update the active slot's counters without repeating TLS
/// lookups. Cannot outlive `with_young_alloc_slot`.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct YoungAllocSlot<'a>(&'a YoungAllocCells);

impl YoungAllocSlot<'_> {
    /// Capture capacity facts for this slot.
    #[doc(hidden)]
    #[inline]
    pub fn snapshot_capacity(self, excluded_frame_words: usize) -> Option<YoungCapacitySnapshot> {
        let state = self.0;
        Some(YoungCapacitySnapshot {
            cap_words: state.cap.get(),
            occupied_words: state.count.get(),
            base_stack_words: state.stack_words.get().checked_sub(excluded_frame_words)?,
            pressure: state.pressure.get(),
        })
    }

    /// Advance the current checked-build interval's occupancy by `words`.
    #[doc(hidden)]
    #[inline]
    pub fn commit_words(self, words: usize) {
        let state = self.0;
        let occupied = state.count.get().saturating_add(words);
        state.count.set(occupied);
        if !capacity_request(state.cap.get(), occupied, state.stack_words.get(), 0).fits {
            state.pressure.set(true);
        }
    }

    /// Publish the running process's logical BEAM-stack occupancy.
    #[doc(hidden)]
    #[inline]
    pub fn set_stack_words(self, words: usize) {
        let state = self.0;
        let previous = state.stack_words.replace(words);
        if words > previous {
            let cap = state.cap.get();
            if cap != 0
                && state
                    .count
                    .get()
                    .saturating_add(words)
                    .saturating_add(STACK_HEAP_RESERVED_WORDS)
                    > cap
            {
                state.pressure.set(true);
            }
        }
    }

    /// Return the installed process's logical BEAM-stack occupancy.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn stack_words(self) -> usize {
        self.0.stack_words.get()
    }

    /// Whether the running process has crossed its young-generation soft cap.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn pressure(self) -> bool {
        self.0.pressure.get()
    }

    /// Check whether this slot has room for `words` additional BEAM heap words.
    #[doc(hidden)]
    #[inline]
    pub fn request_capacity(self, words: usize) -> bool {
        let state = self.0;
        let cap = state.cap.get();
        let request = capacity_request(cap, state.count.get(), state.stack_words.get(), words);
        if request.fits {
            return true;
        }
        let previous = state.need.get();
        state.need.set(Some(YoungCapacityRequest {
            additional_words: words.max(previous.map_or(0, |request| request.additional_words)),
            reserved_words: request
                .non_heap_need
                .max(previous.map_or(0, |request| request.reserved_words)),
        }));
        state.pressure.set(true);
        false
    }
}

/// Borrow the current thread's [`YoungAllocSlot`] across a dispatch loop.
#[doc(hidden)]
#[inline]
pub fn with_young_alloc_slot<R>(f: impl FnOnce(YoungAllocSlot<'_>) -> R) -> R {
    YOUNG_ALLOC_STATE.with(|state| f(YoungAllocSlot(state)))
}

/// Capture capacity facts for one active process slot.
///
/// `excluded_frame_words` is the exact physical extent of a retained frame
/// belonging to the selected native interval. The returned base stack is the
/// same stack extent ordinary allocation would see before that frame opens.
/// The subtraction is checked so stale frame geometry fails closed.
#[doc(hidden)]
#[inline]
pub fn snapshot_young_capacity(excluded_frame_words: usize) -> Option<YoungCapacitySnapshot> {
    with_young_alloc_slot(|slot| slot.snapshot_capacity(excluded_frame_words))
}

/// Publish the running process's young-generation soft cap and occupancy.
#[inline]
pub fn set_young_alloc_cap(cap: usize, occupied: usize) {
    YOUNG_ALLOC_STATE.with(|state| {
        state.cap.set(cap);
        state.count.set(occupied);
        state.stack_words.set(0);
        state
            .pressure
            .set(cap != 0 && occupied.saturating_add(STACK_HEAP_RESERVED_WORDS) > cap);
        state.need.set(None);
    });
}

/// Refresh occupancy at the start of one exclusive checked-build interval.
///
/// The running destination supplies its own heap's qualified observation.
/// Existing stack, pressure and pending reservation remain installed. Ordinary
/// heap construction must not call this through ambient process state.
#[doc(hidden)]
#[inline]
pub fn refresh_young_alloc_occupancy(occupied: usize) {
    YOUNG_ALLOC_STATE.with(|state| {
        state.count.set(occupied);
        if !capacity_request(state.cap.get(), occupied, state.stack_words.get(), 0).fits {
            state.pressure.set(true);
        }
    });
}

/// Advance the current checked-build interval after its original publication.
///
/// `words` is the complete additional quantity of that same sealed plan. This
/// updates the existing slot budget, not a cumulative construction census.
#[doc(hidden)]
#[inline]
pub fn commit_young_alloc_words(words: usize) {
    with_young_alloc_slot(|slot| slot.commit_words(words));
}

/// Publish the running process's logical BEAM-stack occupancy.
#[inline]
pub fn set_young_stack_words(words: usize) {
    with_young_alloc_slot(|slot| slot.set_stack_words(words));
}

/// Return the installed process's logical BEAM-stack occupancy.
#[inline]
pub fn young_stack_words() -> usize {
    with_young_alloc_slot(|slot| slot.stack_words())
}

/// Return native stack words that fit without another capacity request.
#[doc(hidden)]
#[inline]
pub fn young_native_stack_limit() -> usize {
    YOUNG_ALLOC_STATE.with(|state| {
        let cap = state.cap.get();
        if cap == 0 {
            return usize::MAX;
        }
        cap.saturating_sub(
            state
                .count
                .get()
                .saturating_add(state.stack_words.get())
                .saturating_add(STACK_HEAP_RESERVED_WORDS),
        )
    })
}

/// Clear the young-generation soft cap and pressure flag on context exit.
#[inline]
pub fn clear_young_alloc_cap() {
    YOUNG_ALLOC_STATE.with(|state| {
        state.cap.set(0);
        state.count.set(0);
        state.stack_words.set(0);
        state.pressure.set(false);
        state.need.set(None);
    });
}

/// Whether the running process has crossed its young-generation soft cap.
#[inline]
pub fn young_alloc_pressure() -> bool {
    with_young_alloc_slot(|slot| slot.pressure())
}

/// Check whether the running process has room for more BEAM heap words.
///
/// A failed check records the largest reservation requested in this slot and
/// sets the pressure flag for the scheduler's owner-side collection.
#[inline]
pub fn request_young_capacity(words: usize) -> bool {
    with_young_alloc_slot(|slot| slot.request_capacity(words))
}

/// Consume the current slot's largest pending heap reservation.
#[inline]
pub fn take_young_capacity_request() -> Option<YoungCapacityRequest> {
    YOUNG_ALLOC_STATE.with(|state| state.need.replace(None))
}

#[cfg(test)]
mod tests {
    use super::YoungCapacitySnapshot;

    #[test]
    fn snapshot_request_matches_canonical_saturating_capacity_order() {
        let fits = YoungCapacitySnapshot {
            cap_words: 14,
            occupied_words: 5,
            base_stack_words: 3,
            pressure: false,
        };
        assert!(fits.request_fits(2));
        assert!(!fits.request_fits(3));

        let unlimited = YoungCapacitySnapshot {
            cap_words: 0,
            occupied_words: usize::MAX,
            base_stack_words: usize::MAX,
            pressure: true,
        };
        assert!(unlimited.request_fits(usize::MAX));

        let saturated = YoungCapacitySnapshot {
            cap_words: usize::MAX,
            occupied_words: usize::MAX - 1,
            base_stack_words: usize::MAX,
            pressure: false,
        };
        assert!(saturated.request_fits(0));
    }

    #[test]
    fn request_and_snapshot_share_fit_and_failure_side_effects() {
        super::clear_young_alloc_cap();
        super::set_young_alloc_cap(14, 5);
        super::set_young_stack_words(3);
        let snapshot = super::snapshot_young_capacity(0).expect("base stack fits");

        assert!(snapshot.request_fits(2));
        assert!(super::request_young_capacity(2));
        assert!(!super::request_young_capacity(3));
        let request = super::take_young_capacity_request().unwrap();
        assert_eq!(request.reserved_words(), 10);
        assert_eq!(request.additional_words(), 3);
        assert!(super::young_alloc_pressure());

        // Pressure is sticky, while an individual request still uses the
        // exact fit predicate and can succeed after an earlier refusal.
        assert!(!snapshot.pressure());
        assert!(super::request_young_capacity(0));
        assert!(super::young_alloc_pressure());
        super::clear_young_alloc_cap();
    }

    #[test]
    fn original_request_keeps_additional_need_when_the_stack_changes() {
        super::set_young_alloc_cap(14, 5);
        super::set_young_stack_words(8);
        assert!(!super::request_young_capacity(100));
        super::set_young_stack_words(1);
        assert!(!super::request_young_capacity(50));
        let request = super::take_young_capacity_request().unwrap();
        assert_eq!(request.additional_words(), 100);
        assert_eq!(request.reserved_words(), 112);
        assert_eq!(super::take_young_capacity_request(), None);
        super::clear_young_alloc_cap();
    }

    #[test]
    fn checked_build_refresh_and_commit_preserve_original_capacity_debt() {
        super::set_young_alloc_cap(14, 5);
        super::set_young_stack_words(3);
        assert!(!super::request_young_capacity(100));
        super::refresh_young_alloc_occupancy(1);
        super::commit_young_alloc_words(4);
        let snapshot = super::snapshot_young_capacity(0).unwrap();
        assert_eq!(snapshot.occupied_words(), 5);
        assert_eq!(snapshot.base_stack_words(), 3);
        assert_eq!(snapshot.cap_words(), 14);
        assert!(snapshot.pressure());
        assert!(super::request_young_capacity(2));
        assert!(!super::request_young_capacity(3));
        let request = super::take_young_capacity_request().unwrap();
        assert_eq!(request.additional_words(), 100);
        assert_eq!(request.reserved_words(), 107);
        super::clear_young_alloc_cap();
    }

    #[test]
    fn young_alloc_slot_matches_tls_free_functions() {
        super::clear_young_alloc_cap();
        super::set_young_stack_words(0);

        super::with_young_alloc_slot(|slot| {
            assert_eq!(slot.stack_words(), 0);
            assert!(!slot.pressure());
            assert_eq!(slot.snapshot_capacity(0), super::snapshot_young_capacity(0));
            assert!(slot.request_capacity(32));

            slot.set_stack_words(12);
            assert_eq!(slot.stack_words(), 12);
            assert_eq!(super::young_stack_words(), 12);

            slot.commit_words(24);
            assert!(!slot.pressure());
            assert_eq!(slot.pressure(), super::young_alloc_pressure());
        });

        super::set_young_stack_words(0);
        super::set_young_alloc_cap(100, 0);
        super::with_young_alloc_slot(|slot| {
            let expected = super::snapshot_young_capacity(10);
            assert_eq!(slot.snapshot_capacity(10), expected);
            slot.commit_words(90);
            let snap = slot.snapshot_capacity(0).unwrap();
            assert_eq!(Some(snap), super::snapshot_young_capacity(0));
            assert_eq!(snap.cap_words(), 100);
            assert_eq!(snap.occupied_words(), 90);
            assert!(!snap.pressure());
            assert!(snap.request_fits(6));
            assert!(!snap.request_fits(7));

            assert!(!slot.request_capacity(500));
            assert!(slot.pressure());
            assert!(super::young_alloc_pressure());
            assert!(slot.snapshot_capacity(0).unwrap().pressure());
        });

        super::set_young_stack_words(0);
        super::clear_young_alloc_cap();
    }
}
