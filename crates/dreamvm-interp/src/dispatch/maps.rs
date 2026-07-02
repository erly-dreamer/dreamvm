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
use dreamvm_term::{ReprView, Term};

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
    match map_val.view() {
        ReprView::Map(sm) => {
            // Small map (<=32 entries): sorted Vec -- binary_search is O(log n).
            let entries = sm.as_slice();
            // Single-key fast path -- the dominant `#{K := V} = Map` shape. With
            // one binding there is nothing to defer for the all-or-nothing rule,
            // so skip the resolved-value Vec allocation entirely (arc-A: one
            // small malloc per map-match, ~13-20 ns on the term_alloc meter).
            if let [(key_op, dst)] = pairs {
                let key = eval_operand(key_op, process)?;
                if let Ok(idx) = entries.binary_search_by(|(k, _)| k.cmp(&key)) {
                    let val = entries[idx].1.clone();
                    store_register(*dst, val, process)?;
                    process.ip += 1;
                } else if fail == Label::NO_FAIL {
                    return Err(InterpError::Exception(
                        dreamvm_error::Exception::badmatch_no_interner(map_val),
                    ));
                } else {
                    process.ip = resolve_label(module, fail)?;
                }
                return Ok(());
            }
            // Multi-key: resolve every value into a scratch buffer before any
            // store (all-or-nothing -- a later miss must leave earlier dsts
            // untouched, and all keys are evaluated against the pre-store
            // register file). The buffer is stack-inline for the common narrow
            // match, so no per-call `Vec` malloc.
            return get_map_elements_commit(process, module, fail, pairs, &map_val, |key| {
                entries
                    .binary_search_by(|(k, _)| k.cmp(key))
                    .ok()
                    .map(|idx| entries[idx].1.clone())
            });
        }
        ReprView::HamtMap(hamt) => {
            // Large map (>32 entries): HAMT -- use O(log n) direct key lookup
            // rather than extracting and sorting all entries O(n log n).
            // Opcode key sets are typically tiny (1-3 keys), so a loop of
            // get() calls is far cheaper than a full sort.
            // Single-key fast path (see the `Map` arm): skip the buffer alloc.
            if let [(key_op, dst)] = pairs {
                let key = eval_operand(key_op, process)?;
                if let Some(val) = hamt.get(&key) {
                    let val = val.clone();
                    store_register(*dst, val, process)?;
                    process.ip += 1;
                } else if fail == Label::NO_FAIL {
                    return Err(InterpError::Exception(
                        dreamvm_error::Exception::badmatch_no_interner(map_val),
                    ));
                } else {
                    process.ip = resolve_label(module, fail)?;
                }
                return Ok(());
            }
            // Multi-key: resolve before any store (see the `Map` arm).
            return get_map_elements_commit(process, module, fail, pairs, &map_val, |key| {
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

/// Shared resolve-and-commit path for `get_map_elements`' multi-key case, over
/// either map representation. `lookup` resolves one already-evaluated key to
/// its value (`None` if absent). Every value is resolved into a scratch buffer
/// -- stack-inline for the common narrow match (`<= INLINE` keys), heap spill
/// only for a rare wide one -- WITHOUT writing any register, so the
/// all-or-nothing rule holds and all keys are evaluated against the pre-store
/// register file (a later miss leaves earlier dsts untouched). Only when every
/// key is present are the stores committed; a miss branches to `fail`, or
/// raises `badmatch` under [`Label::NO_FAIL`].
fn get_map_elements_commit<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    pairs: &[(Operand, Register)],
    map_val: &Term,
    mut lookup: impl FnMut(&Term) -> Option<Term>,
) -> Result<(), InterpError> {
    const INLINE: usize = 8;
    let n = pairs.len();
    let mut inline: [Option<Term>; INLINE] = std::array::from_fn(|_| None);
    let mut spill: Vec<Term> = if n > INLINE {
        Vec::with_capacity(n)
    } else {
        Vec::new()
    };
    let mut all_found = true;
    for (i, (key_op, _dst)) in pairs.iter().enumerate() {
        let key = eval_operand(key_op, process)?;
        match lookup(&key) {
            Some(val) => {
                if n > INLINE {
                    spill.push(val);
                } else {
                    inline[i] = Some(val);
                }
            }
            None => {
                all_found = false;
                break;
            }
        }
    }
    if all_found {
        if n > INLINE {
            for ((_, dst), val) in pairs.iter().zip(spill) {
                store_register(*dst, val, process)?;
            }
        } else {
            for (slot, (_, dst)) in inline.iter_mut().zip(pairs) {
                let val = slot.take().expect("value resolved above");
                store_register(*dst, val, process)?;
            }
        }
        process.ip += 1;
    } else if fail == Label::NO_FAIL {
        return Err(InterpError::Exception(
            dreamvm_error::Exception::badmatch_no_interner(map_val.clone()),
        ));
    } else {
        process.ip = resolve_label(module, fail)?;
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
    match map_val.view() {
        ReprView::Map(sm) => {
            // Small map: sorted Vec -- binary_search is O(log n) per key.
            let entries = sm.as_slice();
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
        ReprView::HamtMap(hamt) => {
            // Large map: HAMT -- O(log n) direct contains check per key;
            // no full-map sort needed.
            let mut all_found = true;
            for key_op in keys {
                let key = eval_operand(key_op, process)?;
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
pub(crate) fn put_map_assoc<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
    dst: Register,
    pairs: &[(Operand, Operand)],
) -> Result<(), InterpError> {
    let src_val = eval_operand(src, process)?;
    match src_val.view() {
        ReprView::Map(sm) => {
            // Small map: sorted Vec -- maintain sort invariant via
            // binary_search + insert/update in place.
            let mut merged: Vec<(Term, Term)> = sm.as_slice().to_vec();
            for (k_op, v_op) in pairs {
                let k = eval_operand(k_op, process)?;
                let v = eval_operand(v_op, process)?;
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
        ReprView::HamtMap(hamt) => {
            // Large map: HAMT -- each insert is O(log n); no sort or rebuild
            // required. Clone the persistent map once (structural share of the
            // source's already-off-heap interiors) and apply mutations.
            //
            // Off-heap ONLY the freshly-inserted key/value (`copy_into` into an
            // off-heap arena), not the whole map. A HamtMap is structurally
            // shared, so every interior must be the heap-independent `Box`-RAII
            // form (C1.6, design 9.9.2) -- but the cloned source entries already
            // are, so re-off-heaping the whole map per update (the old
            // `Term::hamt_map`) was an O(n) deep copy on every O(log n) insert:
            // quadratic time + an O(n)-per-update allocation flood on a map
            // updated in a loop (an `erl_eval` bindings map threaded through a
            // long body balloons to GBs). `hamt_map_offheap` wraps the result
            // without recopying; the new pairs are off-heaped here.
            let mut new_hamt = hamt.clone();
            for (k_op, v_op) in pairs {
                let k =
                    eval_operand(k_op, process)?.copy_into(&mut dreamvm_term::Arena::off_heap());
                let v =
                    eval_operand(v_op, process)?.copy_into(&mut dreamvm_term::Arena::off_heap());
                new_hamt.insert(k, v);
            }
            let new_map = Term::hamt_map_offheap(new_hamt);
            store_register(dst, new_map, process)?;
            process.ip += 1;
        }
        _ => {
            // src is not a map: `Map#{K => V}` on a non-map raises
            // `{badmap, Map}`, NOT badarg. OTP `erts_maps_put`/the map_assoc
            // path sets `p->fvalue = map` then raises BADMAP (erl_map.c).
            if fail == Label::NO_FAIL {
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badmap_no_interner(src_val),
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
    match src_val.view() {
        ReprView::Map(sm) => {
            // Small map: validate all keys exist first (no partial writes), then
            // update in sorted-Vec order.
            let entries = sm.as_slice().to_vec();
            let mut resolved: Vec<(Term, Term)> = Vec::with_capacity(pairs.len());
            let mut missing_key: Option<Term> = None;
            for (k_op, v_op) in pairs {
                let k = eval_operand(k_op, process)?;
                let v = eval_operand(v_op, process)?;
                if entries.binary_search_by(|(ek, _)| ek.cmp(&k)).is_ok() {
                    resolved.push((k, v));
                } else {
                    missing_key = Some(k);
                    break;
                }
            }
            if let Some(key) = missing_key {
                if fail == Label::NO_FAIL {
                    // badkey: the reason carries the MISSING KEY, not the map.
                    // OTP `erts_maps_update` sets `p->fvalue = key` then raises
                    // BADKEY (erl_map.c:2249-2250 / maps_update_3).
                    return Err(InterpError::Exception(
                        dreamvm_error::Exception::badkey_no_interner(key),
                    ));
                }
                process.ip = resolve_label(module, fail)?;
            } else {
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
            }
        }
        ReprView::HamtMap(hamt) => {
            // Large map: validate all keys exist first (all-or-nothing semantics),
            // then apply updates via O(log n) HAMT insert rather than sorting.
            let mut resolved: Vec<(Term, Term)> = Vec::with_capacity(pairs.len());
            let mut missing_key: Option<Term> = None;
            for (k_op, v_op) in pairs {
                let k = eval_operand(k_op, process)?;
                let v = eval_operand(v_op, process)?;
                if hamt.contains_key(&k) {
                    resolved.push((k, v));
                } else {
                    missing_key = Some(k);
                    break;
                }
            }
            if let Some(key) = missing_key {
                if fail == Label::NO_FAIL {
                    // badkey carries the missing KEY (OTP erts_maps_update).
                    return Err(InterpError::Exception(
                        dreamvm_error::Exception::badkey_no_interner(key),
                    ));
                }
                process.ip = resolve_label(module, fail)?;
            } else {
                // Off-heap ONLY the freshly-inserted pairs, not the whole map
                // (the cloned source's interiors are already off-heap). See
                // `put_map_assoc`'s HAMT arm: re-off-heaping the whole map per
                // update was an O(n) deep copy on every O(log n) insert --
                // quadratic time + an allocation flood on a loop-updated map.
                let mut new_hamt = hamt.clone();
                for (k, v) in resolved {
                    let k = k.copy_into(&mut dreamvm_term::Arena::off_heap());
                    let v = v.copy_into(&mut dreamvm_term::Arena::off_heap());
                    new_hamt.insert(k, v);
                }
                let new_map = Term::hamt_map_offheap(new_hamt);
                store_register(dst, new_map, process)?;
                process.ip += 1;
            }
        }
        _ => {
            // src is not a map: `Map#{K := V}` on a non-map raises
            // `{badmap, Map}`, NOT badarg. OTP `erts_maps_update`'s caller
            // (`maps_update_3` / the put_map_exact op) sets `fvalue = map`
            // then raises BADMAP for a non-map src (erl_map.c:2241-2243).
            if fail == Label::NO_FAIL {
                return Err(InterpError::Exception(
                    dreamvm_error::Exception::badmap_no_interner(src_val),
                ));
            } else {
                process.ip = resolve_label(module, fail)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! Unit tests for the HAMT map opcode arms.
    //!
    //! These focus on the direct-HAMT-lookup path (>32-entry maps) since the
    //! sorted-Vec path for small maps is exercised by the oracle / integration
    //! tests.  The goal is regression coverage on the sort-path -> direct-lookup
    //! migration: a bug that accidentally re-introduces a sort would still pass
    //! correctness-wise, but these tests confirm the right values are returned
    //! and the all-or-nothing invariant is maintained.

    use dreamvm_ir::{DreamModule, Label, Operand, Register};
    use dreamvm_term::{AtomIndex, ReprView, Term};

    use crate::Process;
    use crate::dispatch::maps::{get_map_elements, has_map_fields, put_map_assoc, put_map_exact};

    /// Build a minimal `DreamModule` with no instructions and no label offsets.
    /// Sufficient for the happy-path tests (which never call `resolve_label`).
    fn empty_module() -> DreamModule {
        let atom = "test".parse::<erly_symbols::Atom>().unwrap();
        let name = AtomIndex::pack(atom, 0, 0);
        DreamModule::with_defaults(name, vec![], vec![], dreamvm_ir::LabelOffsets::new())
    }

    /// Build a bare `Process` with X-registers initialised to `Nil`.
    fn make_proc() -> Process {
        let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
        let inner = erly_symbols::Pid::new(node, 0, 0, 0);
        let pid = dreamvm_term::Pid::new(inner);
        Process::new(pid)
    }

    /// Build a `Term` that is `Repr::HamtMap` with `n` integer key-value pairs
    /// `(i, i*10)` for `i` in `0..n`. `n` must be > 32 to guarantee HamtMap.
    fn large_hamt(n: i64) -> Term {
        assert!(n > 32, "must exceed MAP_SMALL_MAP_LIMIT");
        let pairs: Vec<(Term, Term)> = (0..n).map(|i| (Term::int(i), Term::int(i * 10))).collect();
        Term::map_from_pairs(pairs)
    }

    /// Verify the result is a HamtMap (not silently downgraded to SortedMap).
    fn assert_is_hamt(t: &Term) {
        assert!(
            matches!(t.view(), ReprView::HamtMap(_)),
            "expected HamtMap, got {:?}",
            t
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
        let src_op = Operand::Literal(src);
        let key_op = Operand::Literal(Term::int(7));
        let dst = Register::X(0);
        let mut proc = make_proc();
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
        let pairs = vec![
            (Operand::Literal(Term::int(3)), Register::X(0)),
            (Operand::Literal(Term::int(40)), Register::X(1)),
            (Operand::Literal(Term::int(1)), Register::X(2)),
        ];
        let src_op = Operand::Literal(src);
        let mut proc = make_proc();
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
        let pairs: Vec<(Operand, Register)> = (0..10)
            .map(|k| (Operand::Literal(Term::int(k)), Register::X(k as u16)))
            .collect();
        let src_op = Operand::Literal(src);
        let mut proc = make_proc();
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
        let pairs = vec![(Operand::Literal(Term::int(999)), Register::X(0))];
        let src_op = Operand::Literal(src);
        let mut proc = make_proc();
        let module = empty_module();
        let err = get_map_elements(&mut proc, &module, Label::NO_FAIL, &src_op, &pairs)
            .expect_err("missing key with NO_FAIL should raise");
        assert!(
            matches!(err, crate::InterpError::Exception(_)),
            "expected Exception, got {:?}",
            err
        );
        // All-or-nothing: X(0) must not have been written.
        assert_eq!(proc.x_regs[0], Term::nil());
    }

    // --- has_map_fields ---------------------------------------------------------

    /// Keys present: ip advances.
    #[test]
    fn hamt_has_map_fields_all_present() {
        let src = large_hamt(50);
        let keys = vec![
            Operand::Literal(Term::int(0)),
            Operand::Literal(Term::int(25)),
            Operand::Literal(Term::int(49)),
        ];
        let src_op = Operand::Literal(src);
        let mut proc = make_proc();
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
        let keys = vec![Operand::Literal(Term::int(999))];
        let src_op = Operand::Literal(src);
        let mut proc = make_proc();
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
        let pairs = vec![(
            Operand::Literal(Term::int(100)),
            Operand::Literal(Term::int(999)),
        )];
        let src_op = Operand::Literal(src);
        let dst = Register::X(0);
        let mut proc = make_proc();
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
        let pairs = vec![(
            Operand::Literal(Term::int(5)),
            Operand::Literal(Term::int(555)),
        )];
        let src_op = Operand::Literal(src);
        let dst = Register::X(0);
        let mut proc = make_proc();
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

    // --- put_map_exact ----------------------------------------------------------

    /// Update existing key via put_map_exact: succeeds and value is replaced.
    #[test]
    fn hamt_put_exact_update_existing_key() {
        let src = large_hamt(50);
        let pairs = vec![(
            Operand::Literal(Term::int(10)),
            Operand::Literal(Term::int(777)),
        )];
        let src_op = Operand::Literal(src);
        let dst = Register::X(0);
        let mut proc = make_proc();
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
        let pairs = vec![(
            Operand::Literal(Term::int(999)),
            Operand::Literal(Term::int(1)),
        )];
        let src_op = Operand::Literal(src);
        let dst = Register::X(0);
        let mut proc = make_proc();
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

    /// `Map#{K := V}` on a non-map src raises `{badmap, Map}`, NOT badarg.
    /// OTP `erts_maps_update`'s caller sets `fvalue = map` then raises BADMAP
    /// for a non-map src (erl_map.c:2241-2243).
    #[test]
    fn put_exact_nonmap_src_raises_badmap() {
        let src_op = Operand::Literal(Term::atom(
            erly_symbols::Atom::from_utf8(b"not_a_map").unwrap(),
        ));
        let pairs = vec![(
            Operand::Literal(Term::int(1)),
            Operand::Literal(Term::int(2)),
        )];
        let mut proc = make_proc();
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
        let src_op = Operand::Literal(Term::atom(
            erly_symbols::Atom::from_utf8(b"not_a_map").unwrap(),
        ));
        let pairs = vec![(
            Operand::Literal(Term::int(1)),
            Operand::Literal(Term::int(2)),
        )];
        let mut proc = make_proc();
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
}
