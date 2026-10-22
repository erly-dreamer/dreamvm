//! Loaded OTP lists/maps preserve callback results and exception semantics.
//!
//! Zero-timeout receives complete inline and do not prove receive parking.
//! The external update_with callback performs bounded work and records a
//! sibling marker inside the call to prove scheduler preemption. Exception
//! tests retain exact class and reason assertions against OTP 29.0.5.
//!
//! The fixture is compiled against the mise-pinned OTP toolchain.

use dreamvm::Vm;
use erly_etf::Term as EtfTerm;

#[path = "support/selected_value.rs"]
mod selected_value;

fn build_vm() -> Vm {
    let mut vm = Vm::new();
    let otp =
        dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP must be installed");
    vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(
        otp.ebin_dirs().expect("pinned OTP code path"),
    ));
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
            .unwrap_or_else(|e| panic!("ho_bif_preempt:{fun}/0 must complete: {e:?}")),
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
// 1. Callback results with inline zero-timeout receives.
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

/// Check the external updater result with an inline zero-timeout receive.
/// This case does not prove receive parking or callback preemption.
#[test]
fn update_with3_external_fun_updater_park_resumes() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "update_with3_extfun_receive_park"));
    assert_eq!((int(&e[0]), int(&e[1])), (101, 2));
}

// ---------------------------------------------------------------------------
// 2. Sort smoke check and external callback preemption.
// ---------------------------------------------------------------------------

/// Check the sort result and sibling markers collected after sibling shutdown.
/// This case alone does not isolate progress during the sort call.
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
        "sibling must produce at least one marker before shutdown completes (got {})",
        int(&e[2])
    );
}

/// The real external callback performs enough recursive work to exceed a
/// reduction quantum while preserving its exact 200 bumps. Its sibling is
/// admitted before the call and starts marker production inside the callback.
/// The callback records a tick before returning through maps:update_with.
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
        "sibling must produce a marker before the external callback returns (got {})",
        int(&e[1])
    );
}

// ---------------------------------------------------------------------------
// 3. Callback exceptions retain exact class and reason.
// ---------------------------------------------------------------------------

/// The loaded lists:sort/2 propagates the comparator's error:boom.
/// Check the exact exception class and reason against OTP 29.0.5.
#[test]
fn sort_comparator_raise_propagates_error_boom() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "sort_comparator_raises"));
    assert_eq!(atom(&e[0]), "error", "class must be error (matches OTP)");
    assert_eq!(atom(&e[1]), "boom", "reason must be boom (matches OTP)");
}

/// The loaded lists:filtermap/2 propagates the callback's error:splat.
#[test]
fn filtermap_callback_raise_propagates_error_splat() {
    let mut vm = build_vm();
    let e = tuple(&run(&mut vm, "filtermap_callback_raises"));
    assert_eq!(atom(&e[0]), "error");
    assert_eq!(atom(&e[1]), "splat");
}

/// Check cons-bearing runtime input through loaded lists:filtermap/2 while
/// callbacks allocate, then consume the complete result and check its sum.
/// Passing runtime input prevents constant folding of the filtermap input.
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
