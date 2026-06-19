//! Wire-decoded fun apply: a closure round-tripped through
//! `term_to_binary` / `binary_to_term` then applied must resolve to its loaded
//! module's lambda and run -- it must NOT raise `badarg`.
//!
//! This is the in-VM minimal reproduction of the distributed
//! `erpc:call(Peer, Fun)` divergence (`rpc_erpc_surface_diff`): the closure
//! payload of an `erpc:call`/`erpc:multicall` ships as a `NEW_FUN_EXT` over
//! distribution, the remote spawn succeeds, but `erlang:apply(DecodedFun, [])`
//! raised `badarg` where C BEAM runs the fun. `binary_to_term` decodes a fun
//! through the SAME `dreamvm-etf` path distribution uses
//! (`conv::etf_to_dream`), producing a `FunKind::Local` closure with the
//! `u32::MAX` "resolve at call time" `fun_label` sentinel and a placeholder
//! `function` atom -- so a single-node `term_to_binary`/`binary_to_term`
//! round-trip exercises the exact resolution the fix wires up.
//!
//! OTP 29.0.1 oracle (verified live, `erlc` + `erl -noshell`):
//!   roundtrip_closure/0    -> 43            (captured X = 42, body X + 1)
//!   roundtrip_zero_arity/0 -> wire_fun_ran
//!   roundtrip_call_arg/0   -> 49            (1-arg closure applied to 7)
//!   roundtrip_external/0   -> 30            (external `fun M:F/A`, add/2)

use dreamvm_term::Term;
use dreamvm_test_harness::Harness;

const FIXTURE: &str = "fun_roundtrip_apply_test";

fn run(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("fun_roundtrip_apply_test fixture must load");
    harness
        .run_scheduled(FIXTURE, function, &[])
        .result
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

#[test]
fn wire_decoded_closure_with_captured_var_applies() {
    // A 0-arity closure capturing X = 42, body `X + 1`, encoded as NEW_FUN_EXT
    // with one free var, decoded, then applied. Pre-fix this raised badarg
    // (the decoded fun's u32::MAX label + placeholder function atom resolved to
    // neither an external MFA nor a real closure label).
    assert_eq!(
        run("roundtrip_closure"),
        Term::from(43i64),
        "a wire-decoded closure capturing a free var must resolve to its loaded \
         lambda and run (OTP 29.0.1: 43), not raise badarg"
    );
}

#[test]
fn wire_decoded_zero_capture_closure_applies() {
    // A 0-arity, 0-capture closure: the simplest NEW_FUN_EXT shape.
    assert_eq!(
        run("roundtrip_zero_arity"),
        atom("wire_fun_ran"),
        "a wire-decoded 0-capture closure must run (OTP 29.0.1: wire_fun_ran)"
    );
}

#[test]
fn wire_decoded_closure_applied_to_argument() {
    // A 1-arity closure round-tripped then applied to 7 (body N * 7 = 49).
    // Covers the wire-decoded fun's callable arity + the call-arg register
    // layout, not just the 0-arity path.
    assert_eq!(
        run("roundtrip_call_arg"),
        Term::from(49i64),
        "a wire-decoded 1-arity closure must apply to its argument (OTP 29.0.1: 49)"
    );
}

#[test]
fn wire_decoded_external_fun_applies() {
    // An external `fun M:F/A` (EXPORT_EXT) round-tripped then applied. This
    // path already dispatched by MFA; pinned so the local-fun fix does not
    // regress external-fun resolution.
    assert_eq!(
        run("roundtrip_external"),
        Term::from(30i64),
        "a wire-decoded external `fun M:F/A` must still dispatch by MFA \
         (OTP 29.0.1: 30)"
    );
}
