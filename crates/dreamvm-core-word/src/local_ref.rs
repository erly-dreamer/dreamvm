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

/// OTP's `MAX_REFERENCE`: a node's own references keep their first reference
/// number below `2^18`. Its decoder and `list_to_ref/1` reject a larger one.
pub const MAX_REFERENCE: u32 = 1 << 18;

/// The three OTP reference numbers of a local reference, lowest first, as the
/// external format and `ref_to_list/1` carry them.
///
/// A local reference is its header `payload` and its 64-bit body `word1`, where
/// the [`alloc_ref_id`] id and its alias and table flags live. The low 18 bits
/// of `word1` are the first number, the next 32 the second, and its top 14 bits
/// with `payload` above them the third, so the numbers order as `(payload,
/// word1)` do and [`local_ref_from_numbers`] reads them back.
#[inline]
#[must_use]
pub const fn local_ref_numbers(payload: u64, word1: u64) -> [u32; 3] {
    [
        (word1 & (MAX_REFERENCE as u64 - 1)) as u32,
        (word1 >> 18) as u32,
        ((word1 >> 50) as u32) | ((payload as u32) << 14),
    ]
}

/// The header payload and body word of the local reference with OTP reference
/// `numbers` (see [`local_ref_numbers`]), or `None` when the first number is not
/// below [`MAX_REFERENCE`].
#[inline]
#[must_use]
pub const fn local_ref_from_numbers(numbers: [u32; 3]) -> Option<(u64, u64)> {
    let [n0, n1, n2] = numbers;
    if n0 >= MAX_REFERENCE {
        return None;
    }
    let word1 = (n0 as u64) | ((n1 as u64) << 18) | (((n2 & 0x3FFF) as u64) << 50);
    Some(((n2 >> 14) as u64, word1))
}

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
    fn reference_numbers_follow_otp_and_read_back() {
        // ref_to_list(make_ref()) on OTP: the first number stays below 2^18.
        for (payload, word1) in [
            (0, 0),
            (0, 1),
            (0, (1 << 54) - 1),
            (0, (1 << 62) | 5),
            (3, 7),
        ] {
            let numbers = local_ref_numbers(payload, word1);
            assert!(numbers[0] < MAX_REFERENCE);
            assert_eq!(local_ref_from_numbers(numbers), Some((payload, word1)));
        }
        assert_eq!(local_ref_numbers(0, (5 << 50) | (9 << 18) | 3), [3, 9, 5]);
        assert_eq!(local_ref_from_numbers([MAX_REFERENCE, 0, 0]), None);
        // Numbers order as (payload, word1) do.
        let key = |n: [u32; 3]| (n[2], n[1], n[0]);
        assert!(key(local_ref_numbers(0, u64::MAX)) < key(local_ref_numbers(1, 0)));
        assert!(key(local_ref_numbers(0, 1 << 18)) > key(local_ref_numbers(0, (1 << 18) - 1)));
    }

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
