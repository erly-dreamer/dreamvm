#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! End-to-end OTP 29 3-way verification for Wave F2 Tier-2 specialization and `perf` profiling:
//! 1. Zero-alloc unboxed `f64` & range-bounded `i61` loop backedges (`Option B` pre-headers,
//!    fused `erlang:float/1 + BFload`, `BFload` literal `f64const`, lazy exit/yield/callout boxing).
//! 2. Block-hoisted `FlatMap` (`MapKeyIC`) projections across `BGetMapElements`, `BHasMapFields`,
//!    and `map_size/1` (plus polymorphic superset and `> 32`-key `HAMT` fallback).
//! 3. `@safe_to_elide` unchecked fast-path lowering on `.beam` `"Type"`-proven `tuple_size/1`,
//!    `map_size/1`, `byte_size/1`, `bit_size/1`, and constant-index `element/2`.
//! 4. `PerfJitProfiler` `perf-<pid>.map` text ranges and Linux `perf inject --jit` (`jitdump`)
//!    binary records (`JITDUMP_MAGIC`, `JIT_CODE_DEBUG_INFO` `.erl` file & line mappings from
//!    the `.beam` `Line` chunk preceding `JIT_CODE_LOAD`, and `JIT_CODE_CLOSE`).

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::beam_ops::{BeamExecResult, execute_beam_mfa, read_exact_f64};
use dreamvm_core_jit::{
    JITDUMP_MAGIC, JITDUMP_VERSION, JitEngine, ParsedJitdumpRecord, PerfJitProfiler,
    parse_jitdump_bytes,
};
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_test::toolchain::output_bounded;

static SERIAL_LOCK: Mutex<()> = Mutex::new(());

fn compile_erl_to_beam(dir: &Path, mod_name: &str, erl_src: &str) -> Vec<u8> {
    std::fs::create_dir_all(dir).unwrap();
    let erl_path = dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, erl_src).unwrap();
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let status = output_bounded(
        Command::new(erlc)
            .args(["-o", dir.to_str().unwrap(), erl_path.to_str().unwrap()])
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(20),
    )
    .status;
    assert!(status.success(), "erlc failed on {mod_name}.erl");
    std::fs::read(dir.join(format!("{mod_name}.beam"))).unwrap()
}

fn eval_otp_oracle(code_paths: &[&Path], expr: &str) -> String {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erl = otp.executable("erl").expect("erl executable");
    let mut cmd = Command::new(erl);
    cmd.arg("-noshell");
    for p in code_paths {
        cmd.arg("-pa").arg(p.to_str().unwrap());
    }
    let full_eval = format!(
        "Res = try {{ok, {expr}}} catch C:R -> {{exc, C, R}} end, io:format(\"~p\", [Res]), halt(0)."
    );
    let out = output_bounded(
        cmd.args(["-eval", &full_eval])
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(20),
    );
    assert!(
        out.status.success(),
        "OTP oracle failed on `{expr}`: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn register_beam(server: &mut CodeServer, atoms: &AtomTable, beam_bytes: &[u8]) -> u32 {
    let module = load_beam_module(beam_bytes, atoms).expect("load .beam module");
    let name_atom = module.name_atom;
    let _ = server.register_module(module);
    let mod_id = server
        .active_id_of(name_atom)
        .expect("registered module active_id");
    let _ = server.global_literals();
    mod_id
}

fn extract_float_and_young_top(res: BeamExecResult, ctx: &str) -> (f64, usize) {
    match res {
        BeamExecResult::Ok { actor, value } => {
            let f = read_exact_f64(&actor.exec.heap, value)
                .unwrap_or_else(|| panic!("{ctx}: expected boxed float, got {value:?}"));
            (f, actor.exec.heap.young_top)
        }
        other => panic!("{ctx}: expected Ok(float), got {other:?}"),
    }
}

fn extract_small_and_young_top(res: BeamExecResult, ctx: &str) -> (i64, usize) {
    match res {
        BeamExecResult::Ok { actor, value } => {
            let n = value
                .as_small()
                .unwrap_or_else(|| panic!("{ctx}: expected small int, got {value:?}"));
            (n, actor.exec.heap.young_top)
        }
        other => panic!("{ctx}: expected Ok(small), got {other:?}"),
    }
}

const TIER2_SUITE_ERL: &str = r#"-module(tier2_spec_suite).
-export([
    sum_loop/2,
    entry_sum_float/0,
    entry_sum_int_fallback/0,
    entry_sum_base_atom/0,
    entry_neg_zero_bits/0,
    entry_overflow_badarith/0,
    dot_loop/4,
    entry_dot_product/0,
    phasor_loop/5,
    entry_phasor_2d/0,
    mandel_escape/5,
    entry_mandel_pair/0,
    hoisted_map_entry/0,
    safe_elide_entry/0
]).

sum_loop(0, Acc) ->
    Acc;
sum_loop(N, Acc) when is_integer(N), N > 0 ->
    sum_loop(N - 1, Acc + 1.5).

entry_sum_float() ->
    sum_loop(200, 0.0).

entry_sum_int_fallback() ->
    sum_loop(200, 0).

entry_sum_base_atom() ->
    sum_loop(0, hello).

neg_zero_loop(0, Acc) ->
    Acc;
neg_zero_loop(N, Acc) when is_integer(N), N > 0 ->
    neg_zero_loop(N - 1, Acc * 1.0).

entry_neg_zero_bits() ->
    Z = neg_zero_loop(8, -0.0),
    <<Bits:64/unsigned-big>> = <<Z:64/float-big>>,
    Bits bsr 60.

overflow_loop(0, Acc) ->
    Acc;
overflow_loop(N, Acc) when is_integer(N), N > 0 ->
    overflow_loop(N - 1, Acc * 10.0).

entry_overflow_badarith() ->
    overflow_loop(5, 1.0e308).

dot_loop(I, Limit, Acc, Scale) when is_integer(I), is_integer(Limit), I < Limit ->
    dot_loop(I + 1, Limit, Acc + float(I) * Scale, Scale);
dot_loop(_I, _Limit, Acc, _Scale) ->
    Acc.

entry_dot_product() ->
    dot_loop(0, 200, 0.0, 0.25).

phasor_loop(0, Re, _Im, _CosD, _SinD) ->
    Re;
phasor_loop(N, Re, Im, CosD, SinD)
  when is_integer(N), N > 0, is_float(Re), is_float(Im), is_float(CosD), is_float(SinD) ->
    NextRe = Re * CosD - Im * SinD,
    NextIm = Re * SinD + Im * CosD,
    phasor_loop(N - 1, NextRe, NextIm, CosD, SinD).

entry_phasor_2d() ->
    phasor_loop(200, 1.0, 0.0, 0.8, 0.6).

mandel_escape(0, _Zr, _Zi, _Cr, _Ci) ->
    0;
mandel_escape(Iter, Zr, Zi, Cr, Ci)
  when is_integer(Iter), Iter > 0, is_float(Zr), is_float(Zi), is_float(Cr), is_float(Ci) ->
    Zr2 = Zr * Zr,
    Zi2 = Zi * Zi,
    case Zr2 + Zi2 =< 4.0 of
        true ->
            NextZi = 2.0 * Zr * Zi + Ci,
            NextZr = Zr2 - Zi2 + Cr,
            mandel_escape(Iter - 1, NextZr, NextZi, Cr, Ci);
        false ->
            Iter
    end.

entry_mandel_pair() ->
    Inside = mandel_escape(100, 0.0, 0.0, -0.125, 0.25),
    Escaped = mandel_escape(100, 0.0, 0.0, 0.75, 0.75),
    Inside * 1000 + Escaped.

read_point_twice(#{alpha := A, beta := B} = M) ->
    case M of
        #{gamma := G, delta := D} when is_map_key(alpha, M), is_map_key(delta, M) ->
            A * 1000 + B * 100 + G * 10 + D + map_size(M);
        _ ->
            -1
    end.

hoisted_map_entry() ->
    Exact = #{alpha => 1, beta => 2, gamma => 3, delta => 4},
    Superset = #{alpha => 2, beta => 3, gamma => 4, delta => 5, extra => 99},
    Missing = #{alpha => 9, beta => 8, gamma => 7},
    HamtPairs = [{K, 5} || K <- [
        alpha, beta, gamma, delta,
        k01, k02, k03, k04, k05, k06, k07, k08, k09, k10,
        k11, k12, k13, k14, k15, k16, k17, k18, k19, k20,
        k21, k22, k23, k24, k25, k26, k27, k28, k29, k30,
        k31, k32, k33, k34, k35, k36
    ]],
    Hamt = maps:from_list(HamtPairs),
    R1 = read_point_twice(Exact),
    R2 = read_point_twice(Superset),
    R3 = read_point_twice(Missing),
    R4 = read_point_twice(Hamt),
    R1 + R2 + R3 + R4.

measure_typed_containers(
    {_A, _B, _C, _D} = Tup,
    #{x := X, y := Y} = Map,
    <<H:8, RestBin/binary>> = FullBin,
    <<Flag:1, TailBits/bitstring>> = OddBits
) ->
    tuple_size(Tup) * 100000
        + element(3, Tup) * 1000
        + map_size(Map) * 100
        + (X + Y + H + Flag)
        + byte_size(FullBin) * 10
        + byte_size(RestBin)
        + bit_size(OddBits)
        + bit_size(TailBits)
        + byte_size(OddBits).

safe_elide_entry() ->
    Tup = {10, 20, 33, 40},
    Map = #{x => 5, y => 6, z => 7},
    FullBin = <<"abcdef">>,
    OddBits = <<1:1, 5:3, 7:3>>,
    measure_typed_containers(Tup, Map, FullBin, OddBits).
"#;

#[test]
fn tier2_zero_alloc_float_loops_and_three_way_otp29_parity() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let beam_bytes = compile_erl_to_beam(tmp.path(), "tier2_spec_suite", TIER2_SUITE_ERL);

    let atoms = AtomTable::new();
    let mut server = CodeServer::new();
    let mod_id = register_beam(&mut server, &atoms, &beam_bytes);

    let mut jit = JitEngine::new(false).expect("host JitEngine");
    let compiled = jit
        .get_or_compile_with_atoms(&server, mod_id, Some(&atoms))
        .expect("compile tier2_spec_suite");
    assert!(compiled.inline_fast_ops > 20);

    // 1. Direct `sum_loop(200, 0.0)` via `entry_sum_float/0`:
    //    200 iterations of unboxed `f64` accumulation must allocate ONLY the single final
    //    `HDR_FLOAT` (2 heap words) on exit (`0` heap words per loop iteration!).
    let (jit_sum_res, sum_stats) = jit
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "tier2_spec_suite",
            "entry_sum_float",
            &[],
            1024,
            256,
        )
        .expect("jit entry_sum_float");
    assert!(sum_stats.native_turns >= 1 && sum_stats.interp_turns == 0);
    let (jit_sum, sum_young_top) =
        extract_float_and_young_top(jit_sum_res.unwrap(), "jit entry_sum_float");
    let interp_sum_res = execute_beam_mfa(
        &server,
        &atoms,
        "tier2_spec_suite",
        "entry_sum_float",
        &[],
        4096,
        256,
    )
    .unwrap();
    let (interp_sum, interp_young_top) =
        extract_float_and_young_top(interp_sum_res, "interp entry_sum_float");
    assert_eq!(jit_sum.to_bits(), (300.0f64).to_bits());
    assert_eq!(jit_sum.to_bits(), interp_sum.to_bits());
    assert_eq!(
        eval_otp_oracle(&[tmp.path()], "tier2_spec_suite:entry_sum_float()"),
        "{ok,300.0}"
    );
    assert!(
        sum_young_top <= 4,
        "Tier-2 `sum_loop(200, 0.0)` must allocate <= 4 young words total (got {sum_young_top}, interpreter allocated {interp_young_top})"
    );
    assert!(
        interp_young_top >= 400,
        "interpreter sanity check: expected >= 400 young words without Tier-2 unboxing, got {interp_young_top}"
    );

    // 2. `dot_loop(0, 200, 0.0, 0.25)` with `float(I) * Scale`:
    //    Proves `erlang:float/1 + BFload` fuses into `fcvt_from_sint` with `0` heap allocations
    //    across all 200 iterations!
    let (jit_dot_res, dot_stats) = jit
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "tier2_spec_suite",
            "entry_dot_product",
            &[],
            1024,
            256,
        )
        .expect("jit entry_dot_product");
    assert!(dot_stats.native_turns >= 1 && dot_stats.interp_turns == 0);
    let (jit_dot, dot_young_top) =
        extract_float_and_young_top(jit_dot_res.unwrap(), "jit entry_dot_product");
    let interp_dot_res = execute_beam_mfa(
        &server,
        &atoms,
        "tier2_spec_suite",
        "entry_dot_product",
        &[],
        8192,
        256,
    )
    .unwrap();
    let (interp_dot, _) = extract_float_and_young_top(interp_dot_res, "interp entry_dot_product");
    assert_eq!(jit_dot.to_bits(), (4975.0f64).to_bits());
    assert_eq!(jit_dot.to_bits(), interp_dot.to_bits());
    assert_eq!(
        eval_otp_oracle(&[tmp.path()], "tier2_spec_suite:entry_dot_product()"),
        "{ok,4975.0}"
    );
    // 200 iterations across 128-reduction turns: 1 preemption yield boxes {Acc, Scale} (4 words)
    // + 1 exit float box (2 words) = 6 words total (vs 800 in interpreter; 0 per loop iteration!).
    assert!(
        dot_young_top <= 6,
        "Tier-2 `dot_loop(0, 200, 0.0, 0.25)` must allocate <= 6 young words total (got {dot_young_top})"
    );

    // 3. 2D coupled phasor rotation (`4` live float registers `Re, Im, CosD, SinD` in X1..X4):
    //    200 iterations across 128-reduction turns: 1 preemption yield boxes 4 floats (8 words)
    //    + 1 exit float box (2 words) = 10 words total (vs >= 800 in interpreter; 0 per iteration!).
    let (jit_phasor_res, phasor_stats) = jit
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "tier2_spec_suite",
            "entry_phasor_2d",
            &[],
            1024,
            256,
        )
        .expect("jit entry_phasor_2d");
    assert!(phasor_stats.native_turns >= 1 && phasor_stats.interp_turns == 0);
    let (jit_phasor, phasor_young_top) =
        extract_float_and_young_top(jit_phasor_res.unwrap(), "jit entry_phasor_2d");
    let (interp_phasor, interp_phasor_top) = extract_float_and_young_top(
        execute_beam_mfa(
            &server,
            &atoms,
            "tier2_spec_suite",
            "entry_phasor_2d",
            &[],
            8192,
            256,
        )
        .unwrap(),
        "interp entry_phasor_2d",
    );
    assert_eq!(jit_phasor.to_bits(), interp_phasor.to_bits());
    assert!(
        phasor_young_top <= 10,
        "Tier-2 4-float `phasor_loop(200, ...)` must allocate <= 10 young words total (got {phasor_young_top}, interpreter allocated {interp_phasor_top})"
    );
    assert!(interp_phasor_top >= 800);

    // 4. 2D Mandelbrot escape loop (`Zr, Zi, Cr, Ci` unboxed across backedge + inner `BIsGe` branch):
    let (jit_mandel_res, _) = jit
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "tier2_spec_suite",
            "entry_mandel_pair",
            &[],
            4096,
            256,
        )
        .expect("jit entry_mandel_pair");
    let (jit_mandel, mandel_young_top) =
        extract_small_and_young_top(jit_mandel_res.unwrap(), "jit entry_mandel_pair");
    let (interp_mandel, interp_mandel_top) = extract_small_and_young_top(
        execute_beam_mfa(
            &server,
            &atoms,
            "tier2_spec_suite",
            "entry_mandel_pair",
            &[],
            8192,
            256,
        )
        .unwrap(),
        "interp entry_mandel_pair",
    );
    assert_eq!(jit_mandel, interp_mandel);
    assert_eq!(
        eval_otp_oracle(&[tmp.path()], "tier2_spec_suite:entry_mandel_pair()"),
        format!("{{ok,{jit_mandel}}}")
    );
    assert!(
        mandel_young_top + 300 < interp_mandel_top,
        "Tier-2 `mandel_escape` must eliminate loop-carried `Zr`/`Zi` boxing (got {mandel_young_top} vs interpreter {interp_mandel_top})"
    );

    // 4. Pre-header type guard fallback (`sum_loop(200, 0)` with integer `0`), non-float base
    //    clause (`sum_loop(0, hello) -> hello`), IEEE-754 `-0.0` preservation, and `badarith` on overflow:
    let (fallback_res, _) = jit
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "tier2_spec_suite",
            "entry_sum_int_fallback",
            &[],
            2048,
            256,
        )
        .expect("jit entry_sum_int_fallback");
    let (fallback_val, _) =
        extract_float_and_young_top(fallback_res.unwrap(), "jit entry_sum_int_fallback");
    assert_eq!(fallback_val.to_bits(), (300.0f64).to_bits());
    assert_eq!(
        eval_otp_oracle(&[tmp.path()], "tier2_spec_suite:entry_sum_int_fallback()"),
        "{ok,300.0}"
    );

    let (base_atom_res, _) = jit
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "tier2_spec_suite",
            "entry_sum_base_atom",
            &[],
            512,
            256,
        )
        .expect("jit entry_sum_base_atom");
    match base_atom_res.unwrap() {
        BeamExecResult::Ok { value, .. } => assert_eq!(value, RawWord::atom(atoms.intern("hello"))),
        other => panic!("expected Ok(hello), got {other:?}"),
    }

    let (neg_zero_res, _) = jit
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "tier2_spec_suite",
            "entry_neg_zero_bits",
            &[],
            512,
            256,
        )
        .expect("jit entry_neg_zero_bits");
    let (neg_zero_nibble, _) =
        extract_small_and_young_top(neg_zero_res.unwrap(), "jit entry_neg_zero_bits");
    assert_eq!(
        neg_zero_nibble, 8,
        "-0.0 top nibble must preserve sign bit 0x8"
    );
    assert_eq!(
        eval_otp_oracle(&[tmp.path()], "tier2_spec_suite:entry_neg_zero_bits()"),
        "{ok,8}"
    );

    let (ovf_res, _) = jit
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "tier2_spec_suite",
            "entry_overflow_badarith",
            &[],
            512,
            256,
        )
        .expect("jit entry_overflow_badarith");
    match ovf_res.unwrap() {
        BeamExecResult::Exception { class, reason, .. } => {
            assert_eq!(class, RawWord::atom(atoms.intern("error")));
            assert_eq!(reason, RawWord::atom(atoms.intern("badarith")));
        }
        other => panic!("expected error:badarith on float overflow, got {other:?}"),
    }
    assert_eq!(
        eval_otp_oracle(&[tmp.path()], "tier2_spec_suite:entry_overflow_badarith()"),
        "{exc,error,badarith}"
    );
}

#[test]
fn tier2_review_regressions_post_fop_types_guard_fail_pred_and_fixed_point_small_mask() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");

    let reg_erl = r#"-module(tier2_regressions).
-export([
    entry_post_fop_types/0,
    post_fop_type_loop/3,
    entry_guard_bif_skip_small_min/0,
    guard_bif_skip_bound/3,
    entry_coupled_counter_bigint/0,
    coupled_counter_loop/3
]).

%% [P0-1] Immediately after `BFadd` (`NextAcc = Acc + 1.25`) in the SAME basic block,
%% `is_list(Acc)` / `is_nil(Acc)` / `is_float(Acc)` must observe `FiniteFloat`, never
%% the `NIL_RAW` placeholder stored in `var_x` while `Acc` lives unboxed in `var_loop_f64`!
post_fop_type_loop(0, _Acc, TagSum) ->
    TagSum;
post_fop_type_loop(N, Acc, TagSum)
  when is_integer(N), N > 0, is_float(Acc), is_integer(TagSum) ->
    NextAcc = Acc + 1.25,
    Tag = case {is_float(Acc), is_float(NextAcc), is_list(Acc), Acc =:= []} of
        {true, true, false, false} -> 1;
        _ -> -1000
    end,
    post_fop_type_loop(N - 1, NextAcc, TagSum + Tag).

entry_post_fop_types() ->
    post_fop_type_loop(25, 0.0, 0).

%% [P0-2] Guard `BBifCall` (`hd(Probe) =:= go`) failing forward across `N >= 1` into `N - 1`
%% with `N = -(1 bsl 60)` (`SMALL_MIN`): `pred_count` must count `BBifCall.fail_pc` so
%% `N - 1` is NOT marked range-bounded and promotes cleanly to `BigInt` (`SMALL_MIN - 1`)!
guard_bif_skip_bound(stop, N, _Acc) ->
    N;
guard_bif_skip_bound(Probe, N, Acc)
  when (is_integer(N) andalso N >= 1 andalso hd(Probe) =:= go) orelse Probe =:= bypass,
       is_float(Acc) ->
    guard_bif_skip_bound(stop, N - 1, Acc + 1.0);
guard_bif_skip_bound(Probe, N, Acc)
  when hd(Probe) =:= go, is_integer(N), N >= 1, is_float(Acc) ->
    guard_bif_skip_bound(Probe, N - 1, Acc + 1.0);
guard_bif_skip_bound(_Probe, N, Acc) when is_float(Acc) ->
    guard_bif_skip_bound(stop, N - 1, Acc + 1.0).

entry_guard_bif_skip_small_min() ->
    SmallMin = -(1 bsl 60),
    R1 = guard_bif_skip_bound(bypass, SmallMin, 0.0),
    R2 = guard_bif_skip_bound([], SmallMin, 0.0),
    case {R1 =:= SmallMin - 1, R2 =:= SmallMin - 1, R1 < SmallMin} of
        {true, true, true} -> 777;
        _ -> -1
    end.

%% [P0-3] Fixed-point `small_mask` & `range_bounded_pcs` pruning:
%% `NextN = M - 1` provisionally enters `range_bounded_pcs` under `M >= 1`, while `M` itself
%% steps by `-(1 bsl 59)` and promotes to a negative `BigInt`! `N` (`X0`) must be pruned
%% from `small_mask` once `M` (`X1`) is pruned.
coupled_counter_loop(Done, N, Acc) when Done =:= 0 ->
    {N, Acc};
coupled_counter_loop(N, M, Acc)
  when is_integer(N), N >= 1, is_integer(M), M >= 1, is_float(Acc) ->
    NextN = M - 1,
    NextM = M - (1 bsl 59),
    coupled_counter_loop(NextN, NextM, Acc + 1.0);
coupled_counter_loop(N, M, Acc) when is_integer(N), is_integer(M), is_float(Acc) ->
    NextM = M - (1 bsl 59),
    case NextM < -(1 bsl 60) of
        true -> coupled_counter_loop(0, N + NextM, Acc + 1.0);
        false -> coupled_counter_loop(N, NextM, Acc + 1.0)
    end.

entry_coupled_counter_bigint() ->
    {FinalN, FinalAcc} = coupled_counter_loop(3, 2, 0.0),
    case {FinalN < -(1 bsl 60), FinalAcc > 2.5} of
        {true, true} -> 888;
        _ -> -1
    end.
"#;

    let beam_bytes = compile_erl_to_beam(tmp.path(), "tier2_regressions", reg_erl);
    let atoms = AtomTable::new();
    let mut server = CodeServer::new();
    let mod_id = register_beam(&mut server, &atoms, &beam_bytes);

    let mut jit = JitEngine::new(false).expect("host JitEngine");
    jit.get_or_compile_with_atoms(&server, mod_id, Some(&atoms))
        .expect("compile tier2_regressions");

    for (fun, expected) in [
        ("entry_post_fop_types", 25),
        ("entry_guard_bif_skip_small_min", 777),
        ("entry_coupled_counter_bigint", 888),
    ] {
        let (jit_res, stats) = jit
            .execute_beam_mfa_with_stats(&server, &atoms, "tier2_regressions", fun, &[], 4096, 512)
            .unwrap();
        assert!(stats.native_turns >= 1 && stats.interp_turns == 0);
        let (jit_v, young_top) = extract_small_and_young_top(jit_res.unwrap(), fun);
        let (interp_v, _) = extract_small_and_young_top(
            execute_beam_mfa(&server, &atoms, "tier2_regressions", fun, &[], 4096, 512).unwrap(),
            fun,
        );
        assert_eq!(jit_v, expected, "{fun}: unexpected JIT value");
        assert_eq!(jit_v, interp_v, "{fun}: JIT != interpreter");
        assert_eq!(
            eval_otp_oracle(&[tmp.path()], &format!("tier2_regressions:{fun}()")),
            format!("{{ok,{expected}}}"),
            "{fun}: JIT != OTP 29 oracle"
        );
        if fun == "entry_post_fop_types" {
            assert_eq!(
                young_top, 0,
                "`post_fop_type_loop(25, 0.0, 0)` must run in zero-alloc Tier-2 (`0` young words)"
            );
        }
    }
}

#[test]
fn hoisted_flatmap_ic_and_safe_to_elide_bifs_match_interp_and_otp29() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ = std::hint::black_box(dreamvm_bif_stdlib::core_bif_link_anchor());
    let tmp = tempfile::tempdir().expect("tempdir");
    let beam_bytes = compile_erl_to_beam(tmp.path(), "tier2_spec_suite", TIER2_SUITE_ERL);

    let atoms = AtomTable::new();
    let mut server = CodeServer::new();
    let mod_id = register_beam(&mut server, &atoms, &beam_bytes);

    let mut jit = JitEngine::new(false).expect("host JitEngine");
    jit.get_or_compile_with_atoms(&server, mod_id, Some(&atoms))
        .expect("compile tier2_spec_suite");

    for fun in ["hoisted_map_entry", "safe_elide_entry"] {
        let (jit_res, stats) = jit
            .execute_beam_mfa_with_stats(&server, &atoms, "tier2_spec_suite", fun, &[], 4096, 512)
            .unwrap();
        assert!(stats.native_turns >= 1 && stats.interp_turns == 0);
        let (jit_v, _) = extract_small_and_young_top(jit_res.unwrap(), fun);
        let (interp_v, _) = extract_small_and_young_top(
            execute_beam_mfa(&server, &atoms, "tier2_spec_suite", fun, &[], 4096, 512).unwrap(),
            fun,
        );
        assert_eq!(jit_v, interp_v, "{fun}: JIT != interpreter");
        assert_eq!(
            eval_otp_oracle(&[tmp.path()], &format!("tier2_spec_suite:{fun}()")),
            format!("{{ok,{jit_v}}}"),
            "{fun}: JIT != OTP 29 oracle"
        );
    }
}

#[test]
fn perf_map_and_jitdump_emit_valid_beam_symbols_and_line_debug_records() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let beam_bytes = compile_erl_to_beam(tmp.path(), "tier2_spec_suite", TIER2_SUITE_ERL);

    let map_path = tmp.path().join("perf-test.map");
    let dump_path = tmp.path().join("jit-test.dump");
    let profiler = Arc::new(Mutex::new(
        PerfJitProfiler::open(Some(&map_path), Some(&dump_path)).expect("open PerfJitProfiler"),
    ));

    let atoms = AtomTable::new();
    let mut server = CodeServer::new();
    let mod_id = register_beam(&mut server, &atoms, &beam_bytes);

    let mut jit =
        JitEngine::with_perf_profiler(false, Arc::clone(&profiler)).expect("host JitEngine");
    jit.get_or_compile_with_atoms(&server, mod_id, Some(&atoms))
        .expect("compile tier2_spec_suite with perf profiler");
    profiler
        .lock()
        .unwrap()
        .write_close()
        .expect("write JIT_CODE_CLOSE");

    // Verify `perf-<pid>.map` text lines (`<hex_addr> <hex_size> beam:<mod>:<fun>/<arity>`).
    let map_text = std::fs::read_to_string(&map_path).expect("read perf.map");
    let lines: Vec<&str> = map_text.lines().collect();
    assert!(
        !lines.is_empty(),
        "perf.map must contain at least one symbol line"
    );
    let mut saw_sum_loop = false;
    for line in &lines {
        let mut parts = line.splitn(3, ' ');
        let addr_hex = parts.next().expect("addr_hex");
        let size_hex = parts.next().expect("size_hex");
        let sym = parts.next().expect("symbol");
        let addr = u64::from_str_radix(addr_hex, 16).expect("valid hex start_addr");
        let size = usize::from_str_radix(size_hex, 16).expect("valid hex code_size");
        assert!(addr != 0 && size > 0, "invalid perf.map entry: `{line}`");
        assert!(
            sym.starts_with("beam:tier2_spec_suite:"),
            "expected `beam:tier2_spec_suite:...` symbol, got `{sym}`"
        );
        if sym.contains("sum_loop/2") {
            saw_sum_loop = true;
        }
    }
    assert!(
        saw_sum_loop,
        "perf.map should include `sum_loop/2` fast entry (`{lines:?}`)"
    );

    // Verify binary `jitdump` (`0x4A695444` header, `JIT_CODE_DEBUG_INFO` before `JIT_CODE_LOAD`,
    // `.erl` source filename & line numbers from `.beam` `Line` chunk, and `JIT_CODE_CLOSE`).
    let dump_bytes = std::fs::read(&dump_path).expect("read jitdump");
    let parsed = parse_jitdump_bytes(&dump_bytes).expect("valid jitdump v1 binary");
    assert_eq!(parsed.magic, JITDUMP_MAGIC);
    assert_eq!(parsed.version, JITDUMP_VERSION);
    assert_eq!(parsed.pid, std::process::id());
    assert_eq!(
        parsed.records.last(),
        Some(&ParsedJitdumpRecord::Close),
        "jitdump must end with JIT_CODE_CLOSE"
    );

    let mut load_count = 0usize;
    let mut verified_debug_before_load = false;
    for pair in parsed.records.windows(2) {
        if let [
            ParsedJitdumpRecord::DebugInfo {
                code_addr: dbg_addr,
                entries,
            },
            ParsedJitdumpRecord::CodeLoad {
                code_addr: load_addr,
                symbol,
                code_bytes,
                ..
            },
        ] = pair
        {
            assert_eq!(
                dbg_addr, load_addr,
                "JIT_CODE_DEBUG_INFO must immediately precede matching JIT_CODE_LOAD"
            );
            assert!(!code_bytes.is_empty() && symbol.starts_with("beam:tier2_spec_suite:"));
            assert!(!entries.is_empty());
            for &(entry_addr, lineno, _discrim, ref fname) in entries {
                assert!(
                    entry_addr >= *load_addr
                        && entry_addr < load_addr.wrapping_add(code_bytes.len() as u64),
                    "debug line address {entry_addr:#x} must fall within function [{load_addr:#x}..+{}]",
                    code_bytes.len()
                );
                assert!(
                    lineno > 0,
                    "expected 1-based .erl line number, got {lineno}"
                );
                assert!(
                    fname.ends_with("tier2_spec_suite.erl"),
                    "expected `tier2_spec_suite.erl` from .beam Line chunk, got `{fname}`"
                );
            }
            verified_debug_before_load = true;
        }
    }
    for rec in &parsed.records {
        if let ParsedJitdumpRecord::CodeLoad { code_bytes, .. } = rec {
            assert!(!code_bytes.is_empty());
            load_count += 1;
        }
    }
    assert!(load_count >= 2, "expected multiple JIT_CODE_LOAD records");
    assert!(
        verified_debug_before_load,
        "expected at least one JIT_CODE_DEBUG_INFO + JIT_CODE_LOAD pair with .beam Line entries"
    );
}
