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
//! ADR 0008: real `.beam` fixture compiled against OTP 29.0.1.

use dreamvm::Vm;
use dreamvm_term::ReprView;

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

fn run(vm: &mut Vm, fun: &str) -> dreamvm_term::Term {
    vm.run_scheduled("ho_bif_preempt", fun, &[])
        .unwrap_or_else(|e| {
            panic!(
                "ho_bif_preempt:{fun}/0 failed: {e:?}\n\
             A crash here means the receive-park inside the HO BIF still \
             promotes to apply_fun_interp_fault (pre-#54 bug)."
            )
        })
}

fn list_to_vec(t: &dreamvm_term::Term) -> Vec<i64> {
    let mut v = Vec::new();
    let mut cur = t;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, tl) => {
                match h.view() {
                    ReprView::Int(n) => v.push(n),
                    other => panic!("expected Int element, got {other:?}"),
                }
                cur = tl;
            }
            other => panic!("expected proper list, got {other:?}"),
        }
    }
    v
}

fn tuple(t: &dreamvm_term::Term) -> Vec<dreamvm_term::Term> {
    match t.view() {
        ReprView::Tuple(e) => e.to_vec(),
        other => panic!("expected tuple, got {other:?}"),
    }
}

fn int(t: &dreamvm_term::Term) -> i64 {
    match t.view() {
        ReprView::Int(n) => n,
        other => panic!("expected int, got {other:?}"),
    }
}

fn atom(t: &dreamvm_term::Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        other => panic!("expected atom, got {other:?}"),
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

// ---------------------------------------------------------------------------
// 3. Mid-iteration exception -- class/reason fidelity, partial result discarded.
// ---------------------------------------------------------------------------

/// `lists:sort(fun(_,_) -> error(boom) end, [..])` raises `error:boom`.
/// The comparator runs through the normal dispatch loop, so the raise
/// propagates with the correct class/reason and the partially-built sort state
/// is dropped with the discarded continuation (no partial value escapes).
/// OTP 29.0.1: `error:boom`.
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
