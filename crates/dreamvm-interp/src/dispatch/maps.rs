//! Map opcodes: `get_map_elements`, `has_map_fields`, `put_map_assoc`,
//! `put_map_exact`.
//!
//! These are self-contained: each evaluates a source map operand, walks the
//! sorted-Vec map (the [`Repr::Map`] invariant: entries sorted by key), and
//! either advances, branches to `fail`, or -- when `fail` is
//! [`Label::NO_FAIL`] -- returns an exception directly as `Err`. None of them
//! route through the `raise_exc!` catch/try machinery or mutate the loop's
//! active-module binding, so they extract cleanly. `is_map` lives with the
//! other type-test guards in [`super::guards`].

use dreamvm_ir::{DreamModule, Label, Operand, Register};
use dreamvm_term::{Repr, Term};

use crate::{
    InterpError, ProcessImpl, SchedulingPolicy, eval_operand, resolve_label, store_register,
};

/// get_map_elements {fail, src, pairs} -- bulk map lookup with all-or-nothing
/// binding. Each `(key, dst)` is resolved; if any key is absent the whole op
/// fails (no partial writes). On a non-map src or a missing key with a real
/// `fail` label, branch; with [`Label::NO_FAIL`], raise `badmatch`.
pub(crate) fn get_map_elements<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
    pairs: &[(Operand, Register)],
) -> Result<(), InterpError> {
    let map_val = eval_operand(src, process)?;
    let entries_opt: Option<Vec<(Term, Term)>> = match &map_val.0 {
        Repr::Map(sm) => Some(sm.as_slice().to_vec()),
        Repr::HamtMap(hamt) => {
            let mut v: Vec<(Term, Term)> =
                hamt.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            v.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            Some(v)
        }
        _ => None,
    };
    match entries_opt {
        Some(entries) => {
            // Eval keys (may be literals or registers) and resolve values.
            // Check all keys first to avoid partial writes on failure.
            let mut resolved = Vec::with_capacity(pairs.len());
            let mut all_found = true;
            for (key_op, _dst) in pairs {
                let key = eval_operand(key_op, process)?;
                // Binary search on sorted entries.
                match entries.binary_search_by(|(k, _)| k.cmp(&key)) {
                    Ok(idx) => resolved.push(entries[idx].1.clone()),
                    Err(_) => {
                        all_found = false;
                        break;
                    }
                }
            }
            if all_found {
                for ((_, dst), val) in pairs.iter().zip(resolved) {
                    store_register(*dst, val, process)?;
                }
                process.ip += 1;
            } else if fail == Label::NO_FAIL {
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badmatch_no_interner(map_val),
                ));
            } else {
                process.ip = resolve_label(module, fail)?;
            }
        }
        None => {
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

/// has_map_fields {fail, src, keys} -- guard that every key is present.
pub(crate) fn has_map_fields<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
    keys: &[Operand],
) -> Result<(), InterpError> {
    let map_val = eval_operand(src, process)?;
    let entries_opt: Option<Vec<(Term, Term)>> = match &map_val.0 {
        Repr::Map(sm) => Some(sm.as_slice().to_vec()),
        Repr::HamtMap(hamt) => {
            let mut v: Vec<(Term, Term)> =
                hamt.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            v.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            Some(v)
        }
        _ => None,
    };
    match entries_opt {
        Some(entries) => {
            let mut all_found = true;
            for key_op in keys {
                let key = eval_operand(key_op, process)?;
                if entries.binary_search_by(|(k, _)| k.cmp(&key)).is_err() {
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
        None => {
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
/// Builds a new sorted-Vec map from src with each (key, val) pair merged in
/// (insert if absent, overwrite if present).
///
/// OTP source: erts/emulator/beam/emu/ops.tab put_map_assoc ->
/// i_put_map_assoc; erts_maps_put in erl_map.c.
pub(crate) fn put_map_assoc<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
    dst: Register,
    pairs: &[(Operand, Operand)],
) -> Result<(), InterpError> {
    let src_val = eval_operand(src, process)?;
    let entries_opt: Option<Vec<(Term, Term)>> = match &src_val.0 {
        Repr::Map(sm) => Some(sm.as_slice().to_vec()),
        Repr::HamtMap(hamt) => {
            let mut v: Vec<(Term, Term)> =
                hamt.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            v.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            Some(v)
        }
        _ => None,
    };
    match entries_opt {
        Some(entries) => {
            // Evaluate all new (key, value) pairs.
            let mut new_pairs: Vec<(Term, Term)> = Vec::with_capacity(pairs.len());
            for (k_op, v_op) in pairs {
                let k = eval_operand(k_op, process)?;
                let v = eval_operand(v_op, process)?;
                new_pairs.push((k, v));
            }
            // Merge: start with a clone of the existing map and insert/update
            // each new pair. Keep the sorted invariant by inserting in sorted
            // position.
            let mut merged: Vec<(Term, Term)> = entries;
            for (k, v) in new_pairs {
                match merged.binary_search_by(|(ek, _)| ek.cmp(&k)) {
                    Ok(idx) => merged[idx].1 = v,
                    Err(idx) => merged.insert(idx, (k, v)),
                }
            }
            // SAFETY: binary_search_by + insert into a pre-sorted Vec preserves
            // strict ascending key order; no duplicate keys are introduced.
            let new_map = Term::map_from_sorted_unchecked(merged);
            store_register(dst, new_map, process)?;
            process.ip += 1;
        }
        None => {
            // src is not a map.
            if fail == Label::NO_FAIL {
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badarg_no_interner(),
                ));
            } else {
                process.ip = resolve_label(module, fail)?;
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
pub(crate) fn put_map_exact<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
    dst: Register,
    pairs: &[(Operand, Operand)],
) -> Result<(), InterpError> {
    let src_val = eval_operand(src, process)?;
    let entries_opt: Option<Vec<(Term, Term)>> = match &src_val.0 {
        Repr::Map(sm) => Some(sm.as_slice().to_vec()),
        Repr::HamtMap(hamt) => {
            let mut v: Vec<(Term, Term)> =
                hamt.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            v.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            Some(v)
        }
        _ => None,
    };
    match entries_opt {
        Some(entries) => {
            // Validate all keys exist before writing anything.
            let mut resolved: Vec<(Term, Term)> = Vec::with_capacity(pairs.len());
            let mut all_found = true;
            for (k_op, v_op) in pairs {
                let k = eval_operand(k_op, process)?;
                let v = eval_operand(v_op, process)?;
                if entries.binary_search_by(|(ek, _)| ek.cmp(&k)).is_ok() {
                    resolved.push((k, v));
                } else {
                    all_found = false;
                    break;
                }
            }
            if all_found {
                let mut merged: Vec<(Term, Term)> = entries;
                for (k, v) in resolved {
                    if let Ok(idx) = merged.binary_search_by(|(ek, _)| ek.cmp(&k)) {
                        merged[idx].1 = v;
                    }
                }
                // SAFETY: put_map_exact replaces existing values only (never
                // inserts new keys), so in-place updates to a pre-sorted Vec
                // preserve strict ascending key order.
                let new_map = Term::map_from_sorted_unchecked(merged);
                store_register(dst, new_map, process)?;
                process.ip += 1;
            } else if fail == Label::NO_FAIL {
                // badkey: missing key in put_map_exact.
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badkey_no_interner(src_val),
                ));
            } else {
                process.ip = resolve_label(module, fail)?;
            }
        }
        None => {
            // src is not a map.
            if fail == Label::NO_FAIL {
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badarg_no_interner(),
                ));
            } else {
                process.ip = resolve_label(module, fail)?;
            }
        }
    }
    Ok(())
}
