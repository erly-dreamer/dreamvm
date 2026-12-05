#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::beam_ops::{BeamExecResult, execute_beam_mfa};
use dreamvm_core_heap::binary::read_binary;
use dreamvm_core_word::{
    ATOM_BADARITH, ATOM_BADMATCH, ATOM_CASE_CLAUSE, ATOM_ERROR, ATOM_FALSE, ATOM_FUNCTION_CLAUSE,
    ATOM_IF_CLAUSE, ATOM_TRUE, AtomTable, RawWord, SPACE_LITERAL,
};

fn fixture_beam_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-support/fixtures")
        .join(name)
}

fn load_fixture(server: &mut CodeServer, atoms: &AtomTable, file_name: &str) {
    let bytes = std::fs::read(fixture_beam_path(file_name))
        .unwrap_or_else(|e| panic!("failed to read fixture {file_name}: {e}"));
    let module = load_beam_module(&bytes, atoms)
        .unwrap_or_else(|e| panic!("failed to load {file_name}: {e:?}"));
    server.register_module(module);
}

fn unwrap_ok_word(res: Option<BeamExecResult>) -> (dreamvm_core_actor::Actor, RawWord) {
    match res.expect("execution must terminate") {
        BeamExecResult::Ok { actor, value } => (actor, value),
        other => panic!("expected Ok result, got {other:?}"),
    }
}

#[test]
fn real_committed_beam_fixtures_arith_fib_select_arity_guards_and_compare() {
    let atoms = AtomTable::with_bootstrap();
    let mut server = CodeServer::new();

    for fixture in [
        "arith.beam",
        "fib.beam",
        "cons_ops_test.beam",
        "select_arity_test.beam",
        "guards.beam",
        "compare.beam",
    ] {
        load_fixture(&mut server, &atoms, fixture);
    }

    // 1. `arith.beam`
    let (_, sum) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "arith",
        "add",
        &[RawWord::small(1_000_000_000_000), RawWord::small(-250_000)],
        32,
        64,
    ));
    assert_eq!(sum, RawWord::small(999_999_750_000));

    let (_, prod) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "arith",
        "mul",
        &[RawWord::small(-123_456), RawWord::small(789)],
        32,
        64,
    ));
    assert_eq!(prod, RawWord::small(-123_456 * 789));

    let (_, quot) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "arith",
        "div_",
        &[RawWord::small(-17), RawWord::small(5)],
        32,
        64,
    ));
    assert_eq!(quot, RawWord::small(-3));

    let (_, rem) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "arith",
        "rem_",
        &[RawWord::small(-17), RawWord::small(5)],
        32,
        64,
    ));
    assert_eq!(rem, RawWord::small(-2));

    match execute_beam_mfa(
        &server,
        &atoms,
        "arith",
        "div_",
        &[RawWord::small(10), RawWord::small(0)],
        32,
        64,
    )
    .unwrap()
    {
        BeamExecResult::Exception { class, reason, .. } => {
            assert_eq!(class, RawWord::atom(ATOM_ERROR));
            assert_eq!(reason, RawWord::atom(ATOM_BADARITH));
        }
        other => panic!("expected badarith on div by zero, got {other:?}"),
    }

    // 2. `fib.beam` across tight Young heap + preemptive multi-turn reduction budgets
    let (_, fib0) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "fib",
        "fib",
        &[RawWord::small(0)],
        16,
        32,
    ));
    assert_eq!(fib0, RawWord::small(0));

    let (_, fib16) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "fib",
        "fib",
        &[RawWord::small(16)],
        16,
        32,
    ));
    assert_eq!(fib16, RawWord::small(987));

    // 3. `guards.beam` — all type tests, `is_tagged_tuple`, `init_yregs`, `swap`, and `function_clause`!
    for true_fn in [
        "is_number_true",
        "is_float_true",
        "is_list_true",
        "is_tuple_true",
        "is_binary_true",
        "is_pid_true",
        "is_reference_true",
        "is_boolean_true",
        "is_boolean_false_atom",
        "is_map_true",
    ] {
        let (_, v) = unwrap_ok_word(execute_beam_mfa(
            &server,
            &atoms,
            "guards",
            true_fn,
            &[],
            32,
            64,
        ));
        assert_eq!(v, RawWord::atom(ATOM_TRUE), "{true_fn} must return true");
    }
    for false_fn in [
        "is_number_false",
        "is_float_false",
        "is_list_false",
        "is_tuple_false",
        "is_binary_false",
        "is_pid_false",
        "is_reference_false",
        "is_boolean_false",
        "is_map_false",
        "is_port_false",
    ] {
        let (_, v) = unwrap_ok_word(execute_beam_mfa(
            &server,
            &atoms,
            "guards",
            false_fn,
            &[],
            32,
            64,
        ));
        assert_eq!(v, RawWord::atom(ATOM_FALSE), "{false_fn} must return false");
    }

    let (_, init_y) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "guards",
        "init_yregs_probe",
        &[],
        32,
        64,
    ));
    assert_eq!(init_y, RawWord::small(41));

    let (swap_actor, swap_res) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "guards",
        "swap_probe",
        &[],
        32,
        64,
    ));
    swap_actor
        .exec
        .heap
        .with_turn_read(swap_res, |read, bw| {
            assert_eq!(
                read.tuple_element_1based(bw, 1).unwrap().raw(),
                RawWord::atom(ATOM_TRUE)
            );
            assert_eq!(
                read.tuple_element_1based(bw, 2).unwrap().as_small(),
                Some(41)
            );
        })
        .unwrap();

    match execute_beam_mfa(
        &server,
        &atoms,
        "guards",
        "classify_strict",
        &[RawWord::EMPTY_TUPLE],
        32,
        64,
    )
    .unwrap()
    {
        BeamExecResult::Exception { class, reason, .. } => {
            assert_eq!(class, RawWord::atom(ATOM_ERROR));
            assert_eq!(reason, RawWord::atom(ATOM_FUNCTION_CLAUSE));
        }
        other => panic!("expected function_clause, got {other:?}"),
    }

    // 4. `select_arity_test.beam`
    let (_, arity_empty) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "select_arity_test",
        "call_arity",
        &[RawWord::EMPTY_TUPLE],
        32,
        64,
    ));
    assert_eq!(arity_empty, RawWord::atom(atoms.intern("other")));

    // 5. `compare.beam` (runtime min/max identity in both argument orders;
    // relational equality). The `/0` `*_numeric_first` probes fold to
    // constants in the committed `.beam`, so the numeric identity is pinned
    // through the `/2` exports with runtime arguments: the smaller value in
    // each argument order, then the float-first numeric tie through the
    // fixture's opaque-argument wrappers.
    let (_, max_num) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "compare",
        "max_numeric_first",
        &[],
        32,
        64,
    ));
    assert_eq!(max_num, RawWord::atom(ATOM_TRUE));

    let (_, min_num) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "compare",
        "min_numeric_first",
        &[],
        32,
        64,
    ));
    assert_eq!(min_num, RawWord::atom(ATOM_TRUE));

    // `min_first(A, B)` reports whether `erlang:min(A, B)` returns A; OTP
    // returns the second argument whenever it compares strictly smaller, so
    // the second-order calls disagree in both directions.
    let (_, min_first_order) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "compare",
        "min_first",
        &[RawWord::small(1), RawWord::small(2)],
        32,
        64,
    ));
    assert_eq!(min_first_order, RawWord::atom(ATOM_TRUE));

    let (_, min_second_order) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "compare",
        "min_first",
        &[RawWord::small(2), RawWord::small(1)],
        32,
        64,
    ));
    assert_eq!(min_second_order, RawWord::atom(ATOM_FALSE));

    let (_, max_first_order) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "compare",
        "max_first",
        &[RawWord::small(1), RawWord::small(2)],
        32,
        64,
    ));
    assert_eq!(max_first_order, RawWord::atom(ATOM_FALSE));

    let (_, max_second_order) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "compare",
        "max_first",
        &[RawWord::small(2), RawWord::small(1)],
        32,
        64,
    ));
    assert_eq!(max_second_order, RawWord::atom(ATOM_TRUE));

    // Float-first numeric tie (min(1.0, 1) =:= 1.0 and max(1.0, 1) =:= 1.0):
    // both true on the pinned OTP.
    for tie_fn in ["min_float_tie_first", "max_float_tie_first"] {
        let (_, v) = unwrap_ok_word(execute_beam_mfa(
            &server,
            &atoms,
            "compare",
            tie_fn,
            &[],
            32,
            64,
        ));
        assert_eq!(v, RawWord::atom(ATOM_TRUE), "{tie_fn} must return true");
    }

    let (_, atom_lt) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "compare",
        "lt",
        &[
            RawWord::atom(atoms.intern("alpha")),
            RawWord::atom(atoms.intern("beta")),
        ],
        32,
        64,
    ));
    assert_eq!(atom_lt, RawWord::atom(ATOM_TRUE));
}

#[test]
fn otp29_erlc_differential_space_literal_select_val_trim_and_update_record() {
    let scratch_dir =
        std::env::temp_dir().join(format!("dreamvm_micro_core_c7_{}", std::process::id()));
    std::fs::create_dir_all(&scratch_dir).unwrap();
    let erl_path = scratch_dir.join("otp29_c7_diff.erl");
    let beam_path = scratch_dir.join("otp29_c7_diff.beam");

    let erl_src = r#"-module(otp29_c7_diff).
-export([
    literal_bundle/0,
    large_bin_literal/0,
    dense_switch/1,
    sparse_atom_switch/1,
    trim_and_record_pipeline/1,
    gc_list_sum/1,
    trigger_badmatch/1,
    trigger_case_clause/1,
    trigger_if_clause/1
]).

-record(state, {tag = init, count = 0, acc = 0, meta = ok}).

literal_bundle() ->
    %% Tuple + list + >32-bit i61 Small + FlatMap in LitT (`SPACE_LITERAL`).
    BigSmall = (1 bsl 50) + 77777,
    {lit_hdr, [10, 20, BigSmall], #{alpha => 111, beta => 222}}.

large_bin_literal() ->
    <<"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef_TAIL73">>.

dense_switch(X) ->
    case X of
        10 -> 1001;
        11 -> 1002;
        12 -> 1003;
        13 -> 1004;
        14 -> 1005;
        15 -> 1006;
        _ -> -99
    end.

sparse_atom_switch(A) ->
    case A of
        north -> 1;
        south -> 2;
        east -> 3;
        west -> 4;
        zenith -> 5;
        _ -> 0
    end.

step_id(X) -> X + 3.

trim_and_record_pipeline(N) ->
    A = step_id(N),
    B = step_id(A * 2),
    %% A is dead after computing S0, exercising `trim` across subsequent calls!
    S0 = #state{count = A, acc = B},
    C = step_id(B),
    S1 = S0#state{acc = S0#state.acc + C, meta = done},
    S1#state.count * 1000 + S1#state.acc.

%% Each of N rounds builds and sums a short list and drops it, so garbage
%% outpaces the bounded live set.
gc_list_sum(N) -> gc_rounds(N, 0).

gc_rounds(0, Acc) -> Acc;
gc_rounds(K, Acc) -> gc_rounds(K - 1, Acc + K * sum_list(build_list(8, []), 0)).

build_list(0, Acc) -> Acc;
build_list(K, Acc) -> build_list(K - 1, [K | Acc]).

sum_list([], Acc) -> Acc;
sum_list([H | T], Acc) -> sum_list(T, Acc + H).

trigger_badmatch(X) ->
    {ok, V} = X,
    V.

trigger_case_clause(X) ->
    case X of
        ok -> 1
    end.

trigger_if_clause(X) ->
    if
        X > 10 -> 1
    end.
"#;
    std::fs::write(&erl_path, erl_src).unwrap();

    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let erl = otp.executable("erl").expect("erl executable");

    let erlc_status = Command::new(erlc)
        .args([
            "-o",
            scratch_dir.to_str().unwrap(),
            erl_path.to_str().unwrap(),
        ])
        .status()
        .expect("erlc must run");
    assert!(erlc_status.success(), "erlc compilation failed");

    // Query pinned OTP 29 oracle directly!
    let eval_expr = "io:format(\"~w ~w ~w ~w ~w ~w\", [\
        byte_size(otp29_c7_diff:large_bin_literal()), \
        otp29_c7_diff:dense_switch(13), \
        otp29_c7_diff:dense_switch(99), \
        otp29_c7_diff:sparse_atom_switch(west), \
        otp29_c7_diff:trim_and_record_pipeline(7), \
        otp29_c7_diff:gc_list_sum(300)\
    ]), halt(0).";
    let otp_out = Command::new(erl)
        .args([
            "-noshell",
            "-pa",
            scratch_dir.to_str().unwrap(),
            "-eval",
            eval_expr,
            "-env",
            "ERL_CRASH_DUMP",
            "/dev/null",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .expect("erl must run");
    assert!(otp_out.status.success());
    let oracle_nums: Vec<i64> = String::from_utf8(otp_out.stdout)
        .unwrap()
        .split_whitespace()
        .map(|t| t.parse::<i64>().unwrap())
        .collect();
    assert_eq!(oracle_nums.len(), 6);

    let atoms = AtomTable::with_bootstrap();
    let mut server = CodeServer::new();
    let beam_bytes = std::fs::read(&beam_path).unwrap();
    let module = load_beam_module(&beam_bytes, &atoms).unwrap();
    server.register_module(module);

    // Verify `literal_bundle/0` returns a zero-copy `SPACE_LITERAL` tuple with `> 2^31` `Small`!
    let (lit_actor, lit_val) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "otp29_c7_diff",
        "literal_bundle",
        &[],
        16,
        32,
    ));
    assert_eq!(lit_val.ptr_space(), SPACE_LITERAL);
    assert_eq!(
        lit_actor.exec.heap.young_used(),
        0,
        "SPACE_LITERAL return allocates 0 Young words"
    );
    lit_actor
        .exec
        .heap
        .with_turn_read(lit_val, |read, bw| {
            let list = read.tuple_element_1based(bw, 2).unwrap();
            let (_, r1) = read.as_cons(list).unwrap();
            let (_, r2) = read.as_cons(r1).unwrap();
            let (big_small, _) = read.as_cons(r2).unwrap();
            assert_eq!(big_small.as_small(), Some((1_i64 << 50) + 77_777));
        })
        .unwrap();

    // Verify `> 64 B` `SPACE_LITERAL` binary unpacks cleanly and matches OTP `byte_size`!
    let (bin_actor, bin_val) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "otp29_c7_diff",
        "large_bin_literal",
        &[],
        16,
        32,
    ));
    assert_eq!(bin_val.ptr_space(), SPACE_LITERAL);
    let bin_len = bin_actor
        .exec
        .heap
        .with_turn_read(bin_val, |read, bw| {
            read_binary(read, bw).unwrap().as_slice().len() as i64
        })
        .unwrap();
    assert_eq!(bin_len, oracle_nums[0]);

    // Verify exact differential parity against OTP 29 oracle!
    let (_, d13) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "otp29_c7_diff",
        "dense_switch",
        &[RawWord::small(13)],
        16,
        32,
    ));
    assert_eq!(d13.as_small(), Some(oracle_nums[1]));

    let (_, d99) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "otp29_c7_diff",
        "dense_switch",
        &[RawWord::small(99)],
        16,
        32,
    ));
    assert_eq!(d99.as_small(), Some(oracle_nums[2]));

    let (_, sw_west) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "otp29_c7_diff",
        "sparse_atom_switch",
        &[RawWord::atom(atoms.intern("west"))],
        16,
        32,
    ));
    assert_eq!(sw_west.as_small(), Some(oracle_nums[3]));

    let (_, rec_pipe) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "otp29_c7_diff",
        "trim_and_record_pipeline",
        &[RawWord::small(7)],
        16,
        32,
    ));
    assert_eq!(rec_pipe.as_small(), Some(oracle_nums[4]));

    // 300 rounds of short cons-list build + sum keep a bounded live set while the garbage
    // forces repeated minor collections of the tiny `young_cap = 16` heap.
    let (gc_actor, list_sum) = unwrap_ok_word(execute_beam_mfa(
        &server,
        &atoms,
        "otp29_c7_diff",
        "gc_list_sum",
        &[RawWord::small(300)],
        16,
        64,
    ));
    assert_eq!(list_sum.as_small(), Some(oracle_nums[5]));
    assert!(
        gc_actor.exec.heap.minor_gc_count >= 3,
        "minor {} total {}",
        gc_actor.exec.heap.minor_gc_count,
        gc_actor.exec.heap.gc_count
    );

    // Verify clause / match fault shapes (`{badmatch, V}`, `{case_clause, V}`, `if_clause`)!
    match execute_beam_mfa(
        &server,
        &atoms,
        "otp29_c7_diff",
        "trigger_badmatch",
        &[RawWord::small(99)],
        16,
        32,
    )
    .unwrap()
    {
        BeamExecResult::Exception {
            actor,
            class,
            reason,
        } => {
            assert_eq!(class, RawWord::atom(ATOM_ERROR));
            actor
                .exec
                .heap
                .with_turn_read(reason, |read, bw| {
                    assert_eq!(
                        read.tuple_element_1based(bw, 1).unwrap().as_atom(),
                        Some(ATOM_BADMATCH)
                    );
                    assert_eq!(
                        read.tuple_element_1based(bw, 2).unwrap().as_small(),
                        Some(99)
                    );
                })
                .unwrap();
        }
        other => panic!("expected badmatch, got {other:?}"),
    }

    match execute_beam_mfa(
        &server,
        &atoms,
        "otp29_c7_diff",
        "trigger_case_clause",
        &[RawWord::small(5)],
        16,
        32,
    )
    .unwrap()
    {
        BeamExecResult::Exception {
            actor,
            class,
            reason,
        } => {
            assert_eq!(class, RawWord::atom(ATOM_ERROR));
            actor
                .exec
                .heap
                .with_turn_read(reason, |read, bw| {
                    assert_eq!(
                        read.tuple_element_1based(bw, 1).unwrap().as_atom(),
                        Some(ATOM_CASE_CLAUSE)
                    );
                    assert_eq!(
                        read.tuple_element_1based(bw, 2).unwrap().as_small(),
                        Some(5)
                    );
                })
                .unwrap();
        }
        other => panic!("expected case_clause, got {other:?}"),
    }

    match execute_beam_mfa(
        &server,
        &atoms,
        "otp29_c7_diff",
        "trigger_if_clause",
        &[RawWord::small(3)],
        16,
        32,
    )
    .unwrap()
    {
        BeamExecResult::Exception { class, reason, .. } => {
            assert_eq!(class, RawWord::atom(ATOM_ERROR));
            assert_eq!(reason, RawWord::atom(ATOM_IF_CLAUSE));
        }
        other => panic!("expected if_clause, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&scratch_dir);
}
