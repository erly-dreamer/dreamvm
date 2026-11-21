//! The heap words OTP's process dictionary allocates, for `call_memory`.
//!
//! OTP keeps the dictionary's `{Key, Value}` tuples and bucket lists on the
//! process heap, in a linear-hash table (`erl_process_dict.c`); DREAM keeps its
//! entries outside the heap. `call_memory` reports heap words, so each
//! dictionary operation charges the words OTP's would allocate.
//!
//! The table's size cannot be rebuilt from the keys when a profile starts:
//! `put/2` grows it once it holds as many keys as slots, but `erase/1` shrinks
//! it only below half (`pd_hash_put`, `pd_hash_erase`), so it depends on the
//! history. Every `put/2` of a new key and every `erase/1` therefore keeps
//! `usedSlots`, the one number the rest of the geometry follows from; which
//! bucket each key is in, and so the words, is worked out only while the
//! process has a `call_memory` profile.

use dreamvm_core_heap::etf_wire::{is_otp_immediate_term, otp_pdict_hash};
use dreamvm_core_word::RawWord;

use crate::interp::InterpTurnEnv;

/// `erts_pd_initial_size`, OTP's default (erl_init.c).
const INITIAL_SIZE: u32 = 8;

/// OTP's table geometry at `used` slots: `homeSize` is the power of two the
/// split is working through, so `sizeMask` is `2 * homeSize - 1` and
/// `splitPosition` is `used - homeSize`.
fn home_size(used: u32) -> u32 {
    1 << (u32::BITS - 1 - used.leading_zeros())
}

/// `pd_hash_value_to_ix` at `used` slots.
fn index(used: u32, hash: u64) -> u32 {
    let mask = u64::from(2 * home_size(used) - 1);
    let high = (hash & mask) as u32;
    if high >= used {
        (hash & (mask >> 1)) as u32
    } else {
        high
    }
}

/// How many of `hashes` the bucket at `pos` holds at `used` slots.
fn bucket_len(used: u32, hashes: &[u64], pos: u32) -> u64 {
    hashes.iter().filter(|&&h| index(used, h) == pos).count() as u64
}

/// The dictionary's keys' hashes, when a `call_memory` profile needs the words.
fn profiled_hashes(env: &InterpTurnEnv<'_, '_>) -> Option<Vec<u64>> {
    let cold = env.cold_suspended.as_deref()?;
    if cold.call_memory_cursors.is_empty() {
        return None;
    }
    Some(
        cold.process_dict
            .iter()
            .map(|&(key, _)| key_hash(env, key))
            .collect(),
    )
}

fn key_hash(env: &InterpTurnEnv<'_, '_>, key: RawWord) -> u64 {
    env.heap
        .with_turn_read(key, |read, _| otp_pdict_hash(read, key))
        .unwrap_or(0)
}

fn charge(env: &mut InterpTurnEnv<'_, '_>, words: u64) {
    if words != 0 {
        env.heap.adjust_allocated_words(words as i64);
    }
}

fn store_used(env: &mut InterpTurnEnv<'_, '_>, used: u32) {
    crate::beam_ops::ensure_cold_state(env.cold_suspended).pdict_used_slots = used;
}

/// `pd_hash_put` (erl_process_dict.c) of `key`, which the dictionary holds
/// already when `existing`, before DREAM stores it: the new `{Key, Value}`
/// tuple, a cons cell for each bucket it joins or starts, and the lists `grow`
/// rebuilds. An immediate value replaces an existing one in place.
pub(crate) fn charge_put(
    env: &mut InterpTurnEnv<'_, '_>,
    key: RawWord,
    value: RawWord,
    existing: bool,
) {
    let cold = env.cold_suspended.as_deref();
    let elements = cold.map_or(0, |c| c.process_dict.len()) as u32;
    let mut used = cold.map_or(0, |c| c.pdict_used_slots).max(INITIAL_SIZE);
    let new_key = !existing;
    let profiled = cold.is_some_and(|c| !c.call_memory_cursors.is_empty());
    if !profiled {
        // Only the table size: OTP grows it once it holds as many keys as slots.
        if new_key && used <= elements + 1 {
            used = grow(used, None).0;
        }
        store_used(env, used);
        return;
    }
    if existing && is_otp_immediate_term(value) {
        store_used(env, used);
        return;
    }
    let mut hashes = profiled_hashes(env).unwrap_or_default();
    let hash = key_hash(env, key);
    let mut words = match (existing, bucket_len(used, &hashes, index(used, hash))) {
        (true, 1) | (false, 0) => 3,
        (false, 1) => 3 + 4,
        _ => 3 + 2,
    };
    if new_key {
        hashes.push(hash);
        if used <= elements + 1 {
            let (grown, grow_words) = grow(used, Some(&hashes));
            used = grown;
            words += grow_words;
        }
    }
    store_used(env, used);
    charge(env, words);
}

/// `grow`: splits buckets, rebuilding the list of each it splits. Returns the
/// new slot count and, with `hashes`, the words allocated.
fn grow(mut used: u32, hashes: Option<&[u64]>) -> (u32, u64) {
    let steps = ((used / 4) & 0xF).max(1);
    let mut words = 0;
    for _ in 0..steps {
        if let Some(hashes) = hashes {
            let len = bucket_len(used, hashes, used - home_size(used));
            if len >= 2 {
                words += 2 * len;
            }
        }
        used += 1;
    }
    (used, words)
}

/// `pd_hash_erase` of a key the dictionary holds when `found`, before DREAM
/// removes it: removing allocates nothing, but the `shrink` that may follow
/// joins buckets into new lists.
pub(crate) fn charge_erase(env: &mut InterpTurnEnv<'_, '_>, key: RawWord, found: bool) {
    let Some(cold) = env.cold_suspended.as_deref() else {
        return;
    };
    let used = cold.pdict_used_slots;
    if used == 0 {
        return;
    }
    let elements = cold.process_dict.len() as u32 - u32::from(found);
    if !(used > INITIAL_SIZE && used / 2 > elements) {
        return;
    }
    let mut hashes = profiled_hashes(env);
    if found && let Some(hashes) = hashes.as_mut() {
        let hash = key_hash(env, key);
        if let Some(at) = hashes.iter().position(|&h| h == hash) {
            hashes.swap_remove(at);
        }
    }
    let (used, words) = shrink(used, hashes.as_deref());
    store_used(env, used);
    charge(env, words);
}

/// `shrink`: joins each top bucket into its partner, consing a new list.
fn shrink(mut used: u32, hashes: Option<&[u64]>) -> (u32, u64) {
    let mut steps = used * 3 / 10;
    if used - steps < INITIAL_SIZE {
        steps = used - INITIAL_SIZE;
    }
    let mut words = 0;
    for _ in 0..steps {
        if let Some(hashes) = hashes {
            // The partner of the top slot: at a power of two the split restarts
            // from the middle.
            let split = match used - home_size(used) {
                0 => used / 2,
                split => split,
            };
            let hi = bucket_len(used, hashes, used - 1);
            let lo = bucket_len(used, hashes, split - 1);
            words += match (lo, hi) {
                (0, _) | (_, 0) => 0,
                (1, 1) => 4,
                (1, _) | (_, 1) => 2,
                (_, n) => 2 * n,
            };
        }
        used -= 1;
    }
    (used, words)
}

/// `erase/0`: OTP returns the dictionary's own tuples in a fresh list and drops
/// the table, where DREAM builds `dream_words` for the list and its tuples.
pub(crate) fn charge_erase_all(env: &mut InterpTurnEnv<'_, '_>, elements: usize, dream_words: u64) {
    let Some(cold) = env.cold_suspended.as_deref_mut() else {
        return;
    };
    cold.pdict_used_slots = 0;
    if !cold.call_memory_cursors.is_empty() {
        env.heap
            .adjust_allocated_words(2 * elements as i64 - dream_words as i64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_follows_the_slot_count() {
        assert_eq!(home_size(8), 8);
        assert_eq!(home_size(15), 8);
        assert_eq!(home_size(16), 16);
        // At 10 slots buckets 0 and 1 have split into 8 and 9; bucket 2 has not.
        assert_eq!(index(10, 8), 8);
        assert_eq!(index(10, 9), 9);
        assert_eq!(index(10, 10), 2);
    }

    #[test]
    fn grow_rebuilds_only_split_lists() {
        // Keys 0 and 8 share bucket 0 of 8; growing splits bucket 0 first.
        let hashes = [0, 8, 1, 2, 3, 4, 5, 6];
        assert_eq!(grow(8, Some(&hashes)), (10, 2 * 2));
    }

    #[test]
    fn shrink_reverses_grow() {
        let (grown, _) = grow(8, None);
        assert_eq!(shrink(grown, None), (INITIAL_SIZE, 0));
        // Shrinking past a power of two joins the top slot into the middle one.
        assert_eq!(shrink(16, Some(&[15, 7])), (12, 4));
    }
}
