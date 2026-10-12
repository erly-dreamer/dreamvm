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
    need: Cell<usize>,
}

/// Exact scalar inputs to the scheduler-slot young-capacity predicate.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YoungAllocCapacityFacts {
    cap_words: usize,
    count_words: usize,
    stack_words: usize,
    pressure: bool,
}
impl YoungAllocCapacityFacts {
    /// Installed young-generation word cap, or zero when no cap is active.
    #[must_use]
    pub fn cap_words(self) -> usize {
        self.cap_words
    }

    /// Current young-generation occupied word count.
    #[must_use]
    pub fn count_words(self) -> usize {
        self.count_words
    }

    /// Current logical BEAM stack word count included in capacity checks.
    #[must_use]
    pub fn stack_words(self) -> usize {
        self.stack_words
    }

    /// Whether any earlier capacity check armed pressure in this slot.
    #[must_use]
    pub fn pressure(self) -> bool {
        self.pressure
    }
}

impl YoungAllocCells {
    const fn empty() -> Self {
        Self {
            cap: Cell::new(0),
            count: Cell::new(0),
            stack_words: Cell::new(0),
            pressure: Cell::new(false),
            need: Cell::new(0),
        }
    }
}

thread_local! {
    static YOUNG_ALLOC_STATE: YoungAllocCells = const { YoungAllocCells::empty() };
}

/// One word C BEAM reserves between heap and stack in optimized builds.
pub const STACK_HEAP_RESERVED_WORDS: usize = 1;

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
        state.need.set(0);
    });
}

/// Publish the running process's logical BEAM-stack occupancy.
#[inline]
pub fn set_young_stack_words(words: usize) {
    YOUNG_ALLOC_STATE.with(|state| {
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
    });
}

/// Return the installed process's logical BEAM-stack occupancy.
#[inline]
pub fn young_stack_words() -> usize {
    YOUNG_ALLOC_STATE.with(|state| state.stack_words.get())
}

/// Snapshot the original slot's capacity predicate inputs without mutation.
#[doc(hidden)]
#[inline]
pub fn young_alloc_capacity_facts() -> YoungAllocCapacityFacts {
    YOUNG_ALLOC_STATE.with(|state| YoungAllocCapacityFacts {
        cap_words: state.cap.get(),
        count_words: state.count.get(),
        stack_words: state.stack_words.get(),
        pressure: state.pressure.get(),
    })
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
        state.need.set(0);
    });
}

/// Whether the running process has crossed its young-generation soft cap.
#[inline]
pub fn young_alloc_pressure() -> bool {
    YOUNG_ALLOC_STATE.with(|state| state.pressure.get())
}

/// Check whether the running process has room for more BEAM heap words.
///
/// A failed check records the largest reservation requested in this slot and
/// sets the pressure flag for the scheduler's owner-side collection.
#[inline]
pub fn request_young_capacity(words: usize) -> bool {
    YOUNG_ALLOC_STATE.with(|state| {
        let cap = state.cap.get();
        if cap == 0 {
            return true;
        }
        let non_heap_need = state
            .stack_words
            .get()
            .saturating_add(words)
            .saturating_add(STACK_HEAP_RESERVED_WORDS);
        if state.count.get().saturating_add(non_heap_need) <= cap {
            return true;
        }
        state.need.set(state.need.get().max(non_heap_need));
        state.pressure.set(true);
        false
    })
}

/// Consume the current slot's largest pending heap reservation.
#[inline]
pub fn take_young_capacity_request() -> Option<usize> {
    let words = YOUNG_ALLOC_STATE.with(|state| state.need.replace(0));
    (words != 0).then_some(words)
}
