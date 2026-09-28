//! #54: yieldable native HO BIFs -- preemption, park-survival, and the
//! mid-iteration exception (stacktrace fidelity) pins.
//!
//! The native higher-order `lists:*` / `maps:*` BIFs (`sort/2`, `usort/2`,
//! `merge/3`, `umerge/3`, `filtermap/2`, `zipwith/3`, `zipwith3/4`,
//! `merge_with/3`, `intersect_with/3`, `iterator/2`-fun) now run each user-fun
//! call as a reduction-counted, preemptible dispatch step (trap+resume) instead
//! of a synchronous `apply_fun` loop. This file pins three properties:
//!
//! 1. PARK survival -- a fun that does `receive after 0` inside the HO BIF
//!    parks and resumes (one cycle per call) and the BIF completes with the
//!    OTP-correct value. Pre-#54 this tripped `apply_fun_interp_fault` (the
//!    EtsFold migration fixed the same class for `ets:foldl`, see
//!    `ets_foldl_receive_park.rs`). One test per continuation group.
//!
//! 2. INTERLEAVING -- a long `lists:sort/2` yields the scheduler so a sibling
//!    process makes progress before the sort returns (it no longer monopolises
//!    the slot).
//!
//! 3. Mid-iteration EXCEPTION -- a fun that raises propagates the correct
//!    class/reason (`error:boom`) through the normal exception machinery; the
//!    partially-built result is discarded with the continuation. The trap+resume
//!    path runs the fun as a genuine call frame, which is MORE OTP-faithful than
//!    the old sync path's synthesised trace.
//!
//! ADR 0008: real `.beam` fixture compiled against OTP 29.0.5.

use dreamvm::Vm;
use erly_etf::Term as EtfTerm;

#[path = "support/selected_value.rs"]
mod selected_value;

fn build_vm() -> Vm {
    let mut vm = Vm::new();
    vm.load_bytes(
        dreamvm_test_fixtures::otp_fixture_bytes("lists").expect("otp/lists fixture present"),
    )
    .expect("otp/lists must load");
    vm.load_bytes(
        dreamvm_test_fixtures::otp_fixture_bytes("maps").expect("otp/maps fixture present"),
    )
    .expect("otp/maps must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("ho_bif_preempt"))
        .expect("ho_bif_preempt.beam must load");
    vm
}

fn run(vm: &mut Vm, fun: &str) -> EtfTerm {
    selected_value::into_etf(
        vm.run_scheduled("ho_bif_preempt", fun, &[])
            .unwrap_or_else(|e| {
                panic!(
                    "ho_bif_preempt:{fun}/0 failed: {e:?}\n\
             A crash here means the receive-park inside the HO BIF still \
             promotes to apply_fun_interp_fault (pre-#54 bug)."
                )
            }),
    )
}

fn list_to_vec(t: &EtfTerm) -> Vec<i64> {
    let elements = match t {
        EtfTerm::Nil => return Vec::new(),
        EtfTerm::List { elements, tail } if matches!(tail.as_ref(), EtfTerm::Nil) => elements,
        _ => panic!("expected proper list, got {t:?}"),
    };
    elements.iter().map(int).collect()
}

fn tuple(t: &EtfTerm) -> Vec<EtfTerm> {
    match t {
        EtfTerm::Tuple(e) => e.clone(),
        _ => panic!("expected tuple, got {t:?}"),
    }
}

fn int(t: &EtfTerm) -> i64 {
    selected_value::etf_int(t).unwrap_or_else(|| panic!("expected int, got {t:?}"))
}

fn atom(t: &EtfTerm) -> String {
    match t {
        EtfTerm::Atom(a) => a.as_str().to_owned(),
        _ => panic!("expected atom, got {t:?}"),
    }
}

// ---------------------------------------------------------------------------
// 1. Park survival -- one per continuation group.
// ---------------------------------------------------------------------------

#[test]
fn sort_comparator_park_resumes() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "sort_receive_park")),
        vec![1, 2, 3, 4, 5]
    );
}

#[test]
fn usort_comparator_park_resumes() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "usort_receive_park")),
        vec![1, 2, 3]
    );
}

#[test]
fn merge_comparator_park_resumes() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "merge_receive_park")),
        vec![1, 2, 3, 4, 5, 6]
    );
}

#[test]
fn umerge_comparator_park_resumes() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "umerge_receive_park")),
        vec![1, 2, 3, 4]
    );
}

#[test]
fn filtermap_callback_park_resumes() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "filtermap_receive_park")),
        vec![20, 40]
    );
}

#[test]
fn zipwith_callback_park_resumes() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "zipwith_receive_park")),
        vec![11, 22, 33]
    );
}

#[test]
fn zipwith3_callback_park_resumes() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "zipwith3_receive_park")),
        vec![111, 222]
    );
}

#[test]
fn merge_with_combiner_park_resumes() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "merge_with_receive_park"));
    assert_eq!((int(&e[0]), int(&e[1]), int(&e[2])), (10, 25, 30));
}

#[test]
fn intersect_with_combiner_park_resumes() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "intersect_with_receive_park"));
    assert_eq!((int(&e[0]), int(&e[1]), int(&e[2])), (60, 120, 2));
}

#[test]
fn iterator_fun_comparator_park_resumes() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "iterator_fun_receive_park")),
        vec![1, 2, 3]
    );
}

#[test]
fn update_with3_updater_park_resumes() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "update_with3_receive_park"));
    assert_eq!((int(&e[0]), int(&e[1])), (101, 2));
}

#[test]
fn update_with4_updater_park_resumes() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "update_with4_receive_park"));
    assert_eq!((int(&e[0]), int(&e[1])), (101, 2));
}

/// The external-fun (`fun ?MODULE:bump/1`) updater path: a park inside an
/// external `fun M:F/A` must trap+resume, not run inline. Pre-fix the
/// synchronous fallback drove the external fun via a recursive `dispatch_loop`
/// call, so the park tripped `apply_fun_interp_fault`.
#[test]
fn update_with3_external_fun_updater_park_resumes() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "update_with3_extfun_receive_park"));
    assert_eq!((int(&e[0]), int(&e[1])), (101, 2));
}

// ---------------------------------------------------------------------------
// 2. Interleaving -- the long sort yields, so the sibling makes progress.
// ---------------------------------------------------------------------------

/// A long `lists:sort/2` must NOT monopolise the scheduler: the sibling's
/// `tick` markers are present in the parent mailbox by the time the sort
/// returns. Pre-#54 the sort ran as one giant non-preemptible BIF call and
/// zero markers arrived until it finished; post-#54 it yields and interleaves.
#[test]
fn long_sort_interleaves_with_sibling() {
    let mut vm = build_vm();
    let result = run(&mut vm, "interleave_sort");
    let e = tuple(&result);
    // {SortHead, SortLast, MarkersSeen}
    assert_eq!(int(&e[0]), 1, "sort head must be the smallest element");
    assert_eq!(int(&e[1]), 4000, "sort last must be the largest element");
    assert!(
        int(&e[2]) > 0,
        "sibling must have interleaved at least one marker before the sort \
         returned (got {}); a value of 0 means the sort monopolised the slot \
         (pre-#54 behaviour)",
        int(&e[2])
    );
}

/// A long-running external-fun updater (`fun ?MODULE:spin/1`, many parks) must
/// yield so the sibling interleaves at least one `tick` before update_with
/// returns. Pre-fix the external fun ran inline (synchronous recursive
/// dispatch) and monopolised the slot -- zero markers arrived.
#[test]
fn update_with_external_fun_interleaves_with_sibling() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "interleave_update_with"));
    assert_eq!(
        int(&e[0]),
        200,
        "spin must run to completion (0 + 200 bumps)"
    );
    assert!(
        int(&e[1]) > 0,
        "sibling must interleave at least one marker before update_with returns \
         (got {}); 0 means the external fun monopolised the slot (synchronous \
         fallback, pre-fix behaviour)",
        int(&e[1])
    );
}

// ---------------------------------------------------------------------------
// 3. Mid-iteration exception -- class/reason fidelity, partial result discarded.
// ---------------------------------------------------------------------------

/// `lists:sort(fun(_,_) -> error(boom) end, [..])` raises `error:boom`.
/// The comparator runs through the normal dispatch loop, so the raise
/// propagates with the correct class/reason and the partially-built sort state
/// is dropped with the discarded continuation (no partial value escapes).
/// OTP 29.0.5: `error:boom`.
#[test]
fn sort_comparator_raise_propagates_error_boom() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "sort_comparator_raises"));
    assert_eq!(atom(&e[0]), "error", "class must be error (matches OTP)");
    assert_eq!(atom(&e[1]), "boom", "reason must be boom (matches OTP)");
}

/// Same for a `filtermap/2` callback that raises -- exercises the Group-A
/// resume path's exception unwind.
#[test]
fn filtermap_callback_raise_propagates_error_splat() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "filtermap_callback_raises"));
    assert_eq!(atom(&e[0]), "error");
    assert_eq!(atom(&e[1]), "splat");
}

/// C11 (the inets_probe copying-collector UAF) regression. The exact failing
/// shape from OTP inets httpd header customisation: `lists:filtermap/2` over
/// CONS-bearing elements (`{Key, [Value...]}` tuples) where the user closure
/// allocates per call (forcing a slot-boundary minor GC mid-iteration), then the
/// result spine is fully consumed (`GetList` + element read).
///
/// Pre-fix, the parked filtermap continuation's `input` snapshot shared the
/// caller's young arena cons cells and was NOT in the GC rootset at the
/// PRE-INSTALL slot-boundary collection (it lived in the un-rooted
/// `ApplyFunRequested` error value). A collection there reclaimed a snapshot
/// element out from under the continuation -- a use-after-free that, under the
/// C4 flip, corrupted the customised header list (the `op_select_val` poison
/// crash in `http_request:headers/3`). The fix detaches the continuation
/// off-heap before that GC. This test drives the same shape with a deterministic
/// answer so a regressed element surfaces as a wrong sum (or a hard crash under
/// `DREAMVM_GC_LEAK_POISON`).
///
/// `Pairs` is built at runtime and passed as an arg so erlc cannot constant-fold
/// the filtermap to a literal (a folded filtermap never exercises the dispatch
/// trap+resume path -- the constant-folding fixture lesson).
#[test]
fn filtermap_cons_gc_survives_no_dangling_under_flip() {
    let vm = build_vm();

    // Pairs = [{1, [10, 20]}, {2, [30]}, {3, [40, 50]}].
    // consume folds Acc + Key + sum(Value) over the customised result, whose
    // values gain a leading 99 per element (the closure prepends 99):
    //   keys: 1 + 2 + 3 = 6
    //   values (with prepended 99 each): (99+10+20) + (99+30) + (99+40+50)
    //         = 129 + 129 + 189 = 447
    //   total = 6 + 447 = 453
    let int_term = |value: i64| {
        if let Ok(small) = u8::try_from(value) {
            EtfTerm::SmallInteger(small)
        } else {
            EtfTerm::Integer(i32::try_from(value).expect("fixture integer"))
        }
    };
    let pair = |k: i64, vals: &[i64]| {
        let value_list = EtfTerm::List {
            elements: vals.iter().copied().map(int_term).collect(),
            tail: Box::new(EtfTerm::Nil),
        };
        EtfTerm::Tuple(vec![int_term(k), value_list])
    };
    // Many elements, each with a small cons value, so a slot-boundary GC fires
    // on essentially every park -- including the FIRST (pre-install) park, the
    // window the C11 UAF lived in. Expected sum:
    //   keys: sum(1..N)
    //   values: each element i carries [i*10] -> with the closure's prepended 99
    //           the consumed value sum is sum_i (99 + i*10).
    const N: i64 = 40;
    let pairs = EtfTerm::List {
        elements: (1..=N).map(|k| pair(k, &[k * 10])).collect(),
        tail: Box::new(EtfTerm::Nil),
    };
    let key_sum: i64 = (1..=N).sum();
    let value_sum: i64 = (1..=N).map(|i| 99 + i * 10).sum();
    let expected = key_sum + value_sum;

    let result = selected_value::run_etf(
        &vm,
        "ho_bif_preempt",
        "filtermap_cons_gc_survives",
        &[pairs],
    )
    .expect(
        "filtermap_cons_gc_survives/1 must not crash -- a crash here is the C11 \
             inets_probe filtermap-continuation use-after-free under the copying collector",
    );

    assert_eq!(
        selected_value::small(&result),
        Some(expected),
        "filtermap-over-cons result must be byte-correct (a wrong value is silent \
         corruption of the customised list spine -- the C11 UAF)"
    );
}
