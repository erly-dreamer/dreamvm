#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::beam_ops::{BeamExecResult, execute_beam_mfa};
use dreamvm_core_word::{ATOM_FALSE, ATOM_TRUE, AtomTable, RawWord};

fn fixture_beam_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/fixtures")
        .join(name)
}

fn unwrap_ok(res: Option<BeamExecResult>) -> (dreamvm_core_actor::Actor, RawWord) {
    match res.expect("execution must finish") {
        BeamExecResult::Ok { actor, value } => (actor, value),
        other => panic!("expected Ok, got {other:?}"),
    }
}

#[test]
fn committed_compare_beam_closures_apply_and_35_key_hamt_maps_match_otp29() {
    let atoms = AtomTable::with_bootstrap();
    let mut server = CodeServer::new();
    let bytes = std::fs::read(fixture_beam_path("compare.beam")).unwrap();
    server.register_module(load_beam_module(&bytes, &atoms).unwrap());

    let cases: &[(&str, u32)] = &[
        ("capture_same_identity", ATOM_TRUE),
        ("capture_numeric_equal", ATOM_TRUE),
        ("capture_numeric_exact", ATOM_FALSE),
        ("capture_unequal", ATOM_FALSE),
        ("capture_distinct_identity", ATOM_FALSE),
        ("nested_hybrid_eq", ATOM_TRUE),
        ("nested_hybrid_exact_eq", ATOM_FALSE),
        ("nested_hybrid_order", ATOM_TRUE),
        ("max_nested_hybrid_first", ATOM_TRUE),
        ("min_nested_hybrid_first", ATOM_TRUE),
        ("hybrid_key_order", ATOM_TRUE),
    ];

    for &(fun_name, expected_bool_atom) in cases {
        let (_, val) = unwrap_ok(execute_beam_mfa(
            &server,
            &atoms,
            "compare",
            fun_name,
            &[],
            48,
            128,
        ));
        assert_eq!(
            val,
            RawWord::atom(expected_bool_atom),
            "compare:{fun_name}/0 mismatch"
        );
    }
}

#[test]
fn multi_module_export_ic_closures_maps_floats_and_try_catch_differential_otp29() {
    let scratch_dir =
        std::env::temp_dir().join(format!("dreamvm_micro_core_c8_{}", std::process::id()));
    std::fs::create_dir_all(&scratch_dir).unwrap();

    let alpha_src = r#"-module(c8_alpha).
-compile(nowarn_deprecated_catch).
-export([
    ring_hop/2,
    closure_gc_pipeline/1,
    map_growth_and_exact_destruct/1,
    float_and_exception_suite/0
]).

ring_hop(0, Acc) -> Acc;
ring_hop(N, Acc) -> c8_beta:hop(N - 1, Acc + (N * 3)).

%% The closures stay live across collections while each of N rounds maps a
%% short fresh list through both and drops it, so garbage outpaces the bounded
%% live set.
closure_gc_pipeline(N) ->
    F1 = c8_beta:make_affine(5, 11),
    F0 = fun(X) -> X + 2 end,
    closure_rounds(N, F0, F1, 0).

closure_rounds(0, _F0, _F1, Acc) -> Acc;
closure_rounds(K, F0, F1, Acc) ->
    Mapped = map_f(F1, map_f(F0, build_range(8, []))),
    closure_rounds(K - 1, F0, F1, Acc + K * sum_list(Mapped, 0)).

build_range(0, Acc) -> Acc;
build_range(K, Acc) -> build_range(K - 1, [K | Acc]).

map_f(_F, []) -> [];
map_f(F, [H | T]) -> [F(H) | map_f(F, T)].

sum_list([], Acc) -> Acc;
sum_list([H | T], Acc) -> sum_list(T, Acc + H).

map_growth_and_exact_destruct(Count) ->
    M0 = build_dyn_map(Count, #{seed => 100, tag => ready}),
    M1 = M0#{seed := 250, 1 := 999},
    #{seed := S, 1 := V1, Count := VLast} = M1,
    HasTag = case M1 of
        #{tag := _} -> 1;
        _ -> 0
    end,
    BadKeyHandled = try M1#{99999 := 0} of
        _ -> 0
    catch
        error:{badkey, 99999} -> 77
    end,
    NotAMap = c8_gamma:combine(40, 2),
    BadMapHandled = try NotAMap#{a => 1} of
        _ -> 0
    catch
        error:{badmap, 42} -> 33
    end,
    S + V1 + VLast + HasTag + BadKeyHandled + BadMapHandled.

build_dyn_map(0, Map) -> Map;
build_dyn_map(K, Map) -> build_dyn_map(K - 1, Map#{K => K * 10}).

float_and_exception_suite() ->
    %% 1. Float pipeline across c8_gamma (`fconv`, `fload`, `fstore`, `fadd`..`fdiv`, `fnegate`)
    FVal = trunc(c8_gamma:poly_float(25) * 100.0),

    %% 2. Float div-by-zero caught by structured `try ... catch`
    DivZero = try c8_gamma:safe_fdiv(10.0, 0.0) of
        _ -> 0
    catch
        error:badarith:Stack ->
            case Stack of
                [{c8_gamma, safe_fdiv, 2, _} | _] -> 400;
                _ -> 100
            end
    end,

    %% 3. Cross-module `throw`, `exit`, and `try ... after` re-raise caught by legacy `catch`
    Thrown = try c8_beta:risky(throw_it) catch throw:{tok, V} -> V end,
    Exited = case (catch c8_beta:risky(exit_it)) of
        {'EXIT', halted_clean} -> 55;
        _ -> 0
    end,
    Reraised = try
        c8_beta:after_reraise()
    catch
        error:boom_after -> 88
    end,
    FVal + DivZero + Thrown + Exited + Reraised.
"#;

    let beta_src = r#"-module(c8_beta).
-export([hop/2, make_affine/2, risky/1, after_reraise/0]).

hop(0, Acc) -> Acc + 7;
hop(N, Acc) -> c8_gamma:hop(N - 1, Acc + (N * 2)).

make_affine(Scale, Bias) ->
    TupleBias = {bias_box, Bias},
    fun(X) ->
        {bias_box, B} = TupleBias,
        c8_gamma:combine(X * Scale, B)
    end.

risky(throw_it) -> c8_gamma:trigger(throw_it);
risky(exit_it) -> c8_gamma:trigger(exit_it);
risky(err_it) -> c8_gamma:trigger(err_it).

after_reraise() ->
    try
        c8_gamma:trigger(err_it)
    after
        _ = 1 + 1
    end.
"#;

    let gamma_src = r#"-module(c8_gamma).
-export([hop/2, combine/2, poly_float/1, safe_fdiv/2, trigger/1]).

hop(0, Acc) -> Acc + 13;
hop(N, Acc) -> c8_alpha:ring_hop(N - 1, Acc + N).

combine(A, B) -> A + B.

poly_float(N) -> poly_loop(N, 1.5).

poly_loop(0, Acc) -> Acc;
poly_loop(K, Acc) ->
     KF = K * 1.25,
     Next = ((Acc + KF) * 1.1) - (KF / 2.5) + (-0.25),
     poly_loop(K - 1, Next).

safe_fdiv(A, B) -> A / B + 1.0.

trigger(throw_it) -> erlang:throw({tok, 91});
trigger(exit_it) -> erlang:exit(halted_clean);
trigger(err_it) -> erlang:error(boom_after).
"#;

    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let erl = otp.executable("erl").expect("erl executable");

    for (name, src) in [
        ("c8_alpha.erl", alpha_src),
        ("c8_beta.erl", beta_src),
        ("c8_gamma.erl", gamma_src),
    ] {
        let p = scratch_dir.join(name);
        std::fs::write(&p, src).unwrap();
        let st = Command::new(&erlc)
            .args(["-o", scratch_dir.to_str().unwrap(), p.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(st.success(), "erlc failed on {name}");
    }

    // Run pinned OTP 29 oracle on all 4 entry points!
    let eval_expr = "io:format(\"~w ~w ~w ~w\", [\
        c8_alpha:ring_hop(600, 0), \
        c8_alpha:closure_gc_pipeline(120), \
        c8_alpha:map_growth_and_exact_destruct(40), \
        c8_alpha:float_and_exception_suite()\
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
        .unwrap();
    assert!(otp_out.status.success());
    let oracle: Vec<i64> = String::from_utf8(otp_out.stdout)
        .unwrap()
        .split_whitespace()
        .map(|s| s.parse::<i64>().unwrap())
        .collect();
    assert_eq!(oracle.len(), 4);

    let atoms = AtomTable::with_bootstrap();
    let mut server = CodeServer::new();
    for beam_name in ["c8_alpha.beam", "c8_beta.beam", "c8_gamma.beam"] {
        let bytes = std::fs::read(scratch_dir.join(beam_name)).unwrap();
        server.register_module(load_beam_module(&bytes, &atoms).unwrap());
    }

    // 1. 600-hop 3-module mutual recursion via `24 B` `ExportIC` (`0` `Arc` clones per call!)
    let (_, hop_val) = unwrap_ok(execute_beam_mfa(
        &server,
        &atoms,
        "c8_alpha",
        "ring_hop",
        &[RawWord::small(600), RawWord::small(0)],
        24,
        64,
    ));
    assert_eq!(hop_val.as_small(), Some(oracle[0]));

    // Verify `ExportIC` caches on all 3 modules are populated at their target `ModuleEpoch`!
    for m_name in ["c8_alpha", "c8_beta", "c8_gamma"] {
        let m = server.get_active(atoms.intern(m_name)).unwrap();
        assert!(
            m.ext_calls.iter().any(|ext| {
                let target_ep = server.module_epoch_of(ext.mod_atom);
                m.export_ics[ext.export_ic_idx as usize]
                    .probe(target_ep)
                    .is_some()
            }),
            "{m_name} ExportIC must be warm at target ModuleEpoch"
        );
    }

    // 2. Cross-module closures (`MakeFun3` + 0-free `SPACE_LITERAL` fun + `CallFun`) with `young_cap = 24`!
    let (clos_actor, clos_val) = unwrap_ok(execute_beam_mfa(
        &server,
        &atoms,
        "c8_alpha",
        "closure_gc_pipeline",
        &[RawWord::small(120)],
        24,
        64,
    ));
    assert_eq!(clos_val.as_small(), Some(oracle[1]));
    assert!(
        clos_actor.exec.heap.minor_gc_count >= 5,
        "tight young_cap must trigger Minor GCs while closures are live"
    );

    // 3. `FlatMap(32) -> HAMT(42)` dynamic map promotion + `:=` + `get_map_elements` + `badkey`/`badmap`!
    let (map_actor, map_val) = unwrap_ok(execute_beam_mfa(
        &server,
        &atoms,
        "c8_alpha",
        "map_growth_and_exact_destruct",
        &[RawWord::small(40)],
        32,
        128,
    ));
    assert_eq!(map_val.as_small(), Some(oracle[2]));
    assert!(map_actor.exec.heap.minor_gc_count >= 2);

    // 4. Float `fregs` pipeline + div-by-zero stacktrace + `try`/`catch`/`after` re-raise across 3 modules!
    let (_, flt_exc_val) = unwrap_ok(execute_beam_mfa(
        &server,
        &atoms,
        "c8_alpha",
        "float_and_exception_suite",
        &[],
        24,
        64,
    ));
    assert_eq!(flt_exc_val.as_small(), Some(oracle[3]));

    let _ = std::fs::remove_dir_all(&scratch_dir);
}
