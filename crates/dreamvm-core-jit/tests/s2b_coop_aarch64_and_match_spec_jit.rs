#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Stage 2 (`S2-B`) verification suite covering:
//! 1. `SlicePreemptionPolicy` (`Preemptive(NonZeroU32)` & `Cooperative`) + live `SliceBudgetHandle`
//!    (`set_reductions`, including `NonZeroU32::MAX` > `i32::MAX` unsigned reduction arithmetic,
//!    cross-module calls, `erlang:phash2/2`, `erlang:yield/0`, and `receive` waits), checked by
//!    turn counts and OTP-matched results.
//! 2. Full `aarch64` (`CallConv::AppleAarch64` on Darwin, `CallConv::SystemV` on Linux) runtime JIT
//!    and `.o` AOT emission (`sdiv` and intra-module `bl` in the disassembly), plus host
//!    interpreter, JIT and OTP results for `div`/`rem` by `0`, `SMALL_MIN div -1`, an intra-module
//!    call chain, a float accumulator loop, and `BsMatch` non-power-of-two tail units.
//! 3. `#![forbid(unsafe_code)]` Cranelift + Safe-SIMD `MatchSpec` JIT (`SAFE_SIG_MATCH_SPEC`)
//!    3-way differential parity (`MatchSpec JIT == MatchSpec Interp == Live OTP 29.1.2`).

use core::num::NonZeroU32;
use std::path::Path;
use std::process::Command;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use cranelift_codegen::isa::CallConv;
use dreamvm_core_actor::{
    CooperativePolicyImmutableError, DetachedTerm, SignalEnvelope, SliceBudgetHandle,
    SlicePreemptionPolicy,
};
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_exec::beam_ops::{BeamExecResult, execute_beam_mfa};
use dreamvm_core_heap::bigint::{from_i128, to_i128_in_heap};
use dreamvm_core_heap::binary::{alloc_binary_raw, alloc_sub_bin_raw};
use dreamvm_core_heap::ets_full::{DetachedRow, EtsTable, EtsTableType};
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::match_spec::{
    CompiledMatchSpec, LocalProcess, MATCH_SPEC_JIT_HOT_THRESHOLD, ScanState,
};
use dreamvm_core_heap::region::{HeapMut, RegionOwner};
use dreamvm_core_jit::{
    AotCompileOptions, AotTargetTriple, JitCompiler, JitEngine, MatchSpecJitCompiler,
    SharedJitEngine, compile_module_aot_object_with_options, install_match_spec_jit_hook,
    target_call_conv,
};
use dreamvm_core_word::{
    ATOM_BADARITH, ATOM_ERROR, AtomTable, FrozenAtomBase, RawWord, SMALL_MIN, TAG_CONS, TAG_TUPLE,
};
use dreamvm_test::toolchain::{OtpInstallation, output_bounded};

fn compile_erl_to_beam(dir: &Path, mod_name: &str, erl_src: &str) -> Vec<u8> {
    std::fs::create_dir_all(dir).unwrap();
    let erl_path = dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, erl_src).unwrap();
    let otp = OtpInstallation::discover().expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let mut cmd = Command::new(erlc);
    cmd.args(["-o", dir.to_str().unwrap(), erl_path.to_str().unwrap()])
        .env("ERL_CRASH_DUMP", "/dev/null");
    let out = output_bounded(&mut cmd, Duration::from_secs(20));
    assert!(
        out.status.success(),
        "erlc failed on {mod_name}.erl: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(dir.join(format!("{mod_name}.beam"))).unwrap()
}

fn eval_otp29_oracle(code_paths: &[&Path], expr: &str) -> String {
    let otp = OtpInstallation::discover().expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erl = otp.executable("erl").expect("erl executable");
    let mut cmd = Command::new(erl);
    cmd.arg("-noshell");
    for p in code_paths {
        cmd.arg("-pa").arg(p.to_str().unwrap());
    }
    let full_eval = format!("io:format(\"~s\", [erts_internal:term_to_string({expr})]), halt(0).");
    cmd.args(["-eval", &full_eval])
        .env("ERL_CRASH_DUMP", "/dev/null");
    let out = output_bounded(&mut cmd, Duration::from_secs(20));
    assert!(
        out.status.success(),
        "OTP 29 oracle failed on `{expr}`: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn register_beam(server: &mut CodeServer, atoms: &AtomTable, beam_bytes: &[u8]) -> u32 {
    let module = load_beam_module(beam_bytes, atoms).expect("load .beam module");
    let name_atom = module.name_atom;
    let _ = server.register_module(module);
    server
        .active_id_of(name_atom)
        .expect("registered module active_id")
}

/// The small-integer return value of the completed host-spawned process `pid`.
fn completed_small(cluster: &SimCluster, pid: RawWord, ctx: &str) -> i64 {
    let rec = cluster
        .completed_record(pid)
        .unwrap_or_else(|| panic!("{ctx}: process did not complete"));
    match rec.normal_return {
        Some(DetachedTerm::Immediate(w)) => w
            .as_small()
            .unwrap_or_else(|| panic!("{ctx}: expected a small integer, got {w:?}")),
        other => panic!(
            "{ctx}: expected a normal small-integer return, got {other:?} (exit {:?})",
            rec.exit_reason
        ),
    }
}

#[test]
fn slice_preemption_policy_cooperative_and_dynamic_budget_handle_otp29_parity() {
    let tmp = tempfile::tempdir().expect("tempdir");

    let peer_erl = r#"-module(s2b_coop_peer).
-export([step_hash/2]).

step_hash(I, Acc) ->
    erlang:phash2({I, Acc}, 1000000).
"#;

    let main_erl = r#"-module(s2b_coop_main).
-export([tight_loop/2, cross_mod_phash_loop/2, explicit_yield_twice/1, recv_waiter/0]).

tight_loop(0, Acc) ->
    Acc;
tight_loop(N, Acc) when is_integer(N), N > 0 ->
    tight_loop(N - 1, (Acc + N) band 16#3FFFFFFF).

cross_mod_phash_loop(0, Acc) ->
    Acc;
cross_mod_phash_loop(N, Acc) when is_integer(N), N > 0 ->
    Next = s2b_coop_peer:step_hash(N, Acc),
    cross_mod_phash_loop(N - 1, Next).

explicit_yield_twice(N) ->
    true = erlang:yield(),
    Mid = tight_loop(N, 0),
    true = erlang:yield(),
    Mid + 1.

recv_waiter() ->
    receive
        {go, K} -> tight_loop(K, 0)
    end.
"#;

    let peer_beam = compile_erl_to_beam(tmp.path(), "s2b_coop_peer", peer_erl);
    let main_beam = compile_erl_to_beam(tmp.path(), "s2b_coop_main", main_erl);

    let otp_results: Vec<i64> = eval_otp29_oracle(
        &[tmp.path()],
        "{s2b_coop_main:tight_loop(250000, 0), s2b_coop_main:cross_mod_phash_loop(2000, 0), \
          s2b_coop_main:tight_loop(100000, 0), s2b_coop_main:tight_loop(5000, 0)}",
    )
    .trim_matches(|c| c == '{' || c == '}')
    .split(',')
    .map(|n| n.parse().expect("OTP integer"))
    .collect();
    let [otp_tight, otp_phash, otp_tight_100k, otp_tight_5k] = otp_results[..] else {
        panic!("expected four OTP results, got {otp_results:?}");
    };

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    let peer_id = register_beam(&mut cs, &atoms, &peer_beam);
    let main_id = register_beam(&mut cs, &atoms, &main_beam);
    let _ = cs.global_literals();
    let cs = Arc::new(cs);

    // 1. Cooperative `JitEngine` (`preemption_enabled = false`):
    //    `tight_loop(250000, 0)` runs all 250,000 iterations in ONE native turn (`native_turns == 1`).
    let mut coop_jit =
        JitEngine::new_with_preemption(true, false).expect("cooperative host JitEngine");
    assert!(!coop_jit.preemption_enabled());
    let compiled_main = coop_jit
        .get_or_compile(&cs, main_id)
        .expect("compile s2b_coop_main");
    let _ = coop_jit
        .get_or_compile(&cs, peer_id)
        .expect("compile s2b_coop_peer");

    let (res, stats) = coop_jit
        .execute_tiered_mfa(
            &cs,
            &atoms,
            "s2b_coop_main",
            "tight_loop",
            &[RawWord::small(250_000), RawWord::small(0)],
            4096,
            1024,
        )
        .expect("coop execute_tiered_mfa");
    assert_eq!(
        stats.native_turns, 1,
        "Cooperative JIT must run 250,000 loop iterations in 1 single turn without YIELD, got {stats:?} (disasm:\n{})",
        compiled_main.disasm
    );
    assert_eq!(stats.interp_turns, 0);
    match res.expect("completed") {
        BeamExecResult::Ok { value, .. } => assert_eq!(value.as_small(), Some(otp_tight)),
        other => panic!("unexpected result: {other:?}"),
    }

    // Cross-module calls + `erlang:phash2/2` in Cooperative mode also finish in 1 turn!
    let (res_ph, stats_ph) = coop_jit
        .execute_tiered_mfa(
            &cs,
            &atoms,
            "s2b_coop_main",
            "cross_mod_phash_loop",
            &[RawWord::small(2_000), RawWord::small(0)],
            4096,
            1024,
        )
        .expect("coop cross_mod_phash_loop");
    assert_eq!(
        stats_ph.native_turns, 1,
        "Cooperative cross-module + phash2 loop must finish in 1 turn, got {stats_ph:?}"
    );
    match res_ph.expect("completed") {
        BeamExecResult::Ok { value, .. } => assert_eq!(value.as_small(), Some(otp_phash)),
        other => panic!("unexpected result: {other:?}"),
    }

    // Explicit `erlang:yield/0` in Cooperative mode MUST still yield (`native_turns == 3` for 2 yields)!
    let (res_y, stats_y) = coop_jit
        .execute_tiered_mfa(
            &cs,
            &atoms,
            "s2b_coop_main",
            "explicit_yield_twice",
            &[RawWord::small(250_000)],
            4096,
            1024,
        )
        .expect("coop explicit_yield_twice");
    assert_eq!(
        stats_y.native_turns, 3,
        "2 explicit erlang:yield/0 calls must produce 3 turns even in Cooperative mode, got {stats_y:?}"
    );
    match res_y.expect("completed") {
        BeamExecResult::Ok { value, .. } => assert_eq!(value.as_small(), Some(otp_tight + 1)),
        other => panic!("unexpected result: {other:?}"),
    }

    // `receive` wait in Cooperative `SharedJitEngine` parks cleanly in `WaitingRecv` and resumes on message!
    let coop_handle = SliceBudgetHandle::cooperative();
    assert!(coop_handle.is_cooperative());
    assert_eq!(
        coop_handle.set_reductions(NonZeroU32::new(1000).unwrap()),
        Err(CooperativePolicyImmutableError)
    );
    let shared_coop =
        SharedJitEngine::new_with_preemption(true, false).expect("cooperative SharedJitEngine");
    {
        let mut cluster =
            SimCluster::with_code_and_atoms(1, 0x52B0_C009, Arc::clone(&cs), Arc::clone(&atoms));
        let waiter = cluster.spawn_beam_mfa("s2b_coop_main", "recv_waiter", &[]);
        let turns_before_msg = shared_coop
            .run_sim_cluster_tiered_with_handle(&mut cluster, &coop_handle, 10)
            .expect("park on receive");
        assert_eq!(turns_before_msg, 1, "waiter must park in 1 turn on receive");
        assert!(cluster.dir.is_alive(waiter));

        let mut tmp_owner = RegionOwner::with_capacity(64, 0);
        let msg_word = tmp_owner
            .with_heap_mut(|h| {
                h.alloc_tuple2(RawWord::atom(atoms.intern("go")), RawWord::small(100_000))
            })
            .unwrap()
            .0;
        let detached_msg = DetachedTerm::from_owner(&mut tmp_owner, msg_word);
        assert!(
            cluster.dir.send_signal(
                waiter,
                SignalEnvelope::Message {
                    from: RawWord::pid(999, 1),
                    payload: detached_msg,
                },
            ),
            "the parked waiter must accept the message"
        );
        let turns_after_msg = shared_coop
            .run_sim_cluster_tiered_with_handle(&mut cluster, &coop_handle, 10)
            .expect("resume after message");
        assert_eq!(
            turns_after_msg, 1,
            "resumed Cooperative waiter must run 100,000 loop steps to completion in 1 turn"
        );
        assert!(!cluster.dir.is_alive(waiter));
        assert_eq!(
            completed_small(&cluster, waiter, "recv_waiter"),
            otp_tight_100k
        );
    }

    // 2. Dynamic `SliceBudgetHandle::set_reductions` on a live Preemptive `SharedJitEngine`:
    //    Pre-compile onto `cs_pre` so turn counts directly measure reduction preemption (`50` vs `2,500` vs `NonZeroU32::MAX`!).
    let mut cs_pre = CodeServer::new();
    let peer_pre_id = register_beam(&mut cs_pre, &atoms, &peer_beam);
    let main_pre_id = register_beam(&mut cs_pre, &atoms, &main_beam);
    let _ = cs_pre.global_literals();
    let cs_pre = Arc::new(cs_pre);

    let mut pre_jit = JitEngine::new(false).expect("preemptive JitEngine");
    let _ = pre_jit
        .get_or_compile_with_atoms(&cs_pre, peer_pre_id, Some(&atoms))
        .expect("precompile peer");
    let _ = pre_jit
        .get_or_compile_with_atoms(&cs_pre, main_pre_id, Some(&atoms))
        .expect("precompile main");

    let shared_pre = SharedJitEngine::new(true).expect("preemptive SharedJitEngine");
    assert!(shared_pre.preemption_enabled());

    let dyn_budget = SliceBudgetHandle::new(SlicePreemptionPolicy::Preemptive(
        NonZeroU32::new(50).unwrap(),
    ));

    // With budget = 50 reductions, `tight_loop(5000, 0)` takes ~100 turns.
    let mut cluster_50 =
        SimCluster::with_code_and_atoms(1, 0x52B0_0050, Arc::clone(&cs_pre), Arc::clone(&atoms));
    let pid_50 = cluster_50.spawn_beam_mfa(
        "s2b_coop_main",
        "tight_loop",
        &[
            DetachedTerm::immediate(RawWord::small(5_000)),
            DetachedTerm::immediate(RawWord::small(0)),
        ],
    );
    let turns_50 = shared_pre
        .run_sim_cluster_tiered_with_handle(&mut cluster_50, &dyn_budget, 500)
        .expect("run with budget=50");
    assert!(
        turns_50 >= 80,
        "expected >= 80 turns for 5,000 iterations at 50 reductions/turn, got {turns_50}"
    );
    assert_eq!(
        completed_small(&cluster_50, pid_50, "tight_loop at budget 50"),
        otp_tight_5k
    );

    // Dynamically update SAME handle to 2,500 reductions -> takes 2-4 turns!
    dyn_budget
        .set_reductions(NonZeroU32::new(2_500).unwrap())
        .expect("set_reductions(2500)");
    let mut cluster_2500 =
        SimCluster::with_code_and_atoms(1, 0x52B0_2500, Arc::clone(&cs_pre), Arc::clone(&atoms));
    let pid_2500 = cluster_2500.spawn_beam_mfa(
        "s2b_coop_main",
        "tight_loop",
        &[
            DetachedTerm::immediate(RawWord::small(5_000)),
            DetachedTerm::immediate(RawWord::small(0)),
        ],
    );
    let turns_2500 = shared_pre
        .run_sim_cluster_tiered_with_handle(&mut cluster_2500, &dyn_budget, 500)
        .expect("run with budget=2500");
    assert!(
        (2..=4).contains(&turns_2500),
        "expected 2..=4 turns for 5,000 iterations at 2,500 reductions/turn, got {turns_2500}"
    );
    assert_eq!(
        completed_small(&cluster_2500, pid_2500, "tight_loop at budget 2500"),
        otp_tight_5k
    );

    // Dynamically update SAME handle to `NonZeroU32::MAX` (`u32::MAX > i32::MAX`!) -> MUST run
    // `cross_mod_phash_loop(2000, 0)` in 1 turn without signed-i32 negative wraparound yields!
    dyn_budget
        .set_reductions(NonZeroU32::MAX)
        .expect("set_reductions(u32::MAX)");
    let mut cluster_max =
        SimCluster::with_code_and_atoms(1, 0x52B0_FFFF, Arc::clone(&cs_pre), Arc::clone(&atoms));
    let pid_max = cluster_max.spawn_beam_mfa(
        "s2b_coop_main",
        "cross_mod_phash_loop",
        &[
            DetachedTerm::immediate(RawWord::small(2_000)),
            DetachedTerm::immediate(RawWord::small(0)),
        ],
    );
    let turns_max = shared_pre
        .run_sim_cluster_tiered_with_handle(&mut cluster_max, &dyn_budget, 500)
        .expect("run with budget=u32::MAX");
    assert_eq!(
        turns_max, 1,
        "Preemptive(NonZeroU32::MAX) must use unsigned u32 reduction checks and complete in 1 turn, got {turns_max}"
    );
    assert_eq!(
        completed_small(
            &cluster_max,
            pid_max,
            "cross_mod_phash_loop at budget u32::MAX"
        ),
        otp_phash
    );
}

#[test]
fn aarch64_apple_and_linux_callconv_div_guards_bl_relocs_and_bsmatch_parity() {
    assert_eq!(
        target_call_conv(&AotTargetTriple::from_str("aarch64-apple-darwin").unwrap()),
        CallConv::AppleAarch64
    );
    assert_eq!(
        target_call_conv(&AotTargetTriple::from_str("aarch64-apple-ios").unwrap()),
        CallConv::AppleAarch64
    );
    assert_eq!(
        target_call_conv(&AotTargetTriple::from_str("aarch64-unknown-linux-gnu").unwrap()),
        CallConv::SystemV
    );
    assert_eq!(
        target_call_conv(&AotTargetTriple::from_str("x86_64-unknown-linux-gnu").unwrap()),
        CallConv::SystemV
    );
    assert_eq!(
        target_call_conv(&AotTargetTriple::from_str("x86_64-apple-darwin").unwrap()),
        CallConv::SystemV
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let erl_src = r#"-module(s2b_arm64_mod).
-export([intra_call_chain/1, div_rem_probe/2, float_accum/3, bs_unit3_tail/1, probes/0]).
-compile({no_inline, [id/1]}).

id(X) -> X.

%% The float sum is returned as its IEEE-754 bits so the comparison is exact.
probes() ->
    <<Bits:64>> = <<(float_accum(id(1000), id(0.0), id(0.1))):64/float>>,
    {Bits, bs_unit3_tail(id(<<42, 5:3>>)), bs_unit3_tail(id(<<42, 5:4>>))}.

intra_call_chain(X) when is_integer(X), X > 0 ->
    A = helper_step(X, 0),
    B = helper_step(7, A),
    leaf_mix(A, B).

helper_step(0, Acc) ->
    Acc;
helper_step(N, Acc) when is_integer(N), N > 0 ->
    helper_step(N - 1, Acc + N).

leaf_mix(P, Q) ->
    (P * 3) + Q.

div_rem_probe(A, B) ->
    {A div B, A rem B}.

float_accum(0, Acc, _Delta) ->
    Acc;
float_accum(N, Acc, Delta) when is_integer(N), N > 0, is_float(Acc), is_float(Delta) ->
    float_accum(N - 1, Acc + Delta, Delta).

bs_unit3_tail(<<Hdr:8, Tail/binary-unit:3>>) ->
    {ok, Hdr, erlang:bit_size(Tail)};
bs_unit3_tail(_) ->
    mismatch.
"#;

    let beam_bytes = compile_erl_to_beam(tmp.path(), "s2b_arm64_mod", erl_src);
    let frozen_base = Arc::new(
        FrozenAtomBase::from_beam_iff_slices([beam_bytes.as_slice()])
            .expect("FrozenAtomBase from .beam"),
    );
    let atoms = AtomTable::with_frozen_base(Arc::clone(&frozen_base));
    let mut cs = CodeServer::new();
    let mod_id = register_beam(&mut cs, &atoms, &beam_bytes);
    let _ = cs.global_literals();
    let code_mod = cs.get_by_id(mod_id).expect("CodeModule");

    for triple_str in ["aarch64-unknown-linux-gnu", "aarch64-apple-darwin"] {
        for preemp in [true, false] {
            let triple = AotTargetTriple::from_str(triple_str).unwrap();
            let jit_arm64 = JitCompiler::new_for_triple(triple.clone(), true, preemp)
                .unwrap_or_else(|e| panic!("new_for_triple({triple_str}, {preemp}) failed: {e}"));
            assert_eq!(jit_arm64.preemption_enabled(), preemp);
            let compiled_arm64 = jit_arm64
                .compile_module_with_context(code_mod, Some(&atoms), None)
                .unwrap_or_else(|e| {
                    panic!(
                        "ARM64 compile_module_with_context({triple_str}, preemp={preemp}) failed: {e}"
                    )
                });
            assert!(
                compiled_arm64.code_len() > 128,
                "{triple_str}: expected non-trivial ARM64 code buffer"
            );
            let dis = compiled_arm64.disasm.to_ascii_lowercase();
            assert!(
                dis.contains("sdiv"),
                "{triple_str}: expected ARM64 `sdiv` in VCode disassembly:\n{dis}"
            );
            assert!(
                dis.contains("bl "),
                "{triple_str}: expected intra-module ARM64 `bl` call in VCode disassembly:\n{dis}"
            );

            let aot_obj = compile_module_aot_object_with_options(
                code_mod,
                &frozen_base,
                None,
                &AotCompileOptions {
                    target_triple: Some(triple),
                    preemption_enabled: preemp,
                    ..AotCompileOptions::default()
                },
            )
            .unwrap_or_else(|e| {
                panic!("ARM64 AOT emit ({triple_str}, preemp={preemp}) failed: {e}")
            });
            assert!(!aot_obj.object_bytes.is_empty());
        }
    }

    // Host execution differential against `execute_beam_mfa` and live OTP 29 `erl` on:
    // (a) normal `div`/`rem`, (b) `div 0` -> `error:badarith`, (c) `SMALL_MIN div -1` -> `+2^60` BigInt,
    // (d) `bs_unit3_tail` (`<<42, 5:3>>` -> `{ok, 42, 3}` and `<<42, 5:4>>` -> `mismatch`).
    let mut host_jit = JitEngine::new(true).expect("host JitEngine");
    let _ = host_jit.get_or_compile(&cs, mod_id).expect("compile host");

    // (a) `intra_call_chain(19)`
    let otp_chain: i64 = eval_otp29_oracle(&[tmp.path()], "s2b_arm64_mod:intra_call_chain(19)")
        .parse()
        .unwrap();
    let (res_chain, _) = host_jit
        .execute_tiered_mfa(
            &cs,
            &atoms,
            "s2b_arm64_mod",
            "intra_call_chain",
            &[RawWord::small(19)],
            2048,
            512,
        )
        .unwrap();
    match res_chain.unwrap() {
        BeamExecResult::Ok { value, .. } => assert_eq!(value.as_small(), Some(otp_chain)),
        other => panic!("expected Ok({otp_chain}), got {other:?}"),
    }

    // (b) `div_rem_probe(17, 0)` -> `error:badarith`
    let (res_div0, _) = host_jit
        .execute_tiered_mfa(
            &cs,
            &atoms,
            "s2b_arm64_mod",
            "div_rem_probe",
            &[RawWord::small(17), RawWord::small(0)],
            2048,
            512,
        )
        .unwrap();
    match res_div0.unwrap() {
        BeamExecResult::Exception { class, reason, .. } => {
            assert_eq!(class, RawWord::atom(ATOM_ERROR));
            assert_eq!(reason, RawWord::atom(ATOM_BADARITH));
        }
        other => panic!("expected error:badarith on div by zero, got {other:?}"),
    }

    // (c) `div_rem_probe(SMALL_MIN, -1)` -> `{1152921504606846976, 0}` (`-SMALL_MIN` promoted to BigInt!)
    let otp_min_div = eval_otp29_oracle(
        &[tmp.path()],
        "s2b_arm64_mod:div_rem_probe(-(1 bsl 60), -1)",
    );
    assert_eq!(otp_min_div, "{1152921504606846976,0}");
    let interp_min_div = execute_beam_mfa(
        &cs,
        &atoms,
        "s2b_arm64_mod",
        "div_rem_probe",
        &[RawWord::small(SMALL_MIN), RawWord::small(-1)],
        2048,
        512,
    )
    .unwrap();
    let (jit_min_div, _) = host_jit
        .execute_tiered_mfa(
            &cs,
            &atoms,
            "s2b_arm64_mod",
            "div_rem_probe",
            &[RawWord::small(SMALL_MIN), RawWord::small(-1)],
            2048,
            512,
        )
        .unwrap();
    for (label, res) in [("interp", interp_min_div), ("jit", jit_min_div.unwrap())] {
        match res {
            BeamExecResult::Ok { mut actor, value } => {
                actor
                    .exec
                    .heap
                    .with_heap_mut(|h| {
                        let tail = h.object_tail(value, TAG_TUPLE).expect("2-tuple");
                        let q = to_i128_in_heap(h, tail[1]).expect("BigInt quotient");
                        let r = tail[2].as_small().expect("Small remainder");
                        assert_eq!(q, -(SMALL_MIN as i128), "{label}: SMALL_MIN div -1");
                        assert_eq!(r, 0, "{label}: SMALL_MIN rem -1");
                    })
                    .expect("result heap scope");
            }
            other => panic!("{label}: expected Ok tuple, got {other:?}"),
        }
    }

    // (d) `probes/0`: the bits of a 1,000-step float accumulator sum, and `bs_unit3_tail` on `<<42, 5:3>>`
    // (`11` bits -> tail `3` bits, divisible by 3) vs `<<42, 5:4>>` (`12` bits -> tail `4` bits).
    let otp_probes = eval_otp29_oracle(&[tmp.path()], "s2b_arm64_mod:probes()");
    assert!(
        otp_probes.ends_with(",{ok,42,3},mismatch}"),
        "unexpected OTP probes result {otp_probes}"
    );
    let interp_probes = execute_beam_mfa(&cs, &atoms, "s2b_arm64_mod", "probes", &[], 2048, 512)
        .expect("interp probes/0");
    let (jit_probes, _) = host_jit
        .execute_tiered_mfa(&cs, &atoms, "s2b_arm64_mod", "probes", &[], 2048, 512)
        .unwrap();
    for (label, res) in [("interp", interp_probes), ("jit", jit_probes.unwrap())] {
        match res {
            BeamExecResult::Ok { mut actor, value } => {
                let rendered = actor
                    .exec
                    .heap
                    .with_heap_mut(|h| format_term_for_diff(h, &atoms, value))
                    .expect("result heap scope")
                    .0;
                assert_eq!(rendered, otp_probes, "{label}: probes/0 differs from OTP");
            }
            other => panic!("{label}: expected Ok probes tuple, got {other:?}"),
        }
    }
}

fn format_term_for_diff(heap: &HeapMut<'_>, atoms: &AtomTable, w: RawWord) -> String {
    let bytes = dreamvm_core_heap::term_printer::render_term(heap, atoms, None, w, i64::MAX, None)
        .expect("render_term");
    String::from_utf8(bytes).expect("utf8 term")
}

#[test]
fn match_spec_jit_three_way_otp29_differential() {
    install_match_spec_jit_hook();

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let host = LocalProcess {
        self_pid: RawWord::pid(1, 0),
        node: atoms.intern("nonode@nohost"),
    };

    // Build a deterministic `OrderedSet` with 110 diverse rows (`90` 4-tuples -> `72 >= 64` atom-tagged + `20` 2/3-tuples).
    let table = EtsTable::with_atoms(EtsTableType::OrderedSet, 1, Arc::clone(&atoms)).unwrap();
    let mut build_owner = RegionOwner::with_capacity(65_536, 4_096);
    let mut row_snapshots: Vec<DetachedRow> = Vec::new();
    let mut erl_row_exprs: Vec<String> = Vec::new();

    build_owner
        .with_heap_mut(|h| {
            for i in 1..=90_i64 {
                let k = RawWord::small(i);
                let tag = match i % 5 {
                    0 => RawWord::atom(atoms.intern("alpha")),
                    1 => RawWord::atom(atoms.intern("beta")),
                    2 => RawWord::atom(atoms.intern("true")),
                    3 => RawWord::atom(atoms.intern("false")),
                    _ => RawWord::small(i * 10),
                };
                let erl_tag = match i % 5 {
                    0 => "alpha".to_owned(),
                    1 => "beta".to_owned(),
                    2 => "true".to_owned(),
                    3 => "false".to_owned(),
                    _ => (i * 10).to_string(),
                };
                let (metric, erl_metric) = match i {
                    1 => (h.alloc_float(0.0), "0.0".to_owned()),
                    2 => (h.alloc_float(-0.0), "-0.0".to_owned()),
                    3 => (RawWord::small(2), "2".to_owned()),
                    4 => (h.alloc_float(2.0), "2.0".to_owned()),
                    5 => (h.alloc_float(3.5), "3.5".to_owned()),
                    6 => (h.alloc_float(-1.25), "-1.25".to_owned()),
                    7 => (from_i128(h, 1_i128 << 61), "(1 bsl 61)".to_owned()),
                    8 => (alloc_binary_raw(h, &[1, 2, 3]), "<<1,2,3>>".to_owned()),
                    9 => {
                        let base = alloc_binary_raw(h, &[0b1010_0000]);
                        let sub = alloc_sub_bin_raw(h, 3, 0, base, 0, 0).unwrap();
                        (sub, "<<5:3>>".to_owned())
                    }
                    10 => {
                        let m = alloc_flatmap_pairs_raw(
                            h,
                            &[(RawWord::atom(atoms.intern("a")), RawWord::small(1))],
                        )
                        .unwrap();
                        (m, "#{a => 1}".to_owned())
                    }
                    11 => {
                        let c = h.alloc_cons(RawWord::small(9), RawWord::nil());
                        (c, "[9]".to_owned())
                    }
                    12 => (RawWord::EMPTY_TUPLE, "{}".to_owned()),
                    _ => (RawWord::small(i - 30), (i - 30).to_string()),
                };
                let nested = h.alloc_tuple2(RawWord::small(i), tag);
                let row_tup = h.alloc_tuple(&[k, tag, metric, nested]);
                table.insert_in_heap(h, row_tup).unwrap();
                row_snapshots.push(DetachedRow::from_heap_mut(h, row_tup).unwrap());
                erl_row_exprs.push(format!("{{{i},{erl_tag},{erl_metric},{{{i},{erl_tag}}}}}"));
            }

            for i in 91..=110_i64 {
                let k = RawWord::small(i);
                if i % 2 == 0 {
                    let v = RawWord::small(i % 7);
                    let w = if i % 4 == 0 { v } else { RawWord::small(99) };
                    let row_tup = h.alloc_tuple(&[k, v, w]);
                    table.insert_in_heap(h, row_tup).unwrap();
                    row_snapshots.push(DetachedRow::from_heap_mut(h, row_tup).unwrap());
                    erl_row_exprs.push(format!(
                        "{{{i},{},{}}}",
                        i % 7,
                        if i % 4 == 0 { i % 7 } else { 99 }
                    ));
                } else {
                    let row_tup = h.alloc_tuple2(k, RawWord::atom(atoms.intern("pair_only")));
                    table.insert_in_heap(h, row_tup).unwrap();
                    row_snapshots.push(DetachedRow::from_heap_mut(h, row_tup).unwrap());
                    erl_row_exprs.push(format!("{{{i},pair_only}}"));
                }
            }
        })
        .expect("row build heap scope");
    assert!(row_snapshots.len() as u64 > MATCH_SPEC_JIT_HOT_THRESHOLD);

    let tmp = tempfile::tempdir().expect("tempdir");
    let specs_erl = format!(
        r#"-module(s2b_ms_oracle).
-export([specs/0, run_all_otp/0]).

rows() ->
    [{}].

specs() ->
    [
        %% 1. Multi-clause head + SmallI61 relational guards + flat tuple projection
        {{s1_rel_tuple, [
            {{{{'$1', alpha, '$2', '_'}}, [{{'>', '$2', 0}}, {{'=<', '$1', 55}}], [{{{{hit, '$1', '$2'}}}}]}},
            {{{{'$1', beta, '$2', '_'}}, [{{'<', '$2', -10}}], ['$1']}}
        ]}},
        %% 2. Exact float equality (`=:=`) vs `-0.0` and `2.0` (`+0.0 =/= -0.0`, `2 =/= 2.0`)
        {{s2_exact_float, [
            {{{{'$1', '_', 0.0, '_'}}, [], [{{{{pos_zero, '$1'}}}}]}},
            {{{{'$1', '_', '$2', '_'}}, [{{'=:=', '$2', -0.0}}], [{{{{neg_zero, '$1'}}}}]}},
            {{{{'$1', '_', '$2', '_'}}, [{{'=:=', '$2', 2.0}}], [{{{{exact_two_f, '$1'}}}}]}}
        ]}},
        %% 3. Arithmetic float equality (`==`) (`+0.0 == -0.0` AND `2 == 2.0` AND `3.5 > 3`)
        {{s3_arith_float, [
            {{{{'$1', '_', '$2', '_'}}, [{{'is_number', '$2'}}, {{'==', '$2', 0.0}}], [{{{{zero_any, '$1'}}}}]}},
            {{{{'$1', '_', '$2', '_'}}, [{{'is_number', '$2'}}, {{'==', '$2', 2.0}}], [{{{{two_any, '$1'}}}}]}},
            {{{{'$1', '_', '$2', '_'}}, [{{'is_float', '$2'}}, {{'>', '$2', 3}}], [{{{{gt3, '$1'}}}}]}}
        ]}},
        %% 4. Repeated binding `$2` in 3-tuple head + `'$$'` (`AllBindings`)
        {{s4_repeat_bind, [
            {{{{'$1', '$2', '$2'}}, [], ['$$']}}
        ]}},
        %% 5. `is_binary` vs `is_bitstring` (`<<1,2,3>>` vs `<<5:3>>`) + `is_map` + `is_list` + `is_tuple`
        {{s5_type_preds, [
            {{{{'$1', '_', '$2', '_'}}, [{{'is_binary', '$2'}}], [{{{{bin, '$1'}}}}]}},
            {{{{'$1', '_', '$2', '_'}}, [{{'is_bitstring', '$2'}}], [{{{{bits, '$1'}}}}]}},
            {{{{'$1', '_', '$2', '_'}}, [{{'is_map', '$2'}}], [{{{{map, '$1'}}}}]}},
            {{{{'$1', '_', '$2', '_'}}, [{{'is_list', '$2'}}], [{{{{lst, '$1'}}}}]}},
            {{{{'$1', '_', '$2', '_'}}, [{{'is_tuple', '$2'}}], [{{{{tup, '$1'}}}}]}}
        ]}},
        %% 6. Boolean guards: `andalso`, `orelse`, `not` (including non-boolean `'$2'` failing `not`)
        {{s6_bool_guards, [
            {{{{'$1', '$2', '_', '_'}}, [{{'not', '$2'}}], [{{{{neg_bool, '$1'}}}}]}},
            {{{{'$1', '$2', '$3', '_'}}, [{{'andalso', {{'is_atom', '$2'}}, {{'orelse', {{'==', '$2', true}}, {{'==', '$3', 2}}}}}}], ['$1']}}
        ]}},
        %% 7. Nested tuple destructuring + element/2 projection + `'$_'` whole row
        {{s7_nested_and_elem, [
            {{{{'$1', '_', '_', {{'$1', alpha}}}} , [{{'=<', '$1', 15}}], [{{element, 2, {{element, 4, '$_'}}}}]}},
            {{{{91, '_'}}, [], ['$_']}}
        ]}},
        %% 8. `select_count` (`true` body vs non-`true` body)
        {{s8_count_true, [
            {{{{'$1', alpha, '_', '_'}}, [{{'>=', '$1', 20}}], [true]}},
            {{{{'$1', beta, '_', '_'}}, [], [false]}}
        ]}},
        %% 9. Fallback hybrid spec: map literal in body delegates matched rows via `MS_JIT_FALLBACK_INTERP`
        {{s9_hybrid_fallback, [
            {{{{'$1', alpha, '_', '_'}}, [{{'=<', '$1', 10}}], [#{{id => '$1'}}]}}
        ]}},
        {{scalar_body_projection_failure, [
            {{{{1, '$1', '_', '_'}}, [], [{{element, 1, '$1'}}]}},
            {{{{1, '_', '_', '_'}}, [], [second]}}
        ]}},
        {{tuple_body_projection_failure, [
            {{{{1, '_', '_', '$1'}}, [], [{{{{projected, {{element, 3, '$1'}}}}}}]}}
        ]}}
    ].

run_all_otp() ->
    T = ets:new(t, [ordered_set]),
    ets:insert(T, rows()),
    Out = [
        begin
            Sel = ets:select(T, Spec),
            Cnt = ets:select_count(T, Spec),
            C = ets:match_spec_compile(Spec),
            Run = ets:match_spec_run(rows(), C),
            {{Name, Sel, Cnt, Run}}
        end
        || {{Name, Spec}} <- specs()
    ],
    ets:delete(T),
    Out.
"#,
        erl_row_exprs.join(",")
    );

    let specs_beam = compile_erl_to_beam(tmp.path(), "s2b_ms_oracle", &specs_erl);
    let otp_raw = eval_otp29_oracle(&[tmp.path()], "s2b_ms_oracle:run_all_otp()");

    let mut cs = CodeServer::new();
    let _ = register_beam(&mut cs, &atoms, &specs_beam);
    let _ = cs.global_literals();

    let specs_res = execute_beam_mfa(&cs, &atoms, "s2b_ms_oracle", "specs", &[], 16_384, 2_048)
        .expect("s2b_ms_oracle:specs/0");
    let BeamExecResult::Ok {
        actor: mut spec_actor,
        value: specs_list_word,
    } = specs_res
    else {
        panic!("expected Ok from specs/0");
    };

    for arm_triple in ["aarch64-unknown-linux-gnu", "aarch64-apple-darwin"] {
        spec_actor
            .exec
            .heap
            .with_heap_mut(|h| {
                let first_pair = h.object_tail(specs_list_word, TAG_CONS).unwrap()[0];
                let spec_term = h.object_tail(first_pair, TAG_TUPLE).unwrap()[2];
                let cms = CompiledMatchSpec::compile_from_heap(h, &atoms, spec_term).unwrap();
                let ir = cms.export_jit_ir().expect("exportable IR");
                let (arm_code, arm_dis) = MatchSpecJitCompiler::compile_ir_for_triple(
                    AotTargetTriple::from_str(arm_triple).unwrap(),
                    true,
                    &ir,
                )
                .unwrap();
                assert!(!arm_code.is_empty(), "{arm_triple}: empty MatchSpec code");
                assert!(
                    arm_dis.as_deref().unwrap_or("").contains("ret"),
                    "{arm_triple}: expected ARM64 ret in MatchSpec disasm"
                );
            })
            .expect("spec heap scope");
    }

    let mut dream_all_entries = Vec::new();
    spec_actor
        .exec
        .heap
        .with_heap_mut(|h| {
            let mut cur = specs_list_word;
            let mut idx = 0usize;
            while cur.tag() == TAG_CONS {
                let cell = h.object_tail(cur, TAG_CONS).unwrap().to_vec();
                cur = cell[1];
                let tup = h.object_tail(cell[0], TAG_TUPLE).unwrap().to_vec();
                let name_w = tup[1];
                let spec_w = tup[2];
                let name_str = format_term_for_diff(h, &atoms, name_w);

                if idx == 2 {
                    let cms_lazy = CompiledMatchSpec::compile_from_heap(h, &atoms, spec_w).unwrap();
                    assert!(!cms_lazy.has_jit_accel());
                    let _ = table.select_in_heap(h, &cms_lazy, &host);
                    assert!(
                        cms_lazy.has_jit_accel(),
                        "ad-hoc MatchSpec scanning 90 >= 64 candidate rows must lazily JIT-compile"
                    );
                }
                idx += 1;

                let cms_jit = CompiledMatchSpec::compile_from_heap(h, &atoms, spec_w).unwrap();
                assert!(
                    cms_jit.ensure_jit_compiled(),
                    "{name_str}: expected eager MatchSpec JIT compilation"
                );
                assert!(cms_jit.has_jit_accel());

                let sel_jit_w = table.select_in_heap(h, &cms_jit, &host);
                let cnt_jit = table.select_count(&cms_jit, &host);

                let mut scan_jit = ScanState::new();
                let mut run_jit_items = Vec::new();
                for row in &row_snapshots {
                    if let Some(v) =
                        cms_jit.eval_row_to_heap(row, &mut scan_jit, Some(&atoms), &host, h)
                    {
                        run_jit_items.push(v);
                    }
                }
                let mut run_jit_w = RawWord::nil();
                for &it in run_jit_items.iter().rev() {
                    run_jit_w = h.alloc_cons(it, run_jit_w);
                }

                let mut scan_interp = ScanState::new();
                let mut run_interp_items = Vec::new();
                let mut cnt_interp = 0usize;
                for row in &row_snapshots {
                    if let Some(v) = cms_jit.eval_to_heap_interp_only(
                        row,
                        &mut scan_interp,
                        Some(&atoms),
                        &host,
                        h,
                    ) {
                        run_interp_items.push(v);
                    }
                    if cms_jit.matches_true_interp_only(row, &mut scan_interp, Some(&atoms), &host)
                    {
                        cnt_interp += 1;
                    }
                }
                let mut run_interp_w = RawWord::nil();
                for &it in run_interp_items.iter().rev() {
                    run_interp_w = h.alloc_cons(it, run_interp_w);
                }

                let sel_jit_s = format_term_for_diff(h, &atoms, sel_jit_w);
                let run_jit_s = format_term_for_diff(h, &atoms, run_jit_w);
                let run_interp_s = format_term_for_diff(h, &atoms, run_interp_w);

                assert_eq!(
                    cnt_jit, cnt_interp,
                    "{name_str}: MatchSpec JIT select_count != Interp select_count"
                );
                assert_eq!(
                    sel_jit_s, run_interp_s,
                    "{name_str}: MatchSpec JIT select != Interp"
                );
                assert_eq!(
                    run_jit_s, run_interp_s,
                    "{name_str}: MatchSpec JIT match_spec_run != Interp"
                );

                dream_all_entries.push(format!("{{{name_str},{sel_jit_s},{cnt_jit},{run_jit_s}}}"));
            }
        })
        .expect("spec heap scope");

    let dream_formatted = format!("[{}]", dream_all_entries.join(","));
    assert_eq!(
        dream_formatted, otp_raw,
        "3-way MatchSpec JIT / Interp / Live OTP 29.1.2 mismatch!"
    );
}
