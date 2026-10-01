//! Map term-ordering differential against OTP 29.0.5 (ADR 0008).
//!
//! # The rule
//!
//! BEAM orders two maps by **size**, then by their **key sets in ascending
//! term order**, then by their **values in ascending key order**. Keys are
//! compared in the exact order (a numerically-equal integer sorts before the
//! float); values inherit the caller's arithmetic/exact mode.
//!
//! # Why this test lives at the top of the stack
//!
//! One comparator backs `<`, `=<`, `>`, `>=`, `==`, `/=`, `lists:sort/1,2`,
//! `lists:max/min`, `lists:merge`, `ordsets`, `gb_trees`, `gb_sets`, and ETS
//! `ordered_set` insertion and iteration. A unit test on `Term: Ord` proves
//! the comparator; only a live VM proves that every one of those surfaces
//! actually routes through it. `map_term_order_diff:check/0` drives all of
//! them and compares the results against the values OTP 29.0.5 produced for
//! the same module, returning `ok` or `{mismatch, [{Probe, Want, Got}]}`.
//!
//! The expectations live in the fixture's own `expected/0`, so the identical
//! module is the oracle on both sides: running `map_term_order_diff:check()`
//! under the `mise.toml`-pinned `erl` also returns `ok`. Never edit an
//! expectation to match a DREAM result -- fix the comparator (ADR 0008).

use dreamvm::Vm;

#[path = "support/selected_value.rs"]
mod selected_value;

/// Boot a VM with the ordered containers the differential drives.
///
/// `ets` provides the Erlang `tab2list/1` wrapper around its native BIFs.
fn build_vm() -> Vm {
    let mut vm = Vm::new();
    for module in ["lists", "maps", "ordsets", "gb_trees", "gb_sets", "ets"] {
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes(module)
            .unwrap_or_else(|| panic!("otp/{module} fixture present"));
        vm.load_bytes(bytes)
            .unwrap_or_else(|e| panic!("otp/{module}.beam must load: {e:?}"));
    }
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("map_term_order_diff"))
        .expect("map_term_order_diff.beam must load");
    vm
}

#[test]
fn map_ordering_matches_otp_across_every_ordered_surface() {
    let vm = build_vm();
    let result = vm
        .run_scheduled("map_term_order_diff", "check", &[])
        .unwrap_or_else(|error| match error {
            dreamvm::VmError::CallError(error) => match *error {
                dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                    let (class, flags, reason, stacktrace) = exception.into_parts();
                    let reason = dreamvm_etf::owned_to_etf(reason);
                    let stacktrace = dreamvm_etf::owned_to_etf(stacktrace);
                    panic!(
                        "map_term_order_diff:check/0 raised {class:?} ({flags:?}); \
                         reason ETF: {reason:?}; stack ETF: {stacktrace:?}"
                    );
                }
                error => panic!("map_term_order_diff:check/0 must run: {error:?}"),
            },
            error => panic!("map_term_order_diff:check/0 must run: {error:?}"),
        });

    if selected_value::atom(&result) != Some("ok") {
        let result = dreamvm_etf::owned_to_etf(result);
        panic!(
            "map order diverged from OTP 29.0.5; each entry is \
             {{Probe, OtpResult, DreamResult}}:\n{result:?}"
        );
    }
}
