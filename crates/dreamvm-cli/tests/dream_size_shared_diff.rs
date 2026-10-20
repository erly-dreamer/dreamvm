//! Real BEAM differential for `erts_debug:size_shared/1`.

mod support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

id(X) -> X.

pr(Tag, Term) ->
    Size = erts_debug:size_shared(Term),
    Flat = erts_debug:flat_size(Term),
    io:format("~s|~p|~p~n", [Tag, Size, Flat]).

main(_) ->
    % 1. Immediates
    pr("int", id(42)),
    pr("neg_int", id(-100)),
    pr("atom", id(some_atom)),
    pr("nil", id([])),

    % 2. Lists & shared cons
    C1 = [id(1) | id(2)],
    pr("cons_simple", C1),
    pr("cons_shared", [C1 | C1]),

    L1 = [id(1), id(2), id(3)],
    pr("list_simple", L1),
    pr("list_shared", [L1, L1]),

    % 3. Tuples & shared tuples
    T1 = {id(1), id(2), id(3)},
    pr("tuple_simple", T1),
    pr("tuple_shared", {T1, T1}),

    % 4. Deep DAG sharing
    A = {id(1), id(2)},
    B = {A, A},
    pr("dag_shared", {B, B}),

    % 5. Shared large binary (refc binary)
    Bin = list_to_binary(lists:duplicate(128, 65)),
    pr("bin_simple", Bin),
    pr("bin_shared", {Bin, Bin}),

    % 6. Flat maps
    M1 = #{id(a) => id(1), id(b) => id(2)},
    pr("map_simple", M1),
    pr("map_shared", {M1, M1}),

    % 7. Undef arity check
    BadArity = try erts_debug:size_shared(1, 2) of
        _ -> unexpected
    catch
        error:undef -> undef
    end,
    io:format("bad_arity|~p|0~n", [BadArity]),

    ok.
"#;

#[test]
fn size_shared_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("size-shared-diff", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM size_shared diverged from pinned OTP",
    );
}
