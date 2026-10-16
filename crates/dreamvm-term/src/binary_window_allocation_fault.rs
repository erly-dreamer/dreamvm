//! One caller-thread refusal at an actual binary-window normalization reserve.
//! This module and both call sites are absent from ordinary builds.

use std::cell::Cell;

thread_local! {
    // None is unarmed; false is armed; true means the one reserve was refused.
    static FAULT: Cell<Option<bool>> = const { Cell::new(None) };
}

struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        FAULT.with(|fault| fault.set(None));
    }
}

/// Refuse the next nonempty binary-window normalization reserve in `run`.
///
/// The scope is caller-thread local, rejects nesting, and resets on unwind.
/// The returned count is zero if no normalization allocation was attempted,
/// and one if that actual reserve was refused before entering the byte visitor.
/// This diagnostic does not affect ordinary byte lending or other allocations.
///
/// # Panics
/// Panics if another normalization-refusal scope is already active on this thread.
#[doc(hidden)]
pub fn with_binary_window_normalization_allocation_failure<R>(
    run: impl FnOnce() -> R,
) -> (R, usize) {
    FAULT.with(|fault| {
        assert!(
            fault.get().is_none(),
            "normalization refusal scopes cannot nest"
        );
        fault.set(Some(false));
    });
    let _reset = Reset;
    let result = run();
    let hits = FAULT.with(|fault| usize::from(fault.get() == Some(true)));
    (result, hits)
}

pub(crate) fn refuse_normalization_reserve(len: usize) -> bool {
    len != 0
        && FAULT.with(|fault| {
            if fault.get() == Some(false) {
                fault.set(Some(true));
                true
            } else {
                false
            }
        })
}
