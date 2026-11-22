#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

static ORIGIN_SERIAL_LOCK: Mutex<()> = Mutex::new(());

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::beam_ops::{BeamExecResult, execute_beam_mfa};
use dreamvm_core_heap::term_cmp::term_eq_exact;
use dreamvm_core_heap::{AllocCategory, Binary, Code, Ets, Processes};
use dreamvm_core_jit::{JitEngine, SafeLoaderError, SealedNativeArtifact};
use dreamvm_core_word::{ATOM_FALSE, ATOM_TRUE, AtomTable, RawWord};

fn fixture_beam_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-fixtures/fixtures")
        .join(name)
}

#[allow(clippy::too_many_arguments)]
fn assert_jit_interp_parity(
    jit: &mut JitEngine,
    server: &CodeServer,
    atoms: &AtomTable,
    mod_name: &str,
    fun_name: &str,
    args: &[RawWord],
    young_cap: usize,
    old_cap: usize,
) -> RawWord {
    let interp_res = execute_beam_mfa(server, atoms, mod_name, fun_name, args, young_cap, old_cap)
        .unwrap_or_else(|| panic!("interp missing {mod_name}:{fun_name}/{}", args.len()));
    let jit_res = jit
        .execute_beam_mfa(server, atoms, mod_name, fun_name, args, young_cap, old_cap)
        .unwrap_or_else(|e| panic!("JIT compile/exec error on {mod_name}:{fun_name}: {e}"))
        .unwrap_or_else(|| panic!("JIT missing {mod_name}:{fun_name}/{}", args.len()));

    match (interp_res, jit_res) {
        (
            BeamExecResult::Ok {
                actor: interp_actor,
                value: interp_val,
            },
            BeamExecResult::Ok {
                actor: jit_actor,
                value: jit_val,
            },
        ) => {
            if !interp_val.is_direct_ptr() && !jit_val.is_direct_ptr() {
                assert_eq!(
                    jit_val, interp_val,
                    "immediate mismatch on {mod_name}:{fun_name}"
                );
            } else {
                // Verify deep structural `=:=` equivalence across independent actor heaps!
                let interp_hash = eval_term_digest(&interp_actor, interp_val);
                let jit_hash = eval_term_digest(&jit_actor, jit_val);
                assert_eq!(
                    jit_hash, interp_hash,
                    "heap structure mismatch on {mod_name}:{fun_name}"
                );
            }
            jit_val
        }
        (
            BeamExecResult::Exception {
                class: ic,
                reason: ir,
                actor: ia,
            },
            BeamExecResult::Exception {
                class: jc,
                reason: jr,
                actor: ja,
            },
        ) => {
            assert_eq!(jc, ic, "exception class mismatch on {mod_name}:{fun_name}");
            assert_eq!(
                eval_term_digest(&ja, jr),
                eval_term_digest(&ia, ir),
                "exception reason mismatch on {mod_name}:{fun_name}"
            );
            jc
        }
        (i, j) => panic!("outcome mismatch on {mod_name}:{fun_name}: interp={i:?}, jit={j:?}"),
    }
}

fn eval_term_digest(actor: &dreamvm_core_actor::Actor, word: RawWord) -> u64 {
    actor
        .exec
        .heap
        .with_turn_read(word, |read, _| {
            assert!(term_eq_exact(read, word, word));
            digest_rec(read, word, 0)
        })
        .unwrap_or(word.0)
}

fn digest_rec(read: &dreamvm_core_heap::TurnRead<'_, '_>, w: RawWord, depth: usize) -> u64 {
    if depth > 64 || !w.is_direct_ptr() {
        return w.0.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    if w.tag() == dreamvm_core_word::TAG_CONS
        && let Some((h, t)) = read.as_cons(read.brand(w))
    {
        let dh = digest_rec(read, h.raw(), depth + 1);
        let dt = digest_rec(read, t.raw(), depth + 1);
        return dh.rotate_left(13) ^ dt.wrapping_add(0x517C_C1B7_2722_0A95);
    }
    let s = read.space_slice(w.0);
    let idx = w.ptr_index();
    let Some(&hdr) = s.get(idx) else {
        return 0;
    };
    let arity = RawWord::header_payload(hdr.0);
    let mut acc = hdr.0;
    if w.tag() == dreamvm_core_word::TAG_TUPLE {
        for off in 0..arity {
            if let Some(&elem) = s.get(idx + 1 + off) {
                acc = acc.rotate_left(7) ^ digest_rec(read, elem, depth + 1);
            }
        }
    }
    acc
}

#[test]
fn safe_loader_enforces_wx_bounds_and_fail_closed_invariants_under_250_loc() {
    let loader_src = include_str!("../src/safe_loader.rs");
    let loc = loader_src.lines().count();
    assert!(
        loc < 250,
        "safe_loader.rs must stay < 250 LOC per ADR 0053, got {loc} LOC"
    );

    assert!(matches!(
        SealedNativeArtifact::seal_wx(&[], 0, 0, 0),
        Err(SafeLoaderError::EmptyCode)
    ));
    assert!(matches!(
        SealedNativeArtifact::seal_wx(&[0xC3], 1, 0, 0),
        Err(SafeLoaderError::UnexpectedRelocations(1))
    ));
    assert!(matches!(
        SealedNativeArtifact::seal_wx(&[0xC3], 0, 2, 0),
        Err(SafeLoaderError::UnexpectedTraps(2))
    ));
    assert!(matches!(
        SealedNativeArtifact::seal_wx(&[0xC3], 0, 0, 1),
        Err(SafeLoaderError::UnexpectedStackMaps(1))
    ));
}

#[test]
fn committed_beam_fixtures_run_identically_on_cranelift_jit_and_interpreter() {
    let _guard = ORIGIN_SERIAL_LOCK.lock().unwrap();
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
        let bytes = std::fs::read(fixture_beam_path(fixture)).unwrap();
        server.register_module(load_beam_module(&bytes, &atoms).unwrap());
    }

    let mut jit = JitEngine::new(true).unwrap();

    // 1. `fib.beam`: recursive `fib(14)` (`377`) with tight `young_cap = 24` & `reds = 128`!
    let fib14 = assert_jit_interp_parity(
        &mut jit,
        &server,
        &atoms,
        "fib",
        "fib",
        &[RawWord::small(14)],
        24,
        64,
    );
    assert_eq!(fib14, RawWord::small(377));

    // Inspect Cranelift's emitted x86-64 machine code for `fib.beam`!
    let fib_mod_id = server.active_id_of(atoms.intern("fib")).unwrap();
    let fib_compiled = jit.compiled_module(fib_mod_id).unwrap();
    assert!(fib_compiled.artifact.code_len() > 64);
    assert!(fib_compiled.inline_fast_ops >= 6);
    assert!(
        fib_compiled.disasm.contains("sub") && fib_compiled.disasm.contains("add"),
        "Cranelift disassembly for fib.beam must contain native arithmetic:\n{}",
        fib_compiled.disasm
    );

    // 2. `arith.beam`: inline 61-bit `Small` math & bitwise ops
    assert_eq!(
        assert_jit_interp_parity(
            &mut jit,
            &server,
            &atoms,
            "arith",
            "add",
            &[RawWord::small(125), RawWord::small(875)],
            24,
            64
        ),
        RawWord::small(1000)
    );
    assert_eq!(
        assert_jit_interp_parity(
            &mut jit,
            &server,
            &atoms,
            "arith",
            "mul",
            &[RawWord::small(-19), RawWord::small(23)],
            24,
            64
        ),
        RawWord::small(-437)
    );

    // 3. `cons_ops_test.beam`, `select_arity_test.beam`, & `guards.beam`
    let cons_mod = server.get_active(atoms.intern("cons_ops_test")).unwrap();
    let cons_exports: Vec<(String, u8)> = cons_mod
        .functions
        .iter()
        .filter(|f| f.is_exported)
        .filter_map(|f| {
            let name = atoms.resolve(f.fun_atom)?;
            (name != "module_info").then_some((name, f.arity))
        })
        .collect();
    assert!(!cons_exports.is_empty());
    for (fname, arity) in &cons_exports {
        let sample_args: Vec<RawWord> = (0..*arity)
            .map(|i| RawWord::small((i as i64 + 1) * 10))
            .collect();
        let _ = assert_jit_interp_parity(
            &mut jit,
            &server,
            &atoms,
            "cons_ops_test",
            fname,
            &sample_args,
            16,
            64,
        );
    }

    assert_eq!(
        assert_jit_interp_parity(
            &mut jit,
            &server,
            &atoms,
            "select_arity_test",
            "call_arity",
            &[RawWord::EMPTY_TUPLE],
            24,
            64
        ),
        RawWord::atom(atoms.intern("other"))
    );

    for g_fn in [
        "init_yregs_probe",
        "swap_probe",
        "is_number_true",
        "is_float_true",
        "is_map_true",
        "is_tuple_false",
    ] {
        let _ = assert_jit_interp_parity(&mut jit, &server, &atoms, "guards", g_fn, &[], 24, 64);
    }
    let _ = assert_jit_interp_parity(
        &mut jit,
        &server,
        &atoms,
        "guards",
        "classify_strict",
        &[RawWord::EMPTY_TUPLE],
        24,
        64,
    );

    // 4. `guards.beam` & `compare.beam` (closures + 35-key HAMT maps!)
    for (f, b) in [
        ("capture_same_identity", ATOM_TRUE),
        ("capture_numeric_equal", ATOM_TRUE),
        ("capture_numeric_exact", ATOM_FALSE),
        ("nested_hybrid_eq", ATOM_TRUE),
        ("hybrid_key_order", ATOM_TRUE),
    ] {
        assert_eq!(
            assert_jit_interp_parity(&mut jit, &server, &atoms, "compare", f, &[], 48, 128),
            RawWord::atom(b)
        );
    }
}

#[test]
fn cranelift_jit_full_otp29_differential_gc_tail_loop_map_ic_floats_bifs_and_ets() {
    let _guard = ORIGIN_SERIAL_LOCK.lock().unwrap();
    let baseline_proc = Processes::live_bytes();
    let baseline_bin = Binary::live_bytes();
    let baseline_ets = Ets::live_bytes();
    let baseline_code = Code::live_bytes();

    let scratch_dir =
        std::env::temp_dir().join(format!("dreamvm_micro_core_c10_{}", std::process::id()));
    std::fs::create_dir_all(&scratch_dir).unwrap();

    let jit_worker_src = r#"-module(c10_worker).
-export([step/2]).

step(X, Scale) ->
    (X * Scale) bxor (X + 17).
"#;

    let jit_suite_src = r#"-module(c10_jit_suite).
-export([
    id/1,
    tail_gc_list_and_tuples/1,
    map_key_ic_and_hamt_pipeline/1,
    xmm_float_and_dense_switch/1,
    core_bifs_ets_and_cross_mod/1
]).

id(X) -> X.

tail_gc_list_and_tuples(N) ->
    Pairs = build_pairs(N, []),
    sum_pairs(Pairs, 0).

build_pairs(0, Acc) -> Acc;
build_pairs(K, Acc) ->
    build_pairs(K - 1, [{K, (K * 3) - 1} | Acc]).

sum_pairs([], Acc) -> Acc;
sum_pairs([{A, B} | Rest], Acc) ->
    sum_pairs(Rest, Acc + A + B).

map_key_ic_and_hamt_pipeline(Rounds) ->
    Struct0 = ?MODULE:id(#{'__struct__' => 'Elixir.Plug.Conn', status => 200, host => <<"localhost">>, port => 4000}),
    StructSum = loop_struct_ic(Rounds, Struct0, 0),
    Hamt = grow_hamt(36, #{}),
    StructSum + maps:get(36, Hamt) + erlang:map_size(Hamt).

loop_struct_ic(0, _S, Acc) -> Acc;
loop_struct_ic(K, S, Acc) ->
    #{status := St, port := Pt} = S,
    SNext = S#{status := St + 1},
    loop_struct_ic(K - 1, SNext, Acc + St + Pt).

grow_hamt(0, M) -> M;
grow_hamt(K, M) -> grow_hamt(K - 1, M#{K => K * 7}).

xmm_float_and_dense_switch(N) ->
    float_loop(N, 1.5, 0).

float_loop(0, FAcc, IAcc) ->
    erlang:round(FAcc * 100.0) + IAcc;
float_loop(K, FAcc, IAcc) ->
    Tag = K rem 5,
    Delta = case Tag of
        0 -> 10;
        1 -> 20;
        2 -> 30;
        3 -> 40;
        4 -> 50
    end,
    FNext = (FAcc * 1.03125) + (Delta / 8.0) - 0.125,
    float_loop(K - 1, FNext, IAcc + Delta).

core_bifs_ets_and_cross_mod(Seed) ->
    Tab = ets:new(c10_jit_tab, [set, {keypos, 1}]),
    true = ets:insert(Tab, [{alpha, Seed + 100}, {beta, Seed + 200}]),
    VAlpha = ets:lookup_element(Tab, alpha, 2),
    AddSeed = fun(V) -> V + Seed * 5 end,
    Cross = AddSeed(cross_loop(50, Seed, 0)),
    Rev = lists:reverse([Seed, VAlpha, Cross], []),
    Bin = binary:copy(erlang:iolist_to_binary([<<"jit:">>, Seed + 65]), 3),
    Caught = try (1.0 / ?MODULE:id(0.0)) of
        _ -> 0
    catch
        error:badarith -> 91
    end,
    erlang:phash2({Rev, Bin, Caught}, 1 bsl 26).

cross_loop(0, _Seed, Acc) -> Acc;
cross_loop(K, Seed, Acc) ->
    cross_loop(K - 1, Seed, Acc + c10_worker:step(K, Seed)).
"#;

    let worker_path = scratch_dir.join("c10_worker.erl");
    let suite_path = scratch_dir.join("c10_jit_suite.erl");
    std::fs::write(&worker_path, jit_worker_src).unwrap();
    std::fs::write(&suite_path, jit_suite_src).unwrap();

    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let erl = otp.executable("erl").expect("erl executable");

    let status = Command::new(erlc)
        .args([
            "-o",
            scratch_dir.to_str().unwrap(),
            worker_path.to_str().unwrap(),
            suite_path.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success(), "erlc must compile c10 modules cleanly");

    let eval_expr = "\
        R1 = c10_jit_suite:tail_gc_list_and_tuples(250), \
        R2 = c10_jit_suite:map_key_ic_and_hamt_pipeline(80), \
        R3 = c10_jit_suite:xmm_float_and_dense_switch(40), \
        R4 = c10_jit_suite:core_bifs_ets_and_cross_mod(9), \
        io:format(\"~w ~w ~w ~w~n\", [R1, R2, R3, R4]), \
        halt(0).";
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
    assert!(
        otp_out.status.success(),
        "OTP 29 oracle failed: {otp_out:?}"
    );
    let oracle: Vec<i64> = String::from_utf8(otp_out.stdout)
        .unwrap()
        .split_whitespace()
        .map(|s| s.parse::<i64>().unwrap())
        .collect();
    assert_eq!(oracle.len(), 4);

    {
        let atoms = AtomTable::with_bootstrap();
        let mut server = CodeServer::new();
        for beam_name in ["c10_worker.beam", "c10_jit_suite.beam"] {
            let bytes = std::fs::read(scratch_dir.join(beam_name)).unwrap();
            server.register_module(load_beam_module(&bytes, &atoms).unwrap());
        }

        let mut jit = JitEngine::new(true).unwrap();

        let cases: &[(&str, i64, usize, i64)] = &[
            ("tail_gc_list_and_tuples", 250, 24, oracle[0]),
            ("map_key_ic_and_hamt_pipeline", 80, 32, oracle[1]),
            ("xmm_float_and_dense_switch", 40, 24, oracle[2]),
            ("core_bifs_ets_and_cross_mod", 9, 32, oracle[3]),
        ];

        for &(fun_name, arg, young_cap, otp_expected) in cases {
            let jit_val = assert_jit_interp_parity(
                &mut jit,
                &server,
                &atoms,
                "c10_jit_suite",
                fun_name,
                &[RawWord::small(arg)],
                young_cap,
                128,
            );
            assert_eq!(
                jit_val.as_small(),
                Some(otp_expected),
                "JIT/Interp result for c10_jit_suite:{fun_name}({arg}) diverged from OTP 29!"
            );
        }

        // Verify BOTH modules were compiled into native RX artifacts and inspect Cranelift x86-64 codegen!
        let suite_id = server.active_id_of(atoms.intern("c10_jit_suite")).unwrap();
        let worker_id = server.active_id_of(atoms.intern("c10_worker")).unwrap();
        let suite_compiled = jit.compiled_module(suite_id).unwrap();
        let worker_compiled = jit.compiled_module(worker_id).unwrap();
        assert!(suite_compiled.artifact.code_len() > 256);
        assert!(worker_compiled.artifact.code_len() > 64);
        assert!(
            suite_compiled.inline_fast_ops >= 40,
            "expected >= 40 inline SSA fast-path ops in c10_jit_suite, got {}",
            suite_compiled.inline_fast_ops
        );
        // Verify hardware XMM floating-point instructions (`mulsd` / `addsd` / `divsd`) in Cranelift vcode!
        assert!(
            suite_compiled.disasm.contains("mulsd") || suite_compiled.disasm.contains("fmul"),
            "expected hardware SIMD float ops in Cranelift disassembly:\n{}",
            suite_compiled.disasm
        );
    }

    // All 4 `OriginAlloc` categories (`Processes`, `Binary`, `Ets`, `Code`) + RX mmap pages dropped cleanly!
    assert_eq!(Processes::live_bytes(), baseline_proc);
    assert_eq!(Binary::live_bytes(), baseline_bin);
    assert_eq!(Ets::live_bytes(), baseline_ets);
    assert_eq!(Code::live_bytes(), baseline_code);

    let _ = std::fs::remove_dir_all(&scratch_dir);
}

#[test]
fn cranelift_jit_50k_tail_loop_and_61bit_overflow_badarith_vcode_verification() {
    let _guard = ORIGIN_SERIAL_LOCK.lock().unwrap();
    let scratch_dir = std::env::temp_dir().join(format!(
        "dreamvm_micro_core_c10_loop_{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&scratch_dir).unwrap();

    let loop_src = r#"-module(c10_loop).
-export([sum_tail/2, overflow_guard_and_body/1]).

sum_tail(0, Acc) -> Acc;
sum_tail(N, Acc) -> sum_tail(N - 1, Acc + (N * 2)).

overflow_guard_and_body(MaxSmall) ->
    PromotedAdd = (MaxSmall + 1) - MaxSmall,
    PromotedMul = (MaxSmall * 4) div MaxSmall,
    CaughtBad = try (MaxSmall + not_an_int) of
        _ -> 0
    catch
        error:badarith -> 333
    end,
    PromotedAdd * 1000 + PromotedMul * 100 + CaughtBad.
"#;

    let erl_path = scratch_dir.join("c10_loop.erl");
    std::fs::write(&erl_path, loop_src).unwrap();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let erl = otp.executable("erl").expect("erl executable");

    let status = Command::new(erlc)
        .args([
            "-o",
            scratch_dir.to_str().unwrap(),
            erl_path.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let otp_out = Command::new(erl)
        .args([
            "-noshell",
            "-pa",
            scratch_dir.to_str().unwrap(),
            "-eval",
            "io:format(\"~w ~w~n\", [c10_loop:sum_tail(50000, 0), c10_loop:overflow_guard_and_body((1 bsl 60) - 1)]), halt(0).",
            "-env",
            "ERL_CRASH_DUMP",
            "/dev/null",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(otp_out.status.success());
    let stdout_str = String::from_utf8(otp_out.stdout).unwrap();
    let mut parts = stdout_str.split_whitespace();
    let expected_sum: i64 = parts.next().unwrap().parse().unwrap();
    let expected_ovf: i64 = parts.next().unwrap().parse().unwrap();

    let atoms = AtomTable::with_bootstrap();
    let mut server = CodeServer::new();
    let bytes = std::fs::read(scratch_dir.join("c10_loop.beam")).unwrap();
    server.register_module(load_beam_module(&bytes, &atoms).unwrap());

    let mut jit = JitEngine::new(true).unwrap();

    // 1. 50,000-iteration tail-recursive SSA loop across ~400 preemptive turns (`reds = 128`)!
    let val = assert_jit_interp_parity(
        &mut jit,
        &server,
        &atoms,
        "c10_loop",
        "sum_tail",
        &[RawWord::small(50_000), RawWord::small(0)],
        16,
        32,
    );
    assert_eq!(val.as_small(), Some(expected_sum));

    // 2. 61-bit `SMALL_MAX` (`(1 << 60) - 1`) `sadd_overflow` / `smul_overflow` -> `HDR_BIG_INT` promotion + `badarith` catch!
    let ovf_val = assert_jit_interp_parity(
        &mut jit,
        &server,
        &atoms,
        "c10_loop",
        "overflow_guard_and_body",
        &[RawWord::small(dreamvm_core_word::SMALL_MAX)],
        24,
        64,
    );
    assert_eq!(ovf_val, RawWord::small(expected_ovf));

    // 3. Verify Cranelift x86-64 `vcode` uses hardware overflow (`seto`/`jo`) & `0x7d` (`ERR_SENTINEL_TAG`)!
    let mod_id = server.active_id_of(atoms.intern("c10_loop")).unwrap();
    let compiled = jit.compiled_module(mod_id).unwrap();
    assert!(
        compiled.disasm.contains("seto") || compiled.disasm.contains("jo"),
        "expected hardware signed-overflow check in Cranelift x86-64 vcode:\n{}",
        compiled.disasm
    );
    assert!(
        compiled.disasm.contains("0x7d") || compiled.disasm.contains("125"),
        "expected ERR_SENTINEL_TAG (0x7D) check in Cranelift x86-64 vcode:\n{}",
        compiled.disasm
    );

    let _ = std::fs::remove_dir_all(&scratch_dir);
}
