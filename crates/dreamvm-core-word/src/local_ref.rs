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

/// Returns the 64-bit VM-minted reference ID when `hdr` is an unshifted
/// `HDR_LOCAL_REF` (`flags == 0 && payload == 0`, matching [`crate::RawWord::local_ref_header`]).
///
/// Rejects references whose header carries upper OTP reference bits (`payload != 0`,
/// such as `list_to_ref/1` or `binary_to_term/1` inputs with `n2 >= 2^14`), so a
/// distinct 82-bit reference can never alias a VM-minted monitor, alias, timer,
/// ETS table, or trace-session handle.
#[inline(always)]
#[must_use]
pub const fn decode_vm_local_ref_id(hdr: u64, word1: u64) -> Option<u64> {
    if hdr == crate::RawWord::local_ref_header().0 {
        Some(word1)
    } else {
        None
    }
}

/// Returns `(payload, word1)` for any `HDR_LOCAL_REF` header (`flags == 0`),
/// preserving all 82 bits of OTP's three-word local reference identity.
#[inline(always)]
#[must_use]
pub const fn decode_local_ref_parts(hdr: u64, word1: u64) -> Option<(u32, u64)> {
    if (hdr & 0x7FFF) == crate::HDR_LOCAL_REF {
        let payload = hdr >> 15;
        if payload < (1 << 18) {
            return Some((payload as u32, word1));
        }
    }
    None
}

/// Ids a thread takes from the process-wide counter at a time.
const BLOCK: u64 = 1 << 12;

/// The next unclaimed block. Id `0` is never issued.
static NEXT_BLOCK: AtomicU64 = AtomicU64::new(BLOCK);

/// Monotonic floor advanced when restoring a snapshot (`advance_ref_id_past`),
/// ensuring even pre-existing threads discard cached `BLOCK_RANGE` entries below `min_next`.
static MIN_REF_ID_FLOOR: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// `(next, end)` of this thread's current block; `next == end` means empty.
    static BLOCK_RANGE: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// Returns the current upper-bound watermark of claimed local reference IDs.
///
/// Any local reference ID issued before this call is strictly `< current_ref_id_watermark()`.
/// The watermark advances in blocks of 4096 IDs.
#[inline]
#[must_use]
pub fn current_ref_id_watermark() -> u64 {
    NEXT_BLOCK.load(Ordering::Acquire)
}

/// Advances the process-wide local reference generator past `min_next` so every
/// subsequent [`alloc_ref_id`] on any thread returns an ID `>= min_next`.
///
/// # Panics
///
/// Panics if `min_next` exceeds `REF_ID_LIMIT - 4096`, the start of the last
/// allocatable block.
pub fn advance_ref_id_past(min_next: u64) {
    if min_next == 0 {
        return;
    }
    let aligned = (min_next.saturating_add(BLOCK - 1) & !(BLOCK - 1)).max(BLOCK);
    assert!(
        aligned < REF_ID_LIMIT,
        "reference id watermark exceeds local reference id space"
    );
    MIN_REF_ID_FLOOR.fetch_max(min_next, Ordering::AcqRel);
    NEXT_BLOCK.fetch_max(aligned, Ordering::AcqRel);
    BLOCK_RANGE.with(|range| {
        let (next, end) = range.get();
        if next < min_next || end <= min_next {
            range.set((0, 0));
        }
    });
}

/// Returns a fresh local reference id, unique within the OS process.
///
/// # Panics
///
/// Panics when the local reference ID space is exhausted.
#[inline]
#[must_use]
pub fn alloc_ref_id() -> u64 {
    let floor = MIN_REF_ID_FLOOR.load(Ordering::Relaxed);
    BLOCK_RANGE.with(|range| {
        let (next, end) = range.get();
        if next < end && next >= floor {
            range.set((next + 1, end));
            return next;
        }
        let (start, end) = claim_block(&NEXT_BLOCK, floor);
        range.set((start + 1, end));
        start
    })
}

#[cold]
fn claim_block(cursor: &AtomicU64, floor: u64) -> (u64, u64) {
    // A restore may publish its floor before advancing the block cursor.
    let floor_block = floor & !(BLOCK - 1);
    let previous = cursor
        .try_update(Ordering::AcqRel, Ordering::Acquire, |next| {
            let start = next.max(floor_block);
            (start < REF_ID_LIMIT).then_some(start + BLOCK)
        })
        .expect("local reference id space exhausted");
    let start = previous.max(floor_block);
    // Clipping the start leaves the exclusive end of the claimed block intact.
    (start.max(floor), start + BLOCK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn claims_do_not_overlap_when_the_floor_is_published_first() {
        let cursor = AtomicU64::new(BLOCK);
        let floor = 3 * BLOCK + 1;
        let (first, end) = claim_block(&cursor, floor);
        let (second, _) = claim_block(&cursor, floor);
        assert_eq!(first, floor);
        assert_eq!(end, second, "clipped block overlaps its neighbor");
    }

    #[test]
    fn advancing_the_floor_discards_cached_ids_on_other_threads() {
        let ready = std::sync::Barrier::new(3);
        let advanced = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            let mint = || {
                let cached = alloc_ref_id();
                ready.wait();
                advanced.wait();
                let fresh = alloc_ref_id();
                let next = alloc_ref_id();
                (cached, fresh, next)
            };
            let first = scope.spawn(mint);
            let second = scope.spawn(mint);
            ready.wait();
            let floor = current_ref_id_watermark() + 1;
            advance_ref_id_past(floor);
            advanced.wait();
            let (cached_a, fresh_a, next_a) = first.join().unwrap();
            let (cached_b, fresh_b, next_b) = second.join().unwrap();
            assert!(cached_a < floor && cached_b < floor);
            let aligned = (floor + BLOCK - 1) & !(BLOCK - 1);
            assert!(fresh_a >= aligned && fresh_b >= aligned);
            assert_eq!(fresh_a % BLOCK, 0);
            assert_eq!(fresh_b % BLOCK, 0);
            assert_ne!(fresh_a, fresh_b);
            assert_eq!(next_a, fresh_a + 1);
            assert_eq!(next_b, fresh_b + 1);
        });
    }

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
    fn decode_helpers_reject_forged_upper_payload_for_vm_handles() {
        let vm_hdr = crate::RawWord::local_ref_header().0;
        let forged_hdr = crate::HeaderWord::new(crate::HeaderSubtag::LocalRef, 0, 1).0;
        let alias_word1 = (1_u64 << 63) | 42;
        assert_eq!(
            decode_vm_local_ref_id(vm_hdr, alias_word1),
            Some(alias_word1)
        );
        assert_eq!(decode_vm_local_ref_id(forged_hdr, alias_word1), None);
        assert_eq!(
            decode_local_ref_parts(vm_hdr, alias_word1),
            Some((0, alias_word1))
        );
        assert_eq!(
            decode_local_ref_parts(forged_hdr, alias_word1),
            Some((1, alias_word1))
        );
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
