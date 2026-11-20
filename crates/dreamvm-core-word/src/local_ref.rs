//! The id authority for local references.
//!
//! Every producer of a local reference id (`make_ref/0`, monitors, timers, aliases,
//! call tags, host and NIF `make_ref`) draws from [`alloc_ref_id`], so ids are unique
//! within the OS process and therefore within every VM in it. OTP guarantees the same
//! per node with one counter per scheduler (`erts_sched_make_ref_in_array` in
//! `erl_bif_unique.h`) plus a shared `global_reference` counter for other threads
//! (`make_ref_in_array` in `erl_bif_unique.c`). DREAM gets the same property without
//! a shared atomic on the scheduler path: each thread takes blocks of ids from one
//! process-wide counter and hands them out locally.

use core::cell::Cell;
use core::sync::atomic::{AtomicU64, Ordering};

/// Ids stay below `2^54`, so a plain reference prints as three 18-bit parts and
/// `list_to_ref/1` reads it back. Alias and ETS-table flags live above that range.
pub const REF_ID_LIMIT: u64 = 1 << 54;

/// Ids a thread takes from the process-wide counter at a time.
const BLOCK: u64 = 1 << 12;

/// The next unclaimed block. Id `0` is never issued.
static NEXT_BLOCK: AtomicU64 = AtomicU64::new(BLOCK);

thread_local! {
    /// `(next, end)` of this thread's current block; `next == end` means empty.
    static BLOCK_RANGE: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// Returns a fresh local reference id, unique within the OS process.
#[inline]
#[must_use]
pub fn alloc_ref_id() -> u64 {
    BLOCK_RANGE.with(|range| {
        let (next, end) = range.get();
        if next < end {
            range.set((next + 1, end));
            return next;
        }
        let start = claim_block();
        range.set((start + 1, start + BLOCK));
        start
    })
}

#[cold]
fn claim_block() -> u64 {
    let start = NEXT_BLOCK.fetch_add(BLOCK, Ordering::Relaxed);
    // At a billion references per second the id space lasts more than half a year
    // of uptime; running out is an implementation limit, not a recoverable state.
    assert!(start < REF_ID_LIMIT, "local reference id space exhausted");
    start
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn ids_are_unique_and_printable_across_threads_and_blocks() {
        let per_thread = (BLOCK * 3 + 17) as usize;
        let handles: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(move || {
                    (0..per_thread).map(|_| alloc_ref_id()).collect::<Vec<_>>()
                })
            })
            .collect();
        let mut seen = HashSet::new();
        for handle in handles {
            for id in handle.join().unwrap() {
                assert!(id != 0 && id < REF_ID_LIMIT);
                assert!(seen.insert(id), "duplicate reference id {id}");
            }
        }
        assert_eq!(seen.len(), per_thread * 8);
    }
}
