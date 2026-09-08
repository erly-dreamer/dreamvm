//! Map opcodes: `get_map_elements`, `has_map_fields`, `put_map_assoc`,
//! `put_map_exact`.
//!
//! These are self-contained: each evaluates a source map operand, walks the
//! compact flat map, and
//! either advances, branches to `fail`, or -- when `fail` is
//! [`Label::NO_FAIL`] -- returns an exception directly as `Err`. None of them
//! route through the `raise_exc!` catch/try machinery or mutate the loop's
//! active-module binding, so they extract cleanly. `is_map` lives with the
//! other type-test guards in [`super::guards`].

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_ir::{Label, Operand, Register};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use smallvec::SmallVec;

#[cfg(all(
    feature = "test-observability",
    not(feature = "term-heap-kernel-migration")
))]
use crate::map_update_observation::{
    MapUpdateBackend, MapUpdateOperation, MapUpdateSource, begin_map_update_observation,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::{
    ActiveExecutionModule as DreamModule, InterpError, ProcessImpl, SchedulingPolicy, eval_operand,
    resolve_label, store_register,
};

/// Find one flat-map key without assuming its stored order is still current.
///
/// The binary-search arm keeps the common path logarithmic, but validates the
/// candidate with BEAM exact equality. A miss falls back to an exact-equality
/// scan, bounded by the 32-entry flat-map limit, because existing order can
/// become stale when a retained internal identity changes its visible node
/// incarnation. VM authority is validated at ingress and routing seams, not by
/// map-key equality.
#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn flat_map_position(entries: &[(Term, Term)], key: &Term) -> Option<usize> {
    if let Ok(index) = entries.binary_search_by(|(candidate, _)| candidate.cmp(key))
        && &entries[index].0 == key
    {
        return Some(index);
    }
    entries.iter().position(|(candidate, _)| candidate == key)
}

/// Compare update keys in the physical order selected by OTP's loader.
///
/// `beam_load_map_key_sort` orders two atoms by their runtime atom-table
/// index. Every other pair uses exact term ordering. The distinction matters
/// for the first missing key reported by `put_map_exact`, even though general
/// BEAM term comparison orders atoms by name.
#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn otp_flatmap_update_key_cmp(left: &Term, right: &Term) -> std::cmp::Ordering {
    left.cmp_otp_loader_map_key(right)
}

/// Return the execution order for one validated map-update pair list.
///
/// OTP sorts a multi-pair list only when every key is literal. The validator
/// permits a register key only for the single-pair form. Stable sorting keeps
/// input order among equal keys, so malformed constructed IR still contains
/// duplicate updates by applying the rightmost value last.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn otp_map_update_pair_order<P: SchedulingPolicy>(
    process: &ProcessImpl<P>,
    module: &DreamModule,
    pairs: &[(Operand, Operand)],
) -> Result<SmallVec<[usize; 8]>, InterpError> {
    let mut order: SmallVec<[usize; 8]> = (0..pairs.len()).collect();
    if pairs.len() <= 1
        || !pairs
            .iter()
            .all(|(key, _)| matches!(key, Operand::Literal(_)))
    {
        return Ok(order);
    }

    let keys: SmallVec<[Term; 8]> = pairs
        .iter()
        .map(|(key, _)| eval_operand(key, process, module))
        .collect::<Result<_, _>>()?;
    order.sort_by(|left, right| otp_flatmap_update_key_cmp(&keys[*left], &keys[*right]));
    Ok(order)
}

/// Whether the effective rightmost updates preserve every source value word.
///
/// Validated BEAM map-update lists have unique keys. The reverse duplicate
/// scan is bounded containment for directly constructed malformed IR and
/// ensures its final rightmost value controls the no-op decision.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn hamt_updates_preserve_existing_words<'a>(
    updates: &[(Term, Term)],
    mut existing_value: impl FnMut(&Term) -> Option<&'a Term>,
) -> bool {
    updates
        .iter()
        .enumerate()
        .rev()
        .all(|(index, (key, value))| {
            if updates[index + 1..]
                .iter()
                .any(|(later_key, _)| later_key == key)
            {
                return true;
            }
            existing_value(key).is_some_and(|existing| existing.has_same_tagged_word(value))
        })
}

/// get_map_elements {fail, src, pairs} -- ordered map lookup with sequential
/// binding. Each `(key, dst)` is resolved and published before the next pair;
/// a later miss therefore preserves the earlier writes. On a non-map src or a
/// missing key with a real `fail` label, branch; with [`Label::NO_FAIL`], raise
/// `badmatch` from the original map source.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn get_map_elements<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
    pairs: &[(Operand, Register)],
) -> Result<(), InterpError> {
    let map_val = eval_operand(src, process, module)?;
    match map_val.view() {
        ReprView::Map(sm) => {
            // Flat map (<=32 entries): binary fast path with a bounded exact
            // fallback for lifecycle-stale ordering.
            let entries = sm.as_slice();
            return get_map_elements_sequential(process, module, fail, pairs, &map_val, |key| {
                flat_map_position(entries, key).map(|idx| entries[idx].1.clone())
            });
        }
        ReprView::HamtMap(hamt) => {
            // Large map (>32 entries): HAMT -- use O(log n) direct key lookup
            // rather than extracting and sorting all entries O(n log n).
            // Opcode key sets are typically tiny (1-3 keys), so a loop of
            // get() calls is far cheaper than a full sort.
            return get_map_elements_sequential(process, module, fail, pairs, &map_val, |key| {
                hamt.get(key).cloned()
            });
        }
        _ => {
            // src is not a map -- branch to fail or raise badmatch.
            if fail == Label::NO_FAIL {
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badmatch_no_interner(map_val),
                ));
            } else {
                process.ip = resolve_label(module, fail)?;
            }
        }
    }
    Ok(())
}

/// Shared ordered publication path for both map representations.
///
/// OTP's `get_map_elements` publishes each matched value immediately. A later
/// miss branches or raises with those writes intact. `map_val` is the source
/// captured before the first destination write, so a valid source/destination
/// alias cannot change the map used for later lookups or `badmatch`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn get_map_elements_sequential<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    pairs: &[(Operand, Register)],
    map_val: &Term,
    mut lookup: impl FnMut(&Term) -> Option<Term>,
) -> Result<(), InterpError> {
    for (key_op, dst) in pairs {
        let key = eval_operand(key_op, process, module)?;
        match lookup(&key) {
            Some(value) => store_register(*dst, value, process)?,
            None => {
                if fail == Label::NO_FAIL {
                    return Err(InterpError::Exception(
                        dreamvm_error::Exception::badmatch_no_interner(map_val.clone()),
                    ));
                }
                process.ip = resolve_label(module, fail)?;
                return Ok(());
            }
        }
    }
    process.ip += 1;
    Ok(())
}

/// has_map_fields {fail, src, keys} -- guard that every key is present.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn has_map_fields<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
    keys: &[Operand],
) -> Result<(), InterpError> {
    let map_val = eval_operand(src, process, module)?;
    match map_val.view() {
        ReprView::Map(sm) => {
            // Flat map: validate the binary candidate by equality and fall
            // back to the bounded exact scan when stored order is stale.
            let entries = sm.as_slice();
            let mut all_found = true;
            for key_op in keys {
                let key = eval_operand(key_op, process, module)?;
                if flat_map_position(entries, &key).is_none() {
                    all_found = false;
                    break;
                }
            }
            if all_found {
                process.ip += 1;
            } else if fail == Label::NO_FAIL {
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badmatch_no_interner(map_val),
                ));
            } else {
                process.ip = resolve_label(module, fail)?;
            }
        }
        ReprView::HamtMap(hamt) => {
            // Large map: HAMT -- O(log n) direct contains check per key;
            // no full-map sort needed.
            let mut all_found = true;
            for key_op in keys {
                let key = eval_operand(key_op, process, module)?;
                if !hamt.contains_key(&key) {
                    all_found = false;
                    break;
                }
            }
            if all_found {
                process.ip += 1;
            } else if fail == Label::NO_FAIL {
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badmatch_no_interner(map_val),
                ));
            } else {
                process.ip = resolve_label(module, fail)?;
            }
        }
        _ => {
            if fail == Label::NO_FAIL {
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badmatch_no_interner(map_val),
                ));
            } else {
                process.ip = resolve_label(module, fail)?;
            }
        }
    }
    Ok(())
}

/// put_map_assoc {fail, src, dst, pairs} -- insert/update map keys.
///
/// Builds a new map from src with each (key, val) pair merged in
/// (insert if absent, overwrite if present).
///
/// OTP source: erts/emulator/beam/emu/ops.tab put_map_assoc ->
/// i_put_map_assoc; erts_maps_put in erl_map.c.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn put_map_assoc<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
    dst: Register,
    pairs: &[(Operand, Operand)],
) -> Result<(), InterpError> {
    let src_val = eval_operand(src, process, module)?;
    match src_val.view() {
        ReprView::Map(sm) => {
            // Preserve the stored position of an existing key. A retained
            // identity can make the flat map's visible order stale after a
            // node-incarnation change, and OTP preserves that enumeration.
            let entries = sm.as_slice();
            #[cfg(feature = "test-observability")]
            let observation = begin_map_update_observation(
                MapUpdateBackend::Interpreter,
                MapUpdateOperation::Assoc,
                MapUpdateSource::Flat,
                entries.len(),
                pairs.len(),
            );
            let mut replacements: SmallVec<[Option<Term>; 32]> = std::iter::repeat_with(|| None)
                .take(entries.len())
                .collect();
            #[cfg(feature = "test-observability")]
            if replacements.spilled() {
                observation.record_scratch(
                    1,
                    replacements
                        .capacity()
                        .saturating_mul(std::mem::size_of::<Option<Term>>()),
                );
            }
            let mut insertions: SmallVec<[(Term, Term); 8]> = SmallVec::with_capacity(pairs.len());
            #[cfg(feature = "test-observability")]
            if insertions.spilled() {
                observation.record_scratch(
                    1,
                    insertions
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(Term, Term)>()),
                );
            }
            let pair_order = otp_map_update_pair_order(process, module, pairs)?;
            for pair_index in pair_order {
                let (k_op, v_op) = &pairs[pair_index];
                let k = eval_operand(k_op, process, module)?;
                let v = eval_operand(v_op, process, module)?;
                if let Some(index) = flat_map_position(entries, &k) {
                    replacements[index] = Some(v);
                } else {
                    insertions.push((k, v));
                }
            }

            // Stable sorting groups duplicate inserted keys in source order, so
            // replacing the prior value below retains the final update.
            insertions.sort_by(|(left, _), (right, _)| left.cmp(right));
            let mut unique_insertions: SmallVec<[(Term, Term); 8]> =
                SmallVec::with_capacity(insertions.len());
            #[cfg(feature = "test-observability")]
            if unique_insertions.spilled() {
                observation.record_scratch(
                    1,
                    unique_insertions
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(Term, Term)>()),
                );
            }
            for (key, value) in insertions {
                if let Some((prior_key, prior_value)) = unique_insertions.last_mut()
                    && prior_key == &key
                {
                    *prior_value = value;
                } else {
                    unique_insertions.push((key, value));
                }
            }

            if unique_insertions.is_empty()
                && replacements.iter().enumerate().all(|(index, replacement)| {
                    replacement
                        .as_ref()
                        .is_none_or(|value| entries[index].1.has_same_tagged_word(value))
                })
            {
                store_register(dst, src_val.clone(), process)?;
                process.ip += 1;
                #[cfg(feature = "test-observability")]
                observation.complete();
                return Ok(());
            }

            // Locate each absent key against the original stored order. The
            // bounded scan preserves lifecycle-stale enumeration; carrying the
            // positions into one final pass avoids shifting the output for each
            // insertion.
            let mut positioned: SmallVec<[(usize, Term, Term); 8]> =
                SmallVec::with_capacity(unique_insertions.len());
            #[cfg(feature = "test-observability")]
            if positioned.spilled() {
                observation.record_scratch(
                    1,
                    positioned
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(usize, Term, Term)>()),
                );
            }
            for (key, value) in unique_insertions {
                let index = entries
                    .iter()
                    .position(|(candidate, _)| candidate > &key)
                    .unwrap_or(entries.len());
                positioned.push((index, key, value));
            }

            let mut merged = Vec::with_capacity(entries.len() + positioned.len());
            #[cfg(feature = "test-observability")]
            observation.record_output_builder(
                usize::from(merged.capacity() != 0),
                merged
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(Term, Term)>()),
            );
            #[cfg(feature = "test-observability")]
            observation.record_logical_source_entry_clones(entries.len());
            let mut positioned = positioned.into_iter().peekable();
            for (index, (key, value)) in entries.iter().enumerate() {
                while positioned
                    .peek()
                    .is_some_and(|(insert_at, _, _)| *insert_at == index)
                {
                    let (_, key, value) = positioned.next().expect("peeked insertion");
                    merged.push((key, value));
                }
                merged.push((
                    key.clone(),
                    replacements[index].take().unwrap_or_else(|| value.clone()),
                ));
            }
            merged.extend(positioned.map(|(_, key, value)| (key, value)));

            let new_map = Term::map_from_preserved_pairs(merged);
            store_register(dst, new_map, process)?;
            process.ip += 1;
            #[cfg(feature = "test-observability")]
            observation.complete();
        }
        ReprView::HamtMap(hamt) => {
            // Large map: HAMT -- each insert is O(log n); no sort or rebuild
            // required. The term service structurally shares the source's
            // already-detached interiors and applies the updates.
            //
            // Off-heap ONLY the freshly-inserted key/value (`copy_into` into an
            // off-heap arena), not the whole map. A HamtMap is structurally
            // shared, so every interior must be the heap-independent `Box`-RAII
            // form (C1.6, design 9.9.2) -- but the cloned source entries already
            // are, so re-off-heaping the whole map per update (the old
            // `Term::hamt_map`) was an O(n) deep copy on every O(log n) insert:
            // quadratic time + an O(n)-per-update allocation flood on a map
            // updated in a loop (an `erl_eval` bindings map threaded through a
            // long body balloons to GBs). `hamt_map_with_updates` structurally
            // shares the valid source and accepts only detached new pairs.
            #[cfg(feature = "test-observability")]
            let observation = begin_map_update_observation(
                MapUpdateBackend::Interpreter,
                MapUpdateOperation::Assoc,
                MapUpdateSource::Hamt,
                hamt.len(),
                pairs.len(),
            );
            let mut updates = Vec::with_capacity(pairs.len());
            #[cfg(feature = "test-observability")]
            observation.record_scratch(
                usize::from(updates.capacity() != 0),
                updates
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(Term, Term)>()),
            );
            let pair_order = otp_map_update_pair_order(process, module, pairs)?;
            for pair_index in pair_order {
                let (k_op, v_op) = &pairs[pair_index];
                let k = eval_operand(k_op, process, module)?;
                let v = eval_operand(v_op, process, module)?;
                updates.push((k, v));
            }
            if hamt_updates_preserve_existing_words(&updates, |key| hamt.get(key)) {
                store_register(dst, src_val.clone(), process)?;
                process.ip += 1;
                #[cfg(feature = "test-observability")]
                observation.complete();
                return Ok(());
            }
            let updates = updates.into_iter().map(|(key, value)| {
                (
                    dreamvm_term::OffHeapTerm::detach(&key),
                    dreamvm_term::OffHeapTerm::detach(&value),
                )
            });
            let new_map = src_val
                .hamt_map_with_updates(updates)
                .expect("matched HAMT map");
            store_register(dst, new_map, process)?;
            process.ip += 1;
            #[cfg(feature = "test-observability")]
            observation.complete();
        }
        _ => {
            #[cfg(feature = "test-observability")]
            let observation = begin_map_update_observation(
                MapUpdateBackend::Interpreter,
                MapUpdateOperation::Assoc,
                MapUpdateSource::NonMap,
                0,
                pairs.len(),
            );
            // src is not a map: `Map#{K => V}` on a non-map raises
            // `{badmap, Map}`, NOT badarg. OTP `erts_maps_put`/the map_assoc
            // path sets `p->fvalue = map` then raises BADMAP (erl_map.c).
            if fail == Label::NO_FAIL {
                #[cfg(feature = "test-observability")]
                observation.fail();
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badmap_no_interner(src_val),
                ));
            } else {
                process.ip = resolve_label(module, fail)?;
                #[cfg(feature = "test-observability")]
                observation.fail();
            }
        }
    }
    Ok(())
}

/// put_map_exact {fail, src, dst, pairs} -- update existing keys only.
///
/// Like put_map_assoc but each key must already exist in src. If any key is
/// absent, branch to fail (or raise badkey if NO_FAIL).
///
/// OTP source: erts/emulator/beam/emu/ops.tab put_map_exact ->
/// sorted_put_map_exact; erts_maps_update in erl_map.c.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn put_map_exact<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
    dst: Register,
    pairs: &[(Operand, Operand)],
) -> Result<(), InterpError> {
    let src_val = eval_operand(src, process, module)?;
    match src_val.view() {
        ReprView::Map(sm) => {
            // Validate all keys against the original map first (no partial
            // writes), retaining exact positions so update preserves stored
            // enumeration even when visible ordering is lifecycle-stale.
            let entries = sm.as_slice();
            #[cfg(feature = "test-observability")]
            let observation = begin_map_update_observation(
                MapUpdateBackend::Interpreter,
                MapUpdateOperation::Exact,
                MapUpdateSource::Flat,
                entries.len(),
                pairs.len(),
            );
            let mut resolved: Vec<(usize, Term)> = Vec::with_capacity(pairs.len());
            #[cfg(feature = "test-observability")]
            observation.record_scratch(
                usize::from(resolved.capacity() != 0),
                resolved
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(usize, Term)>()),
            );
            let mut missing_key: Option<Term> = None;
            let pair_order = otp_map_update_pair_order(process, module, pairs)?;
            for pair_index in pair_order {
                let (k_op, v_op) = &pairs[pair_index];
                let k = eval_operand(k_op, process, module)?;
                let v = eval_operand(v_op, process, module)?;
                if let Some(index) = flat_map_position(entries, &k) {
                    resolved.push((index, v));
                } else {
                    missing_key = Some(k);
                    break;
                }
            }
            if let Some(key) = missing_key {
                if fail == Label::NO_FAIL {
                    #[cfg(feature = "test-observability")]
                    observation.fail();
                    // badkey: the reason carries the MISSING KEY, not the map.
                    // OTP `erts_maps_update` sets `p->fvalue = key` then raises
                    // BADKEY (erl_map.c:2249-2250 / maps_update_3).
                    return Err(InterpError::Exception(
                        dreamvm_error::Exception::badkey_no_interner(key),
                    ));
                }
                process.ip = resolve_label(module, fail)?;
                #[cfg(feature = "test-observability")]
                observation.fail();
            } else {
                let unchanged = resolved.iter().enumerate().rev().all(
                    |(resolved_index, (entry_index, value))| {
                        if resolved[resolved_index + 1..]
                            .iter()
                            .any(|(later_index, _)| later_index == entry_index)
                        {
                            true
                        } else {
                            entries[*entry_index].1.has_same_tagged_word(value)
                        }
                    },
                );
                if unchanged {
                    store_register(dst, src_val.clone(), process)?;
                    process.ip += 1;
                    #[cfg(feature = "test-observability")]
                    observation.complete();
                    return Ok(());
                }

                let mut merged = entries.to_vec();
                #[cfg(feature = "test-observability")]
                observation.record_output_builder(
                    usize::from(merged.capacity() != 0),
                    merged
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(Term, Term)>()),
                );
                #[cfg(feature = "test-observability")]
                observation.record_logical_source_entry_clones(entries.len());
                for (index, value) in resolved {
                    merged[index].1 = value;
                }
                let new_map = Term::map_from_preserved_pairs(merged);
                store_register(dst, new_map, process)?;
                process.ip += 1;
                #[cfg(feature = "test-observability")]
                observation.complete();
            }
        }
        ReprView::HamtMap(hamt) => {
            // Large map: validate all keys exist first (all-or-nothing semantics),
            // then apply updates via O(log n) HAMT insert rather than sorting.
            #[cfg(feature = "test-observability")]
            let observation = begin_map_update_observation(
                MapUpdateBackend::Interpreter,
                MapUpdateOperation::Exact,
                MapUpdateSource::Hamt,
                hamt.len(),
                pairs.len(),
            );
            let mut resolved: Vec<(Term, Term)> = Vec::with_capacity(pairs.len());
            #[cfg(feature = "test-observability")]
            observation.record_scratch(
                usize::from(resolved.capacity() != 0),
                resolved
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(Term, Term)>()),
            );
            let mut missing_key: Option<Term> = None;
            let pair_order = otp_map_update_pair_order(process, module, pairs)?;
            for pair_index in pair_order {
                let (k_op, v_op) = &pairs[pair_index];
                let k = eval_operand(k_op, process, module)?;
                let v = eval_operand(v_op, process, module)?;
                if hamt.contains_key(&k) {
                    resolved.push((k, v));
                } else {
                    missing_key = Some(k);
                    break;
                }
            }
            if let Some(key) = missing_key {
                if fail == Label::NO_FAIL {
                    #[cfg(feature = "test-observability")]
                    observation.fail();
                    // badkey carries the missing KEY (OTP erts_maps_update).
                    return Err(InterpError::Exception(
                        dreamvm_error::Exception::badkey_no_interner(key),
                    ));
                }
                process.ip = resolve_label(module, fail)?;
                #[cfg(feature = "test-observability")]
                observation.fail();
            } else {
                if hamt_updates_preserve_existing_words(&resolved, |key| hamt.get(key)) {
                    store_register(dst, src_val.clone(), process)?;
                    process.ip += 1;
                    #[cfg(feature = "test-observability")]
                    observation.complete();
                    return Ok(());
                }

                // Off-heap ONLY the freshly-inserted pairs, not the whole map
                // (the cloned source's interiors are already off-heap). See
                // `put_map_assoc`'s HAMT arm: re-off-heaping the whole map per
                // update was an O(n) deep copy on every O(log n) insert --
                // quadratic time + an allocation flood on a loop-updated map.
                let updates = resolved.into_iter().map(|(k, v)| {
                    (
                        dreamvm_term::OffHeapTerm::detach(&k),
                        dreamvm_term::OffHeapTerm::detach(&v),
                    )
                });
                let new_map = src_val
                    .hamt_map_with_updates(updates)
                    .expect("matched HAMT map");
                store_register(dst, new_map, process)?;
                process.ip += 1;
                #[cfg(feature = "test-observability")]
                observation.complete();
            }
        }
        _ => {
            #[cfg(feature = "test-observability")]
            let observation = begin_map_update_observation(
                MapUpdateBackend::Interpreter,
                MapUpdateOperation::Exact,
                MapUpdateSource::NonMap,
                0,
                pairs.len(),
            );
            // src is not a map: `Map#{K := V}` on a non-map raises
            // `{badmap, Map}`, NOT badarg. OTP `erts_maps_update`'s caller
            // (`maps_update_3` / the put_map_exact op) sets `fvalue = map`
            // then raises BADMAP for a non-map src (erl_map.c:2241-2243).
            if fail == Label::NO_FAIL {
                #[cfg(feature = "test-observability")]
                observation.fail();
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badmap_no_interner(src_val),
                ));
            } else {
                process.ip = resolve_label(module, fail)?;
                #[cfg(feature = "test-observability")]
                observation.fail();
            }
        }
    }
    Ok(())
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    //! Unit tests for the HAMT map opcode arms.
    //!
    //! These focus on the direct-HAMT-lookup path (>32-entry maps) since the
    //! sorted-Vec path for small maps is exercised by the oracle / integration
    //! tests.  The goal is regression coverage on the sort-path -> direct-lookup
    //! migration: a bug that accidentally re-introduces a sort would still pass
    //! correctness-wise, but these tests confirm the right values are returned,
    //! GetMapElements publishes matches sequentially, and exact updates remain
    //! all-or-nothing.

    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_code_server::CodeServer;
    use dreamvm_ir::{DreamModule, Label, Operand, PortableModuleAtomImage, Register};
    use dreamvm_term::{ReprOwned, ReprView, SortedMap, Term, VmIdentityDomain};

    use crate::dispatch::maps::{
        flat_map_position, get_map_elements, has_map_fields, otp_flatmap_update_key_cmp,
        put_map_assoc, put_map_exact,
    };
    use crate::{ActiveExecutionModule, ExecutionModuleOwner, Process};

    /// Build a minimal `DreamModule` with no instructions and no label offsets.
    /// Sufficient for the happy-path tests (which never call `resolve_label`).
    fn empty_module() -> ActiveExecutionModule {
        let atom = "test".parse::<erly_symbols::Atom>().unwrap();
        let atom_image =
            PortableModuleAtomImage::new(vec![atom.clone()]).expect("unique test atom image");
        let name = atom_image
            .locus_of(&atom)
            .expect("module atom belongs to its image");
        let module = DreamModule::with_defaults(
            atom_image,
            name,
            vec![],
            vec![],
            dreamvm_ir::LabelOffsets::new(),
        );
        let atoms = Arc::new(AtomTable::default());
        let activated = CodeServer::new(VmIdentityDomain::new(), Arc::clone(&atoms))
            .activate_default_direct(Arc::new(module))
            .expect("empty test module activates in its exact VM");
        ActiveExecutionModule::new(ExecutionModuleOwner::activated(activated))
    }

    /// Install one dynamic test value in the process register bank so opcode
    /// tests exercise the same runtime operand authority as loaded code.
    fn operand(process: &mut Process, term: Term) -> Operand {
        let index = u16::try_from(process.x_regs.len()).expect("test register fits the X bank");
        process.x_regs.push(term);
        Operand::Register(Register::X(index))
    }

    /// Build a bare `Process` with X-registers initialised to `Nil`.
    fn make_proc() -> Process {
        let pid = dreamvm_term::VmIdentityDomain::new()
            .mint_pid(0, 0)
            .expect("test pid");
        Process::new(pid)
    }

    /// Build a `Term` that is `Repr::HamtMap` with `n` integer key-value pairs
    /// `(i, i*10)` for `i` in `0..n`. `n` must be > 32 to guarantee HamtMap.
    fn large_hamt(n: i64) -> Term {
        assert!(n > 32, "must exceed MAP_SMALL_MAP_LIMIT");
        let pairs: Vec<(Term, Term)> = (0..n).map(|i| (Term::int(i), Term::int(i * 10))).collect();
        Term::map_from_pairs(pairs)
    }

    #[derive(Clone, Copy)]
    enum UpdateOperation {
        Assoc,
        Exact,
    }

    fn map_with_compound_zero_value(hamt: bool) -> Term {
        let entry_count = if hamt { 33 } else { 2 };
        Term::map_from_pairs(
            (0..entry_count)
                .map(|key| {
                    let value = if key == 0 {
                        Term::cons(Term::int(7), Term::nil())
                    } else {
                        Term::int(key * 10)
                    };
                    (Term::int(key), value)
                })
                .collect(),
        )
    }

    fn zero_value(map: &Term) -> Term {
        match map.view() {
            ReprView::Map(entries) => entries
                .as_slice()
                .iter()
                .find_map(|(key, value)| (key == &Term::int(0)).then(|| value.clone()))
                .expect("flat map has key zero"),
            ReprView::HamtMap(hamt) => hamt.get(&Term::int(0)).cloned().expect("HAMT has key zero"),
            other => panic!("expected map, got {other:?}"),
        }
    }

    fn run_update(source: &Term, key: i64, values: &[Term], operation: UpdateOperation) -> Term {
        let mut proc = make_proc();
        proc.x_regs[1] = source.clone();
        proc.x_regs[15] = Term::int(key);
        let pairs: Vec<_> = values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                let register = Register::X(u16::try_from(index + 2).expect("test register"));
                proc.x_regs[index + 2] = value.clone();
                (
                    Operand::Register(Register::X(15)),
                    Operand::Register(register),
                )
            })
            .collect();
        let module = empty_module();
        match operation {
            UpdateOperation::Assoc => put_map_assoc(
                &mut proc,
                &module,
                Label::NO_FAIL,
                &Operand::Register(Register::X(1)),
                Register::X(0),
                &pairs,
            ),
            UpdateOperation::Exact => put_map_exact(
                &mut proc,
                &module,
                Label::NO_FAIL,
                &Operand::Register(Register::X(1)),
                Register::X(0),
                &pairs,
            ),
        }
        .expect("map update succeeds");
        proc.x_regs[0].clone()
    }

    /// Verify the result is a HamtMap (not silently downgraded to SortedMap).
    fn assert_is_hamt(t: &Term) {
        assert!(
            matches!(t.view(), ReprView::HamtMap(_)),
            "expected HamtMap, got {:?}",
            t
        );
    }

    #[test]
    fn loader_update_order_prefers_integer_before_equal_float() {
        assert_eq!(
            otp_flatmap_update_key_cmp(&Term::int(42), &Term::float(42.0)),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn loader_update_order_uses_runtime_atom_indices() {
        let suffix = std::process::id();
        let lexically_later = Term::atom(
            format!("zz_map_update_runtime_order_{suffix}")
                .parse()
                .expect("valid atom"),
        );
        let lexically_earlier = Term::atom(
            format!("aa_map_update_runtime_order_{suffix}")
                .parse()
                .expect("valid atom"),
        );
        assert_eq!(
            lexically_later.cmp(&lexically_earlier),
            std::cmp::Ordering::Greater
        );
        let (ReprView::Atom(later), ReprView::Atom(earlier)) =
            (lexically_later.view(), lexically_earlier.view())
        else {
            panic!("atom constructors must return atoms");
        };
        assert!(later.index() < earlier.index());
        assert_eq!(
            otp_flatmap_update_key_cmp(&lexically_later, &lexically_earlier),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn flat_lookup_uses_beam_equality_across_domains() {
        let first = dreamvm_term::VmIdentityDomain::new();
        let second = dreamvm_term::VmIdentityDomain::new();
        let first_pid = Term::pid(first.mint_pid(7, 0).expect("first test pid"));
        let second_pid = Term::pid(second.mint_pid(7, 0).expect("second test pid"));
        assert_eq!(first_pid.cmp(&second_pid), std::cmp::Ordering::Equal);
        assert_eq!(first_pid, second_pid);

        let entries = vec![(first_pid, Term::int(1))];
        assert_eq!(
            flat_map_position(&entries, &second_pid),
            Some(0),
            "map lookup follows BEAM exact equality, not VM routing authority"
        );
    }

    // --- get_map_elements -------------------------------------------------------

    /// Single-key fetch on a HAMT with >32 entries returns the correct value.
    /// Regression: the old path sorted all n entries for every lookup; the new
    /// path calls HAMT get() directly -- O(log n) per key.
    #[test]
    fn hamt_get_single_key_direct_lookup() {
        let src = large_hamt(50);
        // Key 7 -> value 70.
        let dst = Register::X(0);
        let mut proc = make_proc();
        let src_op = operand(&mut proc, src);
        let key_op = operand(&mut proc, Term::int(7));
        let module = empty_module();
        get_map_elements(
            &mut proc,
            &module,
            Label::NO_FAIL,
            &src_op,
            &[(key_op, dst)],
        )
        .expect("get_map_elements should succeed");
        assert_eq!(proc.x_regs[0], Term::int(70));
    }

    /// Multi-key fetch retrieves all matching values in declaration order.
    #[test]
    fn hamt_get_multi_key_all_found() {
        let src = large_hamt(50);
        let mut proc = make_proc();
        let pairs = vec![
            (operand(&mut proc, Term::int(3)), Register::X(0)),
            (operand(&mut proc, Term::int(40)), Register::X(1)),
            (operand(&mut proc, Term::int(1)), Register::X(2)),
        ];
        let src_op = operand(&mut proc, src);
        let module = empty_module();
        get_map_elements(&mut proc, &module, Label::NO_FAIL, &src_op, &pairs)
            .expect("get_map_elements should succeed");
        assert_eq!(proc.x_regs[0], Term::int(30));
        assert_eq!(proc.x_regs[1], Term::int(400));
        assert_eq!(proc.x_regs[2], Term::int(10));
    }

    /// Wide match (> the 8-key inline buffer) exercises the Vec spill branch:
    /// all 10 keys resolve and every destination is written correctly.
    #[test]
    fn get_multi_key_spill_path_writes_all_dsts() {
        let src = large_hamt(50);
        let mut proc = make_proc();
        let pairs: Vec<(Operand, Register)> = (0..10)
            .map(|k| (operand(&mut proc, Term::int(k)), Register::X(k as u16)))
            .collect();
        let src_op = operand(&mut proc, src);
        let module = empty_module();
        get_map_elements(&mut proc, &module, Label::NO_FAIL, &src_op, &pairs)
            .expect("wide get_map_elements should succeed");
        for k in 0..10 {
            assert_eq!(proc.x_regs[k], Term::int((k as i64) * 10));
        }
    }

    /// Missing key with NO_FAIL raises badmatch.
    #[test]
    fn hamt_get_missing_key_raises_badmatch() {
        let src = large_hamt(50);
        // Key 999 does not exist.
        let mut proc = make_proc();
        let pairs = vec![(operand(&mut proc, Term::int(999)), Register::X(0))];
        let src_op = operand(&mut proc, src);
        let module = empty_module();
        let err = get_map_elements(&mut proc, &module, Label::NO_FAIL, &src_op, &pairs)
            .expect_err("missing key with NO_FAIL should raise");
        assert!(
            matches!(err, crate::InterpError::Exception(_)),
            "expected Exception, got {:?}",
            err
        );
        // The first key missed, so no earlier pair could publish X(0).
        assert_eq!(proc.x_regs[0], Term::nil());
    }

    // --- has_map_fields ---------------------------------------------------------

    /// Keys present: ip advances.
    #[test]
    fn hamt_has_map_fields_all_present() {
        let src = large_hamt(50);
        let mut proc = make_proc();
        let keys = vec![
            operand(&mut proc, Term::int(0)),
            operand(&mut proc, Term::int(25)),
            operand(&mut proc, Term::int(49)),
        ];
        let src_op = operand(&mut proc, src);
        let module = empty_module();
        let ip_before = proc.ip;
        has_map_fields(&mut proc, &module, Label::NO_FAIL, &src_op, &keys)
            .expect("has_map_fields should succeed");
        assert_eq!(proc.ip, ip_before + 1);
    }

    /// Missing key with NO_FAIL raises badmatch and ip is unchanged.
    #[test]
    fn hamt_has_map_fields_missing_key_raises() {
        let src = large_hamt(50);
        let mut proc = make_proc();
        let keys = vec![operand(&mut proc, Term::int(999))];
        let src_op = operand(&mut proc, src);
        let module = empty_module();
        let ip_before = proc.ip;
        let err = has_map_fields(&mut proc, &module, Label::NO_FAIL, &src_op, &keys)
            .expect_err("missing key with NO_FAIL should raise");
        assert!(matches!(err, crate::InterpError::Exception(_)));
        assert_eq!(proc.ip, ip_before);
    }

    // --- put_map_assoc ----------------------------------------------------------

    /// Insert new key into HAMT; result remains a HAMT and contains the new
    /// entry while existing entries are unchanged.
    #[test]
    fn hamt_put_assoc_insert_new_key() {
        let src = large_hamt(50);
        let dst = Register::X(0);
        let mut proc = make_proc();
        let pairs = vec![(
            operand(&mut proc, Term::int(100)),
            operand(&mut proc, Term::int(999)),
        )];
        let src_op = operand(&mut proc, src);
        let module = empty_module();
        put_map_assoc(&mut proc, &module, Label::NO_FAIL, &src_op, dst, &pairs)
            .expect("put_map_assoc should succeed");
        let result = proc.x_regs[0].clone();
        assert_is_hamt(&result);
        if let ReprView::HamtMap(h) = result.view() {
            assert_eq!(h.get(&Term::int(100)), Some(&Term::int(999)));
            // Existing key untouched.
            assert_eq!(h.get(&Term::int(7)), Some(&Term::int(70)));
        }
    }

    /// Update existing key: value is replaced, map size unchanged.
    #[test]
    fn hamt_put_assoc_update_existing_key() {
        let src = large_hamt(50);
        let dst = Register::X(0);
        let mut proc = make_proc();
        let pairs = vec![(
            operand(&mut proc, Term::int(5)),
            operand(&mut proc, Term::int(555)),
        )];
        let src_op = operand(&mut proc, src);
        let module = empty_module();
        put_map_assoc(&mut proc, &module, Label::NO_FAIL, &src_op, dst, &pairs)
            .expect("put_map_assoc should succeed");
        let result = proc.x_regs[0].clone();
        assert_is_hamt(&result);
        if let ReprView::HamtMap(h) = result.view() {
            assert_eq!(h.get(&Term::int(5)), Some(&Term::int(555)));
            assert_eq!(h.len(), 50); // size unchanged
        }
    }

    #[test]
    fn flat_put_assoc_merges_multiple_keys_with_last_value_winning() {
        let src = Term::map_from_pairs(vec![
            (Term::int(2), Term::int(20)),
            (Term::int(6), Term::int(60)),
        ]);
        let mut proc = make_proc();
        let pairs = vec![
            (
                operand(&mut proc, Term::int(5)),
                operand(&mut proc, Term::int(50)),
            ),
            (
                operand(&mut proc, Term::int(1)),
                operand(&mut proc, Term::int(10)),
            ),
            (
                operand(&mut proc, Term::int(3)),
                operand(&mut proc, Term::int(30)),
            ),
            (
                operand(&mut proc, Term::int(5)),
                operand(&mut proc, Term::int(55)),
            ),
            (
                operand(&mut proc, Term::int(2)),
                operand(&mut proc, Term::int(22)),
            ),
        ];
        let src_op = operand(&mut proc, src);
        let module = empty_module();

        put_map_assoc(
            &mut proc,
            &module,
            Label::NO_FAIL,
            &src_op,
            Register::X(0),
            &pairs,
        )
        .expect("flat-map update should succeed");

        let ReprView::Map(result) = proc.x_regs[0].view() else {
            panic!("expected flat map");
        };
        assert_eq!(
            result.as_slice(),
            &[
                (Term::int(1), Term::int(10)),
                (Term::int(2), Term::int(22)),
                (Term::int(3), Term::int(30)),
                (Term::int(5), Term::int(55)),
                (Term::int(6), Term::int(60)),
            ]
        );
    }

    #[test]
    fn map_update_same_word_values_return_exact_flat_and_hamt_sources() {
        for hamt in [false, true] {
            for operation in [UpdateOperation::Assoc, UpdateOperation::Exact] {
                let source = map_with_compound_zero_value(hamt);
                let existing = zero_value(&source);
                let result = run_update(&source, 0, &[existing], operation);

                assert!(result.has_same_tagged_word(&source));
            }
        }
    }

    #[test]
    fn map_update_equal_distinct_values_rebuild_flat_and_hamt_sources() {
        for hamt in [false, true] {
            for operation in [UpdateOperation::Assoc, UpdateOperation::Exact] {
                let source = map_with_compound_zero_value(hamt);
                let existing = zero_value(&source);
                let replacement = Term::cons(Term::int(7), Term::nil());
                assert_eq!(replacement, existing);
                assert!(!replacement.has_same_tagged_word(&existing));

                let result = run_update(&source, 0, &[replacement], operation);

                assert_eq!(result, source);
                assert!(!result.has_same_tagged_word(&source));
            }
        }
    }

    #[test]
    fn malformed_duplicate_rightmost_value_controls_map_update_identity() {
        for hamt in [false, true] {
            for operation in [UpdateOperation::Assoc, UpdateOperation::Exact] {
                let source = map_with_compound_zero_value(hamt);
                let existing = zero_value(&source);
                let changed = Term::cons(Term::int(8), Term::nil());
                let result = run_update(&source, 0, &[changed, existing], operation);

                assert!(result.has_same_tagged_word(&source));
            }
        }
    }

    #[test]
    fn flat_exact_noop_supports_public_wide_flat_representation() {
        let source = Term::from_repr_owned(ReprOwned::Map(SortedMap::new(
            (0..40)
                .map(|key| {
                    let value = Term::tuple(vec![Term::int(key)]);
                    (Term::int(key), value)
                })
                .collect(),
        )));
        let ReprView::Map(entries) = source.view() else {
            panic!("public ReprOwned map stays flat");
        };
        assert_eq!(entries.len(), 40);
        let existing = entries.as_slice()[32].1.clone();

        let result = run_update(&source, 32, &[existing], UpdateOperation::Exact);

        assert!(result.has_same_tagged_word(&source));
    }

    // --- put_map_exact ----------------------------------------------------------

    /// Update existing key via put_map_exact: succeeds and value is replaced.
    #[test]
    fn hamt_put_exact_update_existing_key() {
        let src = large_hamt(50);
        let dst = Register::X(0);
        let mut proc = make_proc();
        let pairs = vec![(
            operand(&mut proc, Term::int(10)),
            operand(&mut proc, Term::int(777)),
        )];
        let src_op = operand(&mut proc, src);
        let module = empty_module();
        put_map_exact(&mut proc, &module, Label::NO_FAIL, &src_op, dst, &pairs)
            .expect("put_map_exact should succeed");
        let result = proc.x_regs[0].clone();
        assert_is_hamt(&result);
        if let ReprView::HamtMap(h) = result.view() {
            assert_eq!(h.get(&Term::int(10)), Some(&Term::int(777)));
        }
    }

    /// Missing key via put_map_exact with NO_FAIL raises `{badkey, Key}` --
    /// the reason carries the MISSING KEY, not the source map. OTP
    /// `erts_maps_update` sets `p->fvalue = key` then raises BADKEY
    /// (erl_map.c maps_update_3); a `:=` on an absent key must surface the key.
    #[test]
    fn hamt_put_exact_missing_key_raises_badkey_with_key() {
        let src = large_hamt(50);
        // Key 999 does not exist in a 50-entry map keyed 0..49.
        let dst = Register::X(0);
        let mut proc = make_proc();
        let pairs = vec![(
            operand(&mut proc, Term::int(999)),
            operand(&mut proc, Term::int(1)),
        )];
        let src_op = operand(&mut proc, src);
        let module = empty_module();
        let err = put_map_exact(&mut proc, &module, Label::NO_FAIL, &src_op, dst, &pairs)
            .expect_err("put_map_exact on missing key should fail");
        let crate::InterpError::Exception(exc) = err else {
            panic!("expected InterpError::Exception, got {err:?}");
        };
        // Reason must be `{badkey, 999}`, NOT `{badkey, <the whole map>}`.
        match exc.value.view() {
            ReprView::Tuple(elems) => {
                assert_eq!(elems.len(), 2);
                match elems[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "badkey"),
                    other => panic!("expected badkey tag, got {other:?}"),
                }
                assert_eq!(
                    elems[1],
                    Term::int(999),
                    "badkey must carry the missing KEY (999), not the map"
                );
            }
            other => panic!("expected {{badkey, Key}} tuple, got {other:?}"),
        }
    }

    #[test]
    fn flat_put_exact_missing_key_leaves_destination_untouched() {
        let src = Term::map_from_pairs(vec![
            (Term::int(1), Term::int(10)),
            (Term::int(2), Term::int(20)),
        ]);
        let mut proc = make_proc();
        let pairs = vec![(
            operand(&mut proc, Term::int(3)),
            operand(&mut proc, Term::int(30)),
        )];
        let src_op = operand(&mut proc, src);
        proc.x_regs[0] = Term::int(99);
        let module = empty_module();

        let err = put_map_exact(
            &mut proc,
            &module,
            Label::NO_FAIL,
            &src_op,
            Register::X(0),
            &pairs,
        )
        .expect_err("missing flat-map key should fail");

        assert!(matches!(err, crate::InterpError::Exception(_)));
        assert_eq!(proc.x_regs[0], Term::int(99));
    }

    /// `Map#{K := V}` on a non-map src raises `{badmap, Map}`, NOT badarg.
    /// OTP `erts_maps_update`'s caller sets `fvalue = map` then raises BADMAP
    /// for a non-map src (erl_map.c:2241-2243).
    #[test]
    fn put_exact_nonmap_src_raises_badmap() {
        let mut proc = make_proc();
        let src_op = operand(
            &mut proc,
            Term::atom(erly_symbols::Atom::from_utf8(b"not_a_map").unwrap()),
        );
        let pairs = vec![(
            operand(&mut proc, Term::int(1)),
            operand(&mut proc, Term::int(2)),
        )];
        let module = empty_module();
        let err = put_map_exact(
            &mut proc,
            &module,
            Label::NO_FAIL,
            &src_op,
            Register::X(0),
            &pairs,
        )
        .expect_err("put_map_exact on a non-map src should fail");
        let crate::InterpError::Exception(exc) = err else {
            panic!("expected InterpError::Exception, got {err:?}");
        };
        match exc.value.view() {
            ReprView::Tuple(elems) => {
                assert_eq!(elems.len(), 2);
                match elems[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "badmap"),
                    other => panic!("expected badmap tag, got {other:?}"),
                }
            }
            other => panic!("expected {{badmap, Map}} tuple, got {other:?}"),
        }
    }

    /// `Map#{K => V}` on a non-map src raises `{badmap, Map}`, NOT badarg.
    #[test]
    fn put_assoc_nonmap_src_raises_badmap() {
        let mut proc = make_proc();
        let src_op = operand(
            &mut proc,
            Term::atom(erly_symbols::Atom::from_utf8(b"not_a_map").unwrap()),
        );
        let pairs = vec![(
            operand(&mut proc, Term::int(1)),
            operand(&mut proc, Term::int(2)),
        )];
        let module = empty_module();
        let err = put_map_assoc(
            &mut proc,
            &module,
            Label::NO_FAIL,
            &src_op,
            Register::X(0),
            &pairs,
        )
        .expect_err("put_map_assoc on a non-map src should fail");
        let crate::InterpError::Exception(exc) = err else {
            panic!("expected InterpError::Exception, got {err:?}");
        };
        match exc.value.view() {
            ReprView::Tuple(elems) => {
                assert_eq!(elems.len(), 2);
                match elems[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "badmap"),
                    other => panic!("expected badmap tag, got {other:?}"),
                }
            }
            other => panic!("expected {{badmap, Map}} tuple, got {other:?}"),
        }
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn update_paths_classify_completed_failed_scratch_and_output_work() {
        use crate::map_update_observation::{
            MapUpdateBackend, MapUpdateOperation, MapUpdateOutcome, MapUpdateSource,
            reset_map_update_observation, take_map_update_observation,
        };

        reset_map_update_observation();
        let module = empty_module();

        let flat = Term::map_from_pairs(vec![
            (Term::int(1), Term::int(10)),
            (Term::int(2), Term::int(20)),
        ]);
        let mut proc = make_proc();
        let flat_source = operand(&mut proc, flat);
        let flat_key = operand(&mut proc, Term::int(1));
        let flat_value = operand(&mut proc, Term::int(11));
        put_map_assoc(
            &mut proc,
            &module,
            Label::NO_FAIL,
            &flat_source,
            Register::X(0),
            &[(flat_key, flat_value)],
        )
        .expect("flat assoc");

        let hamt = large_hamt(50);
        let hamt_source = operand(&mut proc, hamt);
        let missing_key = operand(&mut proc, Term::int(999));
        let missing_value = operand(&mut proc, Term::int(1));
        put_map_exact(
            &mut proc,
            &module,
            Label::NO_FAIL,
            &hamt_source,
            Register::X(0),
            &[(missing_key, missing_value)],
        )
        .expect_err("missing HAMT key");

        let nonmap_source = operand(&mut proc, Term::int(7));
        let nonmap_key = operand(&mut proc, Term::int(1));
        let nonmap_value = operand(&mut proc, Term::int(2));
        put_map_assoc(
            &mut proc,
            &module,
            Label::NO_FAIL,
            &nonmap_source,
            Register::X(0),
            &[(nonmap_key, nonmap_value)],
        )
        .expect_err("non-map assoc");

        let snapshot = take_map_update_observation();
        let flat_assoc = snapshot.site(
            MapUpdateBackend::Interpreter,
            MapUpdateOperation::Assoc,
            MapUpdateSource::Flat,
        );
        assert_eq!(flat_assoc.attempts(), 1);
        assert_eq!(flat_assoc.outcomes(MapUpdateOutcome::Completed), 1);
        assert_eq!(flat_assoc.source_entries(), 2);
        assert_eq!(flat_assoc.update_pairs(), 1);
        assert_eq!(flat_assoc.logical_source_entry_clones(), 2);
        assert_eq!(flat_assoc.scratch_allocations(), 0);
        assert_eq!(flat_assoc.scratch_requested_payload_bytes(), 0);
        assert_eq!(flat_assoc.output_builder_buffers(), 1);
        assert!(flat_assoc.output_builder_requested_payload_bytes() > 0);

        let hamt_exact = snapshot.site(
            MapUpdateBackend::Interpreter,
            MapUpdateOperation::Exact,
            MapUpdateSource::Hamt,
        );
        assert_eq!(hamt_exact.attempts(), 1);
        assert_eq!(hamt_exact.outcomes(MapUpdateOutcome::Failed), 1);
        assert_eq!(hamt_exact.max_source_entries(), 50);

        let non_map = snapshot.site(
            MapUpdateBackend::Interpreter,
            MapUpdateOperation::Assoc,
            MapUpdateSource::NonMap,
        );
        assert_eq!(non_map.attempts(), 1);
        assert_eq!(non_map.outcomes(MapUpdateOutcome::Failed), 1);
        assert_eq!(non_map.source_entries(), 0);
    }
}
