//! #54 chunk 7: receive-park inside `ets:foldl` regression pin.
//!
//! Explicitly tests the trap+resume path for a closure that calls
//! `receive after 0` inside `ets:foldl/3`.
//!
//! ## What this pins
//!
//! The backlog flags: "implicit-pass via acceptance but no explicit test pins
//! the closure park+resume cycle inside a native HO BIF".  This test is that
//! explicit pin.
//!
//! Pre-#54: `ets:foldl` ran the closure via `apply_fun_inner`, which called
//! `dispatch_loop` recursively with `preemptible = false`.  `receive after 0`
//! returns `InterpError::WaitingForTimeout`, which `apply_fun_inner` could not
//! surface -- it promoted the signal to `apply_fun_interp_fault`.
//!
//! Post-#54 (chunks 4-5): `ets:foldl` uses `setup_closure_entry` +
//! `NativeOutcome::ApplyFunCall { cont: EtsFold { ... } }`.  The closure body
//! runs through the normal preemptible dispatch loop.  `receive after 0`
//! parks via `InterpError::WaitingForTimeout`; the scheduler arms a zero-ms
//! timer, fires it on the next tick, resumes the closure at `timeout_ip`
//! (the `after` branch), and the fold continues.  Five items = five
//! park+resume cycles.
//!
//! ## Expected result
//!
//! `ets_foldl_receive_park_test:fold_with_after_zero/0` returns a proper Erlang
//! list `[50, 40, 30, 20, 10]` -- the values in reverse traversal order (ets
//! ordered_set walks keys 1..5 in order; each value `I*10` is prepended to the
//! accumulator so the final list is reversed).
//!
//! OTP verification (OTP 28.3):
//!   erl -noshell -eval \
//!     "T=ets:new(t,[ordered_set]),
//!      [ets:insert(T,{I,I*10})||I<-lists:seq(1,5)],
//!      R=ets:foldl(fun({_,V},A)->receive after 0->ok end,[V|A] end,[],T),
//!      io:format(\"~p~n\",[R]),halt(0)."
//!   % [50,40,30,20,10]

use dreamvm::Vm;
use dreamvm_term::ReprView;

#[test]
fn ets_foldl_closure_receive_after_zero_parks_and_resumes() {
    let mut vm = Vm::new();

    // lists.beam is needed for lists:seq/2 and lists:foreach/2 called from
    // fold_with_after_zero/0 during table setup.
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/lists"))
        .expect("otp/lists must load");

    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "ets_foldl_receive_park_test",
    ))
    .expect("ets_foldl_receive_park_test.beam must load");

    let result = vm
        .run_scheduled("ets_foldl_receive_park_test", "fold_with_after_zero", &[])
        .expect(
            "fold_with_after_zero/0 must complete: if it crashes, the receive after 0 \
             inside ets:foldl is still promoting to apply_fun_interp_fault (pre-#54 bug)",
        );

    // Expected: [50, 40, 30, 20, 10] as a proper list.
    // ordered_set walks keys 1..5 in ascending order; each [Val | Acc]
    // prepend reverses the fold, yielding [50, 40, 30, 20, 10].
    fn to_vec(t: &dreamvm_term::Term) -> Vec<i64> {
        let mut v = Vec::new();
        let mut cur = t;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(pair_h, pair_t) => {
                    let (head, tail) = (pair_h, pair_t);
                    match head.view() {
                        ReprView::Int(n) => v.push(n),
                        _ => panic!("expected Int head, got {head:?}"),
                    }
                    cur = tail;
                }
                other => panic!("expected proper list, got {other:?}"),
            }
        }
        v
    }

    let got = to_vec(&result);
    assert_eq!(
        got,
        vec![50, 40, 30, 20, 10],
        "fold_with_after_zero/0 returned {got:?}; expected [50,40,30,20,10]. \
         Each of the five items caused a park+resume cycle on `receive after 0`."
    );
}
