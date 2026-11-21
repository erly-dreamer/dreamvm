//! The heap words OTP's process dictionary allocates, for `call_memory`.
//!
//! OTP keeps the dictionary's `{Key, Value}` tuples and bucket lists on the
//! process heap, in a linear-hash table (`erl_process_dict.c`); DREAM keeps its
//! entries outside the heap. `call_memory` reports heap words, so each
//! dictionary operation charges the words OTP's would allocate. The table's
//! geometry follows every `put/2` and `erase/1` at the cost of a few integer
//! operations; which bucket each key is in, and so the words, is worked out only
//! while the process has a `call_memory` profile running.

use dreamvm_core_actor::{ColdSuspendedState, PdictShape};
use dreamvm_core_heap::etf_wire::{is_otp_immediate_term, otp_pdict_hash};
use dreamvm_core_word::RawWord;

use crate::interp::InterpTurnEnv;

/// `erts_pd_initial_size`, OTP's default (erl_init.c).
const INITIAL_SIZE: u32 = 8;

/// `pd_hash_value_to_ix`.
fn index(shape: &PdictShape, hash: u64) -> u32 {
    let high = (hash & u64::from(shape.size_mask)) as u32;
    if high >= shape.used_slots {
        (hash & u64::from(shape.size_mask >> 1)) as u32
    } else {
        high
    }
}

/// How many of `hashes` the bucket at `pos` holds.
fn bucket_len(shape: &PdictShape, hashes: &[u64], pos: u32) -> u64 {
    hashes.iter().filter(|&&h| index(shape, h) == pos).count() as u64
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

fn cold_shape<'e>(env: &'e mut InterpTurnEnv<'_, '_>) -> &'e mut ColdSuspendedState {
    crate::beam_ops::ensure_cold_state(env.cold_suspended)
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
    let mut shape = cold_shape(env).pdict_shape;
    if shape.used_slots == 0 {
        shape = PdictShape {
            used_slots: INITIAL_SIZE,
            size_mask: INITIAL_SIZE * 2 - 1,
            split_position: 0,
        };
    }
    if existing && is_otp_immediate_term(value) {
        cold_shape(env).pdict_shape = shape;
        return;
    }
    let mut hashes = profiled_hashes(env);
    let mut words = 0;
    if let Some(hashes) = hashes.as_mut() {
        let hash = key_hash(env, key);
        let len = bucket_len(&shape, hashes, index(&shape, hash));
        words += match (existing, len) {
            (true, 1) | (false, 0) => 3,
            (false, 1) => 3 + 4,
            _ => 3 + 2,
        };
        if !existing {
            hashes.push(hash);
        }
    }
    let elements = cold_shape(env).process_dict.len() as u32 + u32::from(!existing);
    if !existing && shape.used_slots <= elements {
        words += grow(&mut shape, hashes.as_deref());
    }
    cold_shape(env).pdict_shape = shape;
    charge(env, words);
}

/// `grow`: splits buckets, rebuilding the list of each it splits.
fn grow(shape: &mut PdictShape, hashes: Option<&[u64]>) -> u64 {
    let steps = ((shape.used_slots / 4) & 0xF).max(1);
    let mut home_size = shape.used_slots - shape.split_position;
    let mut words = 0;
    for _ in 0..steps {
        if shape.split_position == home_size {
            home_size *= 2;
            shape.size_mask = home_size * 2 - 1;
            shape.split_position = 0;
        }
        if let Some(hashes) = hashes {
            let len = bucket_len(shape, hashes, shape.split_position);
            if len >= 2 {
                words += 2 * len;
            }
        }
        shape.split_position += 1;
        shape.used_slots += 1;
    }
    words
}

/// `pd_hash_erase` of a key the dictionary holds when `found`, before DREAM
/// removes it: removing allocates nothing, but the `shrink` that may follow
/// joins buckets into new lists.
pub(crate) fn charge_erase(env: &mut InterpTurnEnv<'_, '_>, key: RawWord, found: bool) {
    let mut shape = cold_shape(env).pdict_shape;
    if shape.used_slots == 0 {
        return;
    }
    let mut hashes = profiled_hashes(env);
    if found && let Some(hashes) = hashes.as_mut() {
        let hash = key_hash(env, key);
        if let Some(at) = hashes.iter().position(|&h| h == hash) {
            hashes.swap_remove(at);
        }
    }
    let elements = cold_shape(env).process_dict.len() as u32 - u32::from(found);
    let mut words = 0;
    if shape.used_slots > INITIAL_SIZE && shape.used_slots / 2 > elements {
        words = shrink(&mut shape, hashes.as_deref());
    }
    cold_shape(env).pdict_shape = shape;
    charge(env, words);
}

/// `shrink`: joins each top bucket into its partner, consing a new list.
fn shrink(shape: &mut PdictShape, hashes: Option<&[u64]>) -> u64 {
    let range = shape.used_slots;
    let mut steps = range * 3 / 10;
    if range - steps < INITIAL_SIZE {
        steps = range - INITIAL_SIZE;
    }
    let mut words = 0;
    for _ in 0..steps {
        if shape.split_position == 0 {
            shape.size_mask = shape.used_slots - 1;
            shape.split_position = shape.used_slots / 2;
        }
        shape.split_position -= 1;
        if let Some(hashes) = hashes {
            let hi = bucket_len(shape, hashes, shape.used_slots - 1);
            let lo = bucket_len(shape, hashes, shape.split_position);
            words += match (lo, hi) {
                (0, _) | (_, 0) => 0,
                (1, 1) => 4,
                (1, _) | (_, 1) => 2,
                (_, n) => 2 * n,
            };
        }
        shape.used_slots -= 1;
    }
    words
}

/// `erase/0`: OTP returns the dictionary's own tuples in a fresh list and drops
/// the table, where DREAM builds `dream_words` for the list and its tuples.
pub(crate) fn charge_erase_all(env: &mut InterpTurnEnv<'_, '_>, elements: usize, dream_words: u64) {
    let profiled = env
        .cold_suspended
        .as_deref()
        .is_some_and(|c| !c.call_memory_cursors.is_empty());
    if let Some(cold) = env.cold_suspended.as_deref_mut() {
        cold.pdict_shape = PdictShape::default();
    }
    if profiled {
        env.heap
            .adjust_allocated_words(2 * elements as i64 - dream_words as i64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> PdictShape {
        PdictShape {
            used_slots: INITIAL_SIZE,
            size_mask: INITIAL_SIZE * 2 - 1,
            split_position: 0,
        }
    }

    #[test]
    fn grow_rebuilds_only_split_lists() {
        // Keys 0 and 8 share bucket 0 of 8; growing splits bucket 0 first.
        let mut shape = fresh();
        let hashes = [0, 8, 1, 2, 3, 4, 5, 6];
        assert_eq!(grow(&mut shape, Some(&hashes)), 2 * 2);
        assert_eq!((shape.used_slots, shape.split_position), (10, 2));
        assert_eq!(index(&shape, 8), 8);
    }

    #[test]
    fn shrink_reverses_grow() {
        let mut shape = fresh();
        grow(&mut shape, None);
        assert_eq!(shrink(&mut shape, None), 0);
        assert_eq!(shape.used_slots, INITIAL_SIZE);
        assert_eq!(shape.split_position, 0);
    }
}
