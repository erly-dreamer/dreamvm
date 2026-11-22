//! Real BEAM differential for `erts_debug:size_shared/1` verifying the DAG
//! sharing laws without pinning exact ERTS struct word counts:
//! - immediates and literals contribute `0`;
//! - non-empty runtime compounds have `0 < size_shared <= flat_size`;
//! - shared subterms satisfy `size_shared({X, X}) < flat_size({X, X})` and
//!   `size_shared({X, X, X}) - size_shared({X, X}) <= 2`;
//! - `erts_debug:size_shared/2` raises `undef`.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use support::{otp_root, result_lines, run_dream_escript, run_otp_escript};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

id(X) -> X.

pr(Tag, Term) ->
    Size = erts_debug:size_shared(Term),
    Flat = erts_debug:flat_size(Term),
    io:format("~s|~p|~p~n", [Tag, Size, Flat]).

lit() -> {literal_tuple, [1, 2, 3], #{a => 1}}.

main(_) ->
    % 1. Immediates & literals
    pr("int", id(42)),
    pr("neg_int", id(-100)),
    pr("atom", id(some_atom)),
    pr("nil", id([])),
    pr("lit", lit()),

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
    pr("tuple_triple", {T1, T1, T1}),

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

fn parse_rows(lines: &[String]) -> BTreeMap<String, (String, String)> {
    lines
        .iter()
        .map(|l| {
            let mut parts = l.split('|');
            let tag = parts.next().expect("tag").to_owned();
            let s = parts.next().expect("size").to_owned();
            let f = parts.next().expect("flat").to_owned();
            (tag, (s, f))
        })
        .collect()
}

fn assert_dag_laws(label: &str, rows: &BTreeMap<String, (String, String)>) {
    let nums = |tag: &str| -> (u64, u64) {
        let (s, f) = &rows[tag];
        (
            s.parse().expect("size_shared integer"),
            f.parse().expect("flat_size integer"),
        )
    };
    for imm in ["int", "neg_int", "atom", "nil"] {
        assert_eq!(nums(imm), (0, 0), "{label}: immediate {imm} must be (0, 0)");
    }
    let (lit_s, lit_f) = nums("lit");
    assert_eq!(lit_s, 0, "{label}: literal size_shared must be 0");
    assert!(lit_f > 0, "{label}: literal flat_size must be > 0");

    for simple in [
        "cons_simple",
        "list_simple",
        "tuple_simple",
        "bin_simple",
        "map_simple",
    ] {
        let (s, f) = nums(simple);
        assert!(
            s > 0 && s <= f,
            "{label}: {simple} expected 0 < size_shared ({s}) <= flat_size ({f})"
        );
    }
    for shared in [
        "cons_shared",
        "list_shared",
        "tuple_shared",
        "tuple_triple",
        "dag_shared",
        "bin_shared",
        "map_shared",
    ] {
        let (s, f) = nums(shared);
        assert!(
            s > 0 && s < f,
            "{label}: {shared} expected 0 < size_shared ({s}) < flat_size ({f})"
        );
    }
    let (s2, _) = nums("tuple_shared");
    let (s3, _) = nums("tuple_triple");
    assert!(
        s3 >= s2 && s3 - s2 <= 2,
        "{label}: size_shared({{X,X,X}}) - size_shared({{X,X}}) = {} - {} must be <= 2",
        s3,
        s2
    );
    assert_eq!(
        rows["bad_arity"].0, "undef",
        "{label}: bad_arity must raise undef"
    );
}

#[test]
fn size_shared_obeys_dag_sharing_laws_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("size-shared-diff", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp_rows = parse_rows(&result_lines(&otp_out));
    let dream_rows = parse_rows(&result_lines(&dream_out));

    assert_dag_laws("OTP", &otp_rows);
    assert_dag_laws("DREAM", &dream_rows);
    assert_eq!(
        dream_rows.keys().collect::<Vec<_>>(),
        otp_rows.keys().collect::<Vec<_>>()
    );
}
