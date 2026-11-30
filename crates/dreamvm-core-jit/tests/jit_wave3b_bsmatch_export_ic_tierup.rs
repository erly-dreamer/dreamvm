#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Duration;

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeServer, JIT_STATE_READY, JIT_WARMUP_THRESHOLD};
use dreamvm_core_exec::beam_ops::{BeamExecResult, execute_beam_mfa};
use dreamvm_core_jit::JitEngine;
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

fn eval_otp29_oracle(code_paths: &[&Path], expr: &str) -> String {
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
    let full_eval = format!("io:format(\"~p\", [{expr}]), halt(0).");
    let out = output_bounded(
        cmd.args(["-eval", &full_eval])
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(20),
    );
    assert!(
        out.status.success(),
        "OTP 29 oracle failed on `{expr}`: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn unwrap_small_ok(res: BeamExecResult, ctx: &str) -> i64 {
    match res {
        BeamExecResult::Ok { value, .. } => value
            .as_small()
            .unwrap_or_else(|| panic!("{ctx}: expected Small integer, got {value:?}")),
        other => panic!("{ctx}: expected Ok(Small), got {other:?}"),
    }
}

fn register_beam(server: &mut CodeServer, atoms: &AtomTable, beam_bytes: &[u8]) -> u32 {
    let module = load_beam_module(beam_bytes, atoms).expect("load .beam module");
    let name_atom = module.name_atom;
    let _ = server.register_module(module);
    server
        .active_id_of(name_atom)
        .expect("registered module active_id")
}

#[test]
fn cranelift_jit_bsmatch_bswap_packet_parser_heap_and_refc_minor_gc_otp29_parity() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = std::env::temp_dir().join(format!("dreamvm_c14_bs_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);

    let pkt_erl = r#"-module(c14_pkt).
-export([
    run_heap_packets/0,
    run_refc_stream/1,
    run_bitfield_and_backtrack/0
]).

run_heap_packets() ->
    Stream = <<
        1:8, 4:16/big, 16#11223344:32/big, "abcd",
        2:8, 3:16/big, 16#89ABCDEF:32/big, "xyz",
        3:8, 0:16/big, 16#00010002:32/big,
        9:8, 5:16/big, 16#7F00FF10:32/big, "hello"
    >>,
    parse_frames(Stream, 0).

run_refc_stream(Copies) ->
    Chunk = <<
        7:8, 6:16/big, 16#10203040:32/big, "packet",
        4:8, 5:16/big, 16#A0B0C0D0:32/big, "frame",
        8:8, 2:16/big, 16#01020304:32/big, "ok"
    >>,
    BigStream = binary:copy(Chunk, Copies),
    parse_frames(BigStream, 0).

parse_frames(<<>>, Acc) ->
    Acc;
parse_frames(<<Type:8, Len:16/big, Seq:32/big, Payload:Len/binary, Rest/binary>>, Acc) ->
    PayTag = case Payload of
        <<First:8, _/binary>> -> First;
        <<>> -> 17
    end,
    NextAcc = ((Acc * 131) + Type + Len + (Seq band 16#FFFFFF) + erlang:byte_size(Payload) + PayTag)
        band 16#3FFFFFFF,
    parse_frames(Rest, NextAcc);
parse_frames(_Truncated, Acc) ->
    Acc + 999999.

run_bitfield_and_backtrack() ->
    A = classify_header(<<"PING", 515:16/big, "tail">>),
    B = classify_header(<<"PONG", 772:16/big, "more">>),
    C = classify_header(<<"DATA", 16#01020304:32/big>>),
    D = decode_bitfields(<<5:3, (-109):13/signed-big, 16#3412:16/little, 2#10110:5>>),
    A * 100000 + B * 1000 + C + D.

classify_header(<<"PING", Id:16/big, Rest/binary>>) ->
    Id + erlang:byte_size(Rest);
classify_header(<<"PONG", Id:16/big, Rest/binary>>) ->
    (Id * 2) + erlang:byte_size(Rest);
classify_header(<<"DATA", Seq:32/big>>) ->
    Seq band 16#FFFF;
classify_header(_) ->
    -1.

decode_bitfields(<<Flags:3, SignedDelta:13/signed-big, LeCode:16/little, Tail:5/bits>>) ->
    <<TailVal:5>> = Tail,
    (Flags * 1000) + SignedDelta + LeCode + TailVal.
"#;

    let beam_bytes = compile_erl_to_beam(&scratch, "c14_pkt", pkt_erl);

    let atoms = AtomTable::with_bootstrap();
    let mut server = CodeServer::new();
    let mod_id = register_beam(&mut server, &atoms, &beam_bytes);

    let mut jit = JitEngine::new(true).expect("host Cranelift JIT");
    let compiled = jit
        .get_or_compile(&server, mod_id)
        .expect("compile c14_pkt");
    assert!(compiled.inline_fast_ops > 20);
    #[cfg(target_arch = "x86_64")]
    {
        let dis = compiled.disasm.to_ascii_lowercase();
        assert!(
            dis.contains("bswap") || dis.contains("rol"),
            "expected hardware endian swap (`bswap`/`rol`) in Cranelift x86-64 vcode:\n{}",
            compiled.disasm
        );
    }

    // 1. `HeapBin` multi-packet parse under tight `young_cap = 32`!
    let otp_heap: i64 = eval_otp29_oracle(&[&scratch], "c14_pkt:run_heap_packets()")
        .parse()
        .unwrap();
    let interp_heap = unwrap_small_ok(
        execute_beam_mfa(&server, &atoms, "c14_pkt", "run_heap_packets", &[], 32, 256).unwrap(),
        "interp run_heap_packets",
    );
    let (jit_heap_opt, _heap_stats) = jit
        .execute_beam_mfa_with_stats(&server, &atoms, "c14_pkt", "run_heap_packets", &[], 32, 256)
        .unwrap();
    let jit_heap = unwrap_small_ok(jit_heap_opt.unwrap(), "jit run_heap_packets");
    assert_eq!(interp_heap, otp_heap);
    assert_eq!(jit_heap, otp_heap);

    // 2. `RefcBin` (`> 4 KB`, 300 frames = 100 copies * 3 frames) under tight `young_cap = 32`,
    // forcing dozens of Minor GCs while `HDR_MATCH_CTX` and `HDR_SUB_BIN` slices are live!
    let otp_refc: i64 = eval_otp29_oracle(&[&scratch], "c14_pkt:run_refc_stream(120)")
        .parse()
        .unwrap();
    let copies_arg = [RawWord::small(120)];
    let interp_refc = unwrap_small_ok(
        execute_beam_mfa(
            &server,
            &atoms,
            "c14_pkt",
            "run_refc_stream",
            &copies_arg,
            32,
            512,
        )
        .unwrap(),
        "interp run_refc_stream",
    );
    let jit_refc = unwrap_small_ok(
        jit.execute_beam_mfa(
            &server,
            &atoms,
            "c14_pkt",
            "run_refc_stream",
            &copies_arg,
            32,
            512,
        )
        .unwrap()
        .unwrap(),
        "jit run_refc_stream",
    );
    assert_eq!(interp_refc, otp_refc);
    assert_eq!(jit_refc, otp_refc);

    // 3. Backtracking (`bs_get_position` / `bs_set_position` / `match_string`), signed-big,
    // little-endian, and sub-byte bitstrings!
    let otp_bf: i64 = eval_otp29_oracle(&[&scratch], "c14_pkt:run_bitfield_and_backtrack()")
        .parse()
        .unwrap();
    let interp_bf = unwrap_small_ok(
        execute_beam_mfa(
            &server,
            &atoms,
            "c14_pkt",
            "run_bitfield_and_backtrack",
            &[],
            48,
            256,
        )
        .unwrap(),
        "interp run_bitfield_and_backtrack",
    );
    let jit_bf = unwrap_small_ok(
        jit.execute_beam_mfa(
            &server,
            &atoms,
            "c14_pkt",
            "run_bitfield_and_backtrack",
            &[],
            48,
            256,
        )
        .unwrap()
        .unwrap(),
        "jit run_bitfield_and_backtrack",
    );
    assert_eq!(interp_bf, otp_bf);
    assert_eq!(jit_bf, otp_bf);

    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn cranelift_jit_export_ic_direct_native_calls_hot_reload_and_cross_module_unwind_otp29_parity() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = std::env::temp_dir().join(format!("dreamvm_c14_eic_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let v1_dir = scratch.join("v1");
    let v2_dir = scratch.join("v2");

    let alpha_erl = r#"-module(c14_alpha).
-export([ring_entry/2, ring_back/2, chain_sum/2, catch_cross_all/0, safe_call_beta/1]).

ring_entry(0, Acc) -> Acc;
ring_entry(N, Acc) ->
    c14_beta:hop(N - 1, (Acc * 3 + N) band 16#1FFFFFFF).

ring_back(0, Acc) -> Acc;
ring_back(N, Acc) ->
    ring_entry(N, (Acc bxor (N * 17)) band 16#1FFFFFFF).

chain_sum(0, Acc) -> Acc;
chain_sum(K, Acc) ->
    V = c14_beta:compute(K),
    chain_sum(K - 1, (Acc + V) band 16#3FFFFFFF).

catch_cross_all() ->
    A = run_one_cross(0),
    B = run_one_cross(1),
    C = run_one_cross(2),
    D = run_one_cross(3),
    A + B * 10 + C * 100 + D * 1000.

run_one_cross(Mode) ->
    try c14_beta:maybe_raise(Mode) of
        Val -> Val
    catch
        throw:{fast_bail, N} -> N + 5;
        error:{bad_frame, N}:Stack ->
            case is_list(Stack) of
                true -> N + 9;
                false -> -99
            end;
        exit:halt_step -> 77
    end.

safe_call_beta(X) ->
    try c14_beta:compute(X) of
        V -> V
    catch
        error:undef -> -404
    end.
"#;

    let gamma_erl = r#"-module(c14_gamma).
-export([relay/2, mix/1]).

relay(N, Acc) ->
    c14_alpha:ring_back(N, (Acc + N * 7 + 11) band 16#1FFFFFFF).

mix(X) ->
    (X * 13) bxor (X + 29).
"#;

    let beta_v1_erl = r#"-module(c14_beta).
-export([hop/2, compute/1, maybe_raise/1]).

hop(N, Acc) ->
    c14_gamma:relay(N, (Acc + 101) band 16#1FFFFFFF).

compute(X) ->
    c14_gamma:mix(X) + 1000.

maybe_raise(0) -> 42;
maybe_raise(1) -> erlang:throw({fast_bail, 15});
maybe_raise(2) -> erlang:error({bad_frame, 23});
maybe_raise(3) -> erlang:exit(halt_step).
"#;

    let beta_v2_erl = r#"-module(c14_beta).
-export([hop/2, compute/1, maybe_raise/1]).

hop(N, Acc) ->
    c14_gamma:relay(N, (Acc + 909) band 16#1FFFFFFF).

compute(X) ->
    (c14_gamma:mix(X) * 2) + 5000.

maybe_raise(M) -> 500 + M.
"#;

    let alpha_beam = compile_erl_to_beam(&v1_dir, "c14_alpha", alpha_erl);
    let gamma_beam = compile_erl_to_beam(&v1_dir, "c14_gamma", gamma_erl);
    let beta_v1_beam = compile_erl_to_beam(&v1_dir, "c14_beta", beta_v1_erl);
    let beta_v2_beam = compile_erl_to_beam(&v2_dir, "c14_beta", beta_v2_erl);

    let atoms = AtomTable::with_bootstrap();
    let mut server = CodeServer::new();
    let alpha_id = register_beam(&mut server, &atoms, &alpha_beam);
    let gamma_id = register_beam(&mut server, &atoms, &gamma_beam);
    let beta_v1_id = register_beam(&mut server, &atoms, &beta_v1_beam);

    let mut jit = JitEngine::new(false).expect("host Cranelift JIT");
    // Compile all 3 modules so RX pointers are published before running!
    let _ = jit.get_or_compile(&server, alpha_id).unwrap();
    let _ = jit.get_or_compile(&server, gamma_id).unwrap();
    let _ = jit.get_or_compile(&server, beta_v1_id).unwrap();

    // Warm ExportICs on round 1, then verify direct native-to-native `call_indirect` hits on round 2!
    let ring_args = [RawWord::small(60), RawWord::small(7)];
    let otp_ring_v1: i64 = eval_otp29_oracle(&[&v1_dir], "c14_alpha:ring_entry(60, 7)")
        .parse()
        .unwrap();
    let _ = jit
        .execute_beam_mfa(
            &server,
            &atoms,
            "c14_alpha",
            "ring_entry",
            &ring_args,
            64,
            256,
        )
        .unwrap();
    let (ring_res_v1, ring_stats_v1) = jit
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "c14_alpha",
            "ring_entry",
            &ring_args,
            64,
            256,
        )
        .unwrap();
    assert_eq!(
        unwrap_small_ok(ring_res_v1.unwrap(), "jit ring v1"),
        otp_ring_v1
    );
    assert!(
        ring_stats_v1.native_ext_calls >= 120,
        "expected direct native-to-native ExportIC calls across 3-module ring, got {ring_stats_v1:?}"
    );

    // Non-tail cross-module call chain (`c14_alpha -> c14_beta -> c14_gamma`):
    let otp_chain_v1: i64 = eval_otp29_oracle(&[&v1_dir], "c14_alpha:chain_sum(45, 0)")
        .parse()
        .unwrap();
    let chain_args = [RawWord::small(45), RawWord::small(0)];
    let _ = jit
        .execute_beam_mfa(
            &server,
            &atoms,
            "c14_alpha",
            "chain_sum",
            &chain_args,
            64,
            256,
        )
        .unwrap();
    let (chain_res_v1, chain_stats_v1) = jit
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "c14_alpha",
            "chain_sum",
            &chain_args,
            64,
            256,
        )
        .unwrap();
    assert_eq!(
        unwrap_small_ok(chain_res_v1.unwrap(), "jit chain v1"),
        otp_chain_v1
    );
    assert!(
        chain_stats_v1.native_ext_calls >= 80,
        "expected direct native-to-native non-tail ExportIC calls, got {chain_stats_v1:?}"
    );

    // Cross-module exception unwind (`c14_beta:maybe_raise` entered natively -> caught in `c14_alpha` `try ... catch`!):
    let otp_cross_exc: i64 = eval_otp29_oracle(&[&v1_dir], "c14_alpha:catch_cross_all()")
        .parse()
        .unwrap();
    let interp_cross_exc = unwrap_small_ok(
        execute_beam_mfa(
            &server,
            &atoms,
            "c14_alpha",
            "catch_cross_all",
            &[],
            64,
            256,
        )
        .unwrap(),
        "interp catch_cross_all",
    );
    let jit_cross_exc = unwrap_small_ok(
        jit.execute_beam_mfa(
            &server,
            &atoms,
            "c14_alpha",
            "catch_cross_all",
            &[],
            64,
            256,
        )
        .unwrap()
        .unwrap(),
        "jit catch_cross_all",
    );
    assert_eq!(interp_cross_exc, otp_cross_exc);
    assert_eq!(jit_cross_exc, otp_cross_exc);

    // Hot-reload `c14_beta` `v1 -> v2`: `ModuleEpoch` bumps & `mod_gen_epochs[v1_id]` becomes `0`,
    // immediately invalidating `c14_alpha`'s `ExportIC` WITHOUT recompiling `c14_alpha`!
    let beta_v2_id = register_beam(&mut server, &atoms, &beta_v2_beam);
    let _ = jit.get_or_compile(&server, beta_v2_id).unwrap();

    // Note: in `erl`, each `-pa Dir` prepends `Dir` to the front of the code path,
    // so `[&v1_dir, &v2_dir]` puts `v2_dir` first so OTP loads `v2/c14_beta.beam`!
    let otp_chain_v2: i64 = eval_otp29_oracle(&[&v1_dir, &v2_dir], "c14_alpha:chain_sum(45, 0)")
        .parse()
        .unwrap();
    assert_ne!(otp_chain_v1, otp_chain_v2);

    let interp_chain_v2 = unwrap_small_ok(
        execute_beam_mfa(
            &server,
            &atoms,
            "c14_alpha",
            "chain_sum",
            &chain_args,
            64,
            256,
        )
        .unwrap(),
        "interp chain v2",
    );
    let _ = jit
        .execute_beam_mfa(
            &server,
            &atoms,
            "c14_alpha",
            "chain_sum",
            &chain_args,
            64,
            256,
        )
        .unwrap();
    let (jit_chain_v2_opt, chain_stats_v2) = jit
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "c14_alpha",
            "chain_sum",
            &chain_args,
            64,
            256,
        )
        .unwrap();
    assert_eq!(interp_chain_v2, otp_chain_v2);
    assert_eq!(
        unwrap_small_ok(jit_chain_v2_opt.unwrap(), "jit chain v2"),
        otp_chain_v2
    );
    assert!(chain_stats_v2.native_ext_calls >= 80);

    // Purge `v1`, then `delete_module(c14_beta)`: `ExportIC` immediately misses & raises `error:undef`!
    let beta_atom = atoms.intern("c14_beta");
    assert!(server.soft_purge(beta_atom, |_| false));
    assert_eq!(server.delete_module(beta_atom), Ok(true));
    let safe_arg = [RawWord::small(12)];
    let interp_undef = unwrap_small_ok(
        execute_beam_mfa(
            &server,
            &atoms,
            "c14_alpha",
            "safe_call_beta",
            &safe_arg,
            64,
            256,
        )
        .unwrap(),
        "interp safe_call_beta after delete_module",
    );
    let jit_undef = unwrap_small_ok(
        jit.execute_beam_mfa(
            &server,
            &atoms,
            "c14_alpha",
            "safe_call_beta",
            &safe_arg,
            64,
            256,
        )
        .unwrap()
        .unwrap(),
        "jit safe_call_beta after delete_module",
    );
    assert_eq!(interp_undef, -404);
    assert_eq!(jit_undef, -404);

    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn cranelift_jit_switches_closures_and_legacy_catch_otp29_parity() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = std::env::temp_dir().join(format!("dreamvm_c14_sw_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);

    let sw_erl = r#"-module(c14_sw).
-compile(nowarn_deprecated_catch).
-export([run_all/1]).

run_all(Seed) ->
    TupScore = sum_tuple_shapes([
        {},
        {Seed},
        {Seed, 10},
        {Seed, 20, 30},
        {Seed, 1, 2, 3, 4},
        not_a_tuple
    ], 0),
    AtomScore = sum_atom_and_sparse_select([
        alpha, beta, gamma, delta, omega, -1000, 0, 4096, 999999
    ], 0),
    FunScore = closure_pipeline(35, Seed),
    CatchScore = legacy_catch_matrix(Seed),
    TupScore + AtomScore + FunScore + CatchScore.

sum_tuple_shapes([], Acc) -> Acc;
sum_tuple_shapes([H | T], Acc) ->
    V = case H of
        {} -> 7;
        {A} -> A + 11;
        {A, B} -> A * 2 + B;
        {A, B, C} -> A + B + C;
        {A, B, C, D, E} -> A + B + C + D + E;
        _ -> 3
    end,
    sum_tuple_shapes(T, Acc + V).

sum_atom_and_sparse_select([], Acc) -> Acc;
sum_atom_and_sparse_select([H | T], Acc) ->
    V = case H of
        alpha -> 101;
        beta -> 202;
        gamma -> 303;
        delta -> 404;
        -1000 -> 505;
        0 -> 606;
        4096 -> 707;
        _ -> 19
    end,
    sum_atom_and_sparse_select(T, Acc + V).

closure_pipeline(N, Base) ->
    F0 = fun(X) -> X + 3 end,
    F2 = fun(X) -> (X * Base) + N end,
    Offset = Base + 9,
    Scale = 4,
    Mask = 16#FFFF,
    F4 = fun(X) -> ((X + Offset) * Scale + Base) band Mask end,
    apply_funs_loop(N, F0, F2, F4, 0).

apply_funs_loop(0, _F0, _F2, _F4, Acc) -> Acc;
apply_funs_loop(K, F0, F2, F4, Acc) ->
    Step = F4(F2(F0(K))),
    apply_funs_loop(K - 1, F0, F2, F4, Acc + Step).

legacy_catch_matrix(Seed) ->
    C1 = (catch (Seed + 25)),
    C2 = (catch erlang:throw(Seed * 3)),
    C3 = case (catch erlang:exit({stopped, Seed})) of
        {'EXIT', {stopped, V}} -> V + 40;
        _ -> -1
    end,
    C4 = case (catch erlang:error(boom_err)) of
        {'EXIT', {boom_err, Stack}} when is_list(Stack) -> 88;
        _ -> -2
    end,
    C1 + C2 + C3 + C4.
"#;

    let beam_bytes = compile_erl_to_beam(&scratch, "c14_sw", sw_erl);
    let atoms = AtomTable::with_bootstrap();
    let mut server = CodeServer::new();
    let _ = register_beam(&mut server, &atoms, &beam_bytes);

    let mut jit = JitEngine::new(false).unwrap();
    for seed in [1_i64, 13, 42] {
        let otp_val: i64 = eval_otp29_oracle(&[&scratch], &format!("c14_sw:run_all({seed})"))
            .parse()
            .unwrap();
        let args = [RawWord::small(seed)];
        let interp_val = unwrap_small_ok(
            execute_beam_mfa(&server, &atoms, "c14_sw", "run_all", &args, 32, 256).unwrap(),
            "interp c14_sw:run_all",
        );
        let jit_val = unwrap_small_ok(
            jit.execute_beam_mfa(&server, &atoms, "c14_sw", "run_all", &args, 32, 256)
                .unwrap()
                .unwrap(),
            "jit c14_sw:run_all",
        );
        assert_eq!(interp_val, otp_val);
        assert_eq!(jit_val, otp_val);
    }

    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn cranelift_jit_atomic_u8_warmup_tier_up_8_calls_to_native_rx() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = std::env::temp_dir().join(format!("dreamvm_c14_tier_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);

    let tier_erl = r#"-module(c14_tier).
-export([single_step/1, hot_loop/2]).

single_step(X) ->
    (X * X) + (X * 7) + 13.

hot_loop(0, Acc) -> Acc;
hot_loop(N, Acc) ->
    hot_loop(N - 1, (Acc + N * N + 3) band 16#3FFFFFFF).
"#;

    let beam_bytes = compile_erl_to_beam(&scratch, "c14_tier", tier_erl);
    let atoms = AtomTable::with_bootstrap();

    // Part A: 1-call-per-invocation warmup across 20 calls (`1..=7` interp -> `8` compiles -> `9..=20` native RX!).
    {
        let mut server = CodeServer::new();
        let mod_id = register_beam(&mut server, &atoms, &beam_bytes);
        let mod_ref = server.get_by_id(mod_id).unwrap();
        assert_eq!(mod_ref.module_rx_entry(Ordering::Acquire), 0);
        assert_eq!(mod_ref.func_jit_slots()[0].state(Ordering::Acquire), 0);

        let mut jit = JitEngine::new(false).unwrap();
        for call_no in 1..=20_i64 {
            let otp_v: i64 =
                eval_otp29_oracle(&[&scratch], &format!("c14_tier:single_step({call_no})"))
                    .parse()
                    .unwrap();
            let (res_opt, stats) = jit
                .execute_tiered_mfa(
                    &server,
                    &atoms,
                    "c14_tier",
                    "single_step",
                    &[RawWord::small(call_no)],
                    32,
                    128,
                )
                .unwrap();
            let got = unwrap_small_ok(res_opt.unwrap(), "tiered single_step");
            assert_eq!(got, otp_v);

            let m = server.get_by_id(mod_id).unwrap();
            if (call_no as u8) < JIT_WARMUP_THRESHOLD {
                assert_eq!(stats.interp_turns, 1);
                assert_eq!(stats.native_turns, 0);
                assert_eq!(stats.tiered_compilations, 0);
                assert_eq!(m.module_rx_entry(Ordering::Acquire), 0);
                assert_eq!(
                    m.func_jit_slots()[0].state(Ordering::Acquire),
                    call_no as u8
                );
            } else if (call_no as u8) == JIT_WARMUP_THRESHOLD {
                assert_eq!(stats.interp_turns, 1);
                assert_eq!(stats.tiered_compilations, 1);
                let rx = m.module_rx_entry(Ordering::Acquire);
                assert_ne!(rx, 0, "8th call must publish non-zero RX entry ptr");
                assert_eq!(
                    m.func_jit_slots()[0].state(Ordering::Acquire),
                    JIT_STATE_READY
                );
                assert_eq!(m.func_jit_slots()[0].rx_entry(Ordering::Acquire), rx);
            } else {
                assert_eq!(stats.interp_turns, 0);
                assert_eq!(stats.native_turns, 1);
                assert_eq!(stats.tiered_compilations, 0);
            }
        }
    }

    // Part B: Intra-invocation tail-loop tier-up! Slice 1 hits `8` tail calls in the interpreter,
    // compiles at slice 1 preemption, and runs all remaining reduction slices natively!
    {
        let mut server = CodeServer::new();
        let mod_id = register_beam(&mut server, &atoms, &beam_bytes);
        let mut jit = JitEngine::new(false).unwrap();

        let otp_loop: i64 = eval_otp29_oracle(&[&scratch], "c14_tier:hot_loop(1500, 0)")
            .parse()
            .unwrap();
        let (res_opt, stats) = jit
            .execute_tiered_mfa(
                &server,
                &atoms,
                "c14_tier",
                "hot_loop",
                &[RawWord::small(1500), RawWord::small(0)],
                32,
                128,
            )
            .unwrap();
        assert_eq!(
            unwrap_small_ok(res_opt.unwrap(), "tiered hot_loop"),
            otp_loop
        );
        assert_eq!(stats.interp_turns, 1);
        assert_eq!(stats.tiered_compilations, 1);
        assert!(
            stats.native_turns >= 8,
            "expected remaining preemptive slices to run in native RX code, got {stats:?}"
        );
        assert_ne!(
            server
                .get_by_id(mod_id)
                .unwrap()
                .module_rx_entry(Ordering::Acquire),
            0
        );
    }

    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn cranelift_jit_fused_bsmatch_ipv4_unaligned_and_rollback_otp29_parity() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor() + dreamvm_ets::core_bif_link_anchor();
    let scratch = std::env::temp_dir().join(format!("dreamvm_n4_fused_bs_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);

    let n4_erl = r#"-module(n4_fused_bs).
-export([
    run_ipv4_matrix/0,
    run_unaligned_offsets/0,
    run_rollback_cursor_restore/0,
    run_stream_gc_and_clause_tail_fault/0,
    run_writable_bin_ets_freeze_mid_match/0
]).

make_ipv4_pkt(PayLen, Seq) ->
    TotalLen = 20 + PayLen,
    Payload = binary:copy(<<((Seq + 3) band 16#FF):8>>, PayLen),
    <<4:4, 5:4, 16#10:8, TotalLen:16/big, (1000 + Seq):16/big,
      16#4000:16/big, 64:8, 6:8, 16#ABCD:16/big,
      16#7F000001:32/big, 16#0A000002:32/big, Payload/binary>>.

parse_ipv4(<<Vsn:4, Ihl:4, Tos:8, TotalLen:16, Id:16, FlagsFrag:16,
             Ttl:8, Proto:8, Csum:16, Src:32, Dst:32, Payload/binary>>) ->
    RefSz = binary:referenced_byte_size(Payload),
    PaySz = erlang:byte_size(Payload),
    %% Verify OTP on-heap (`<= 64B`) vs sub-binary (`> 64B`) contract too:
    KindScore = case PaySz =< 64 of
        true ->
            case RefSz =:= PaySz of
                true -> 11;
                false -> -999999
            end;
        false ->
            case RefSz >= PaySz of
                true -> 29;
                false -> -888888
            end
    end,
    ((Vsn * 100 + Ihl * 10 + Tos + TotalLen + Id + FlagsFrag + Ttl + Proto + Csum)
        + (Src band 16#FFFF) + (Dst band 16#FFFF) + PaySz * 7 + KindScore) band 16#3FFFFFFF;
parse_ipv4(_) ->
    -1.

run_ipv4_matrix() ->
    %% 1. HeapBin (`0B` = 20B total, `20B` = 40B total)
    H0 = parse_ipv4(make_ipv4_pkt(0, 1)),
    H20 = parse_ipv4(make_ipv4_pkt(20, 2)),
    %% 2. RefcBin (`200B` payload = 220B total, plus `30B` payload inside a sliced RefcBin SubBin!)
    R200 = parse_ipv4(make_ipv4_pkt(200, 3)),
    BigStream = <<(make_ipv4_pkt(30, 4))/binary, (binary:copy(<<77:8>>, 180))/binary>>,
    <<Sub50:50/binary, _/binary>> = BigStream,
    S30 = parse_ipv4(Sub50),
    %% 3. Truncated (< 20B) failure path
    Trunc = parse_ipv4(<<4:4, 5:4, 0:8, 20:16, 1:16>>),
    H0 + H20 * 3 + R200 * 5 + S30 * 7 + Trunc.

%% Exercises every unaligned bit offset `0..=7`, cross-64-bit-window straddling fields,
%% signed big/little integers, `Skip`, `EqBits`, and `MatchString`, plus `r >= 2` trailing-byte edges!
run_unaligned_offsets() ->
    fold_offsets([0, 1, 2, 3, 4, 5, 6, 7], 0).

fold_offsets([], Acc) ->
    Acc;
fold_offsets([Off | Rest], Acc) ->
    Next = (Acc * 31 + check_unaligned_at(Off)) band 16#3FFFFFFF,
    fold_offsets(Rest, Next).

check_unaligned_at(Off) ->
    BitStream = <<
        0:Off,
        4:4, 5:4,
        (-377):13/signed-big,
        2#101:3,
        16#123456789ABC:48/big,
        (-1234):16/signed-little,
        "HDR",
        99:7,
        (Off + 11):5
    >>,
    <<_:Off, Rest/bits>> = BitStream,
    decode_unaligned(Rest) + decode_short_tail_edge(<<0:Off, 2#1101011:7, 0:(8 - ((Off + 7) rem 8))>> , Off).

decode_unaligned(<<4:4, Ihl:4, SBig:13/signed-big, _:3, Wide48:48/big,
                   SLit:16/signed-little, "HDR", Tail7:7, Last5:5>>) ->
    (Ihl + SBig + (Wide48 band 16#FFFFF) + SLit + Tail7 * 13 + Last5) band 16#1FFFFFFF;
decode_unaligned(_) ->
    -777.

decode_short_tail_edge(Bin, Off) ->
    <<_:Off, Sub/bits>> = Bin,
    case Sub of
        <<V:7, _/bits>> -> V;
        _ -> -555
    end.

%% Exercises failure-branch cursor restoration (`bs_get_position`/`bs_set_position` + multi-clause
%% fallback after partial field reads + late `EqBits`/`MatchString` mismatch)!
run_rollback_cursor_restore() ->
    Stream = <<
        1:8, 10:16, "BAD!", 500:16,
        2:8, 25:16, "GOOD", 9:8,
        1:8, 30:16, "OKAY",
        3:8, 7:8
    >>,
    rollback_loop(Stream, 0).

rollback_loop(<<>>, Acc) ->
    Acc;
rollback_loop(<<1:8, A:16/big, "GOOD", B:8, Rest/binary>>, Acc) ->
    rollback_loop(Rest, Acc * 17 + A + B + 100);
rollback_loop(<<1:8, A:16/big, "OKAY", Rest/binary>>, Acc) ->
    rollback_loop(Rest, Acc * 17 + A + 200);
rollback_loop(<<1:8, A:16/big, _Tag:32/big, Fallback:16/big, Rest/binary>>, Acc) ->
    rollback_loop(Rest, Acc * 17 + A + Fallback + 300);
rollback_loop(<<2:8, X:16/big, "GOOD", Y:8, Rest/binary>>, Acc) ->
    rollback_loop(Rest, Acc * 17 + X + Y + 400);
rollback_loop(<<3:8, Z:8, Rest/binary>>, Acc) ->
    rollback_loop(Rest, Acc * 17 + Z + 500).

stream_ipv4(<<4:4, Ihl:4, Tos:8, TotalLen:16, Id:16, FlagsFrag:16,
              Ttl:8, Proto:8, Csum:16, Src:32, Dst:32,
              _Pay:20/binary, Rest/binary>>, Acc) ->
    GcSum = churn_young(24, 0),
    V = (Ihl + Tos + TotalLen + Id + FlagsFrag + Ttl + Proto + Csum
         + (Src band 16#FFFF) + (Dst band 16#FFFF) + GcSum) band 16#3FFFFFFF,
    stream_ipv4(Rest, (Acc + V) band 16#3FFFFFFF);
stream_ipv4(<<>>, Acc) ->
    Acc.

churn_young(0, Acc) -> Acc;
churn_young(N, Acc) ->
    T = {N, Acc, N + 1, N + 2},
    churn_young(N - 1, Acc + element(1, T)).

run_stream_gc_and_clause_tail_fault() ->
    %% Young `HDR_HEAP_BIN` (60B = 1.5 frames -> 1 full 40B frame + 1B `<<69>>` truncated tail)
    %% exercises in-place `X0 -> X2` `HDR_MATCH_CTX` reuse, `cached_bin_word` invalidation across
    %% minor GC, AND clause-rollback `bs_get_tail` reconstructing `<<69>>` for `function_clause`!
    Full2 = <<(make_ipv4_pkt(20, 1))/binary, (make_ipv4_pkt(20, 2))/binary>>,
    OkScore = stream_ipv4(Full2, 0),
    TruncStream = <<(make_ipv4_pkt(20, 3))/binary, 4:4, 5:4>>,
    TruncScore = try stream_ipv4(TruncStream, 10) of
        _ -> -111
    catch
        error:function_clause:Stk1 ->
            case Stk1 of
                [{n4_fused_bs, stream_ipv4, [<<69>>, _], _} | _] -> 701;
                _ -> -222
            end
    end,
    NonBinScore = try stream_ipv4(not_a_bin, 77) of
        _ -> -333
    catch
        error:function_clause:Stk2 ->
            case Stk2 of
                [{n4_fused_bs, stream_ipv4, [not_a_bin, 77], _} | _] -> 903;
                _ -> -444
            end
    end,
    OkScore + TruncScore + NonBinScore.

%% Regression for Round-2 P0: matching an off-heap `BinBacking::Writable` (`> 64B` private append)
%% across JIT loop iterations that call fast `ets:insert/2` (`BinStore::freeze_to_shared`), which
%% replaces `Writable(TrackedBinVec)` with `Shared(Arc<...>)` and frees `TrackedBinVec` without
%% reallocating `heap.young` or `heap.old`!
build_writable_ipv4_stream(0, _Salt, Acc) ->
    Acc;
build_writable_ipv4_stream(N, Salt, Acc) ->
    Seq = (N + Salt) band 16#FF,
    Frame = <<4:4, 5:4, Seq:8, 40:16/big, (2000 + N):16/big,
              16#4000:16/big, 64:8, 17:8, (16#1100 + Seq):16/big,
              16#0A010203:32/big, 16#0A040506:32/big,
              "abcdefghijklmnopqrst">>,
    build_writable_ipv4_stream(N - 1, Salt, <<Acc/binary, Frame/binary>>).

parse_fused_and_ets_freeze(<<4:4, Ihl:4, Tos:8, TotalLen:16, Id:16, FlagsFrag:16,
                             Ttl:8, Proto:8, Csum:16, Src:32, Dst:32,
                             _Pay:20/binary, Rest/binary>>,
                           OrigBin, Tab, Step, Acc) ->
    %% On `Step =:= 1`, `cached_bin_ptr` and `cached_refc_ptr` point at `Writable(TrackedBinVec)`;
    %% `ets:insert/2` runs on `FastJitBifOutcome::Ok` (no `refresh_raw_views`), freezing `OrigBin`
    %% to `Shared` and freeing `TrackedBinVec` immediately before the next fused `BsMatch` step!
    true = ets:insert(Tab, {Step, OrigBin}),
    V = (Ihl + Tos + TotalLen + Id + FlagsFrag + Ttl + Proto + Csum
         + (Src band 16#FFFF) + (Dst band 16#FFFF)) band 16#3FFFFFFF,
    parse_fused_and_ets_freeze(Rest, OrigBin, Tab, Step + 1, (Acc + V) band 16#3FFFFFFF);
parse_fused_and_ets_freeze(<<>>, _OrigBin, _Tab, _Step, Acc) ->
    Acc.

walk_u32_and_ets_freeze(<<W:32/big, Rest/binary>>, OrigBin, Tab, Step, Acc) ->
    true = ets:insert(Tab, {Step, OrigBin}),
    walk_u32_and_ets_freeze(Rest, OrigBin, Tab, Step + 1, (Acc * 3 + (W band 16#FFFF)) band 16#1FFFFFFF);
walk_u32_and_ets_freeze(<<>>, _OrigBin, _Tab, _Step, Acc) ->
    Acc.

writable_freeze_rounds(0, _Tab, Acc) ->
    Acc;
writable_freeze_rounds(R, Tab, Acc) ->
    WBin1 = build_writable_ipv4_stream(8, R * 7, <<>>),
    S1 = parse_fused_and_ets_freeze(WBin1, WBin1, Tab, 1, 0),
    WBin2 = build_writable_ipv4_stream(4, R * 13 + 3, <<>>),
    S2 = walk_u32_and_ets_freeze(WBin2, WBin2, Tab, 500, 0),
    Saved = ets:lookup_element(Tab, 1, 2),
    Sz = erlang:byte_size(Saved),
    writable_freeze_rounds(R - 1, Tab, (Acc + S1 + S2 + Sz) band 16#3FFFFFFF).

run_writable_bin_ets_freeze_mid_match() ->
    Tab = ets:new(n4_writable_freeze_tab, [set]),
    Res = writable_freeze_rounds(24, Tab, 0),
    true = ets:delete(Tab),
    Res.
"#;

    let beam_bytes = compile_erl_to_beam(&scratch, "n4_fused_bs", n4_erl);
    let atoms = AtomTable::with_bootstrap();
    let mut server = CodeServer::new();
    let mod_id = register_beam(&mut server, &atoms, &beam_bytes);

    let mut jit = JitEngine::new(false).expect("host Cranelift JIT");
    let _ = jit
        .get_or_compile(&server, mod_id)
        .expect("compile n4_fused_bs");

    for fun in [
        "run_ipv4_matrix",
        "run_unaligned_offsets",
        "run_rollback_cursor_restore",
        "run_stream_gc_and_clause_tail_fault",
        "run_writable_bin_ets_freeze_mid_match",
    ] {
        let expr = format!("n4_fused_bs:{fun}()");
        let otp_val: i64 = eval_otp29_oracle(&[&scratch], &expr).parse().unwrap();
        let interp_val = unwrap_small_ok(
            execute_beam_mfa(&server, &atoms, "n4_fused_bs", fun, &[], 32, 256).unwrap(),
            &format!("interp {fun}"),
        );
        let jit_val = unwrap_small_ok(
            jit.execute_beam_mfa(&server, &atoms, "n4_fused_bs", fun, &[], 32, 256)
                .unwrap()
                .unwrap(),
            &format!("jit {fun}"),
        );
        assert_eq!(interp_val, otp_val, "interp parity on {fun}");
        assert_eq!(jit_val, otp_val, "jit fused BsMatch parity on {fun}");
    }

    let _ = std::fs::remove_dir_all(&scratch);
}
