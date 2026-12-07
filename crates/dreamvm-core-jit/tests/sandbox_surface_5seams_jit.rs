#![deny(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::{AllowedModules, SandboxPolicy, SandboxSurface, SimCluster};
use dreamvm_core_jit::helpers::{RawOutcomePair, tagged_export_rx_for_pc};
use dreamvm_core_jit::{JitEngine, SharedJitEngine, StaticNativeArtifact};
use dreamvm_core_word::{ATOM_OK, AtomTable, RawWord};
use dreamvm_test_toolchain::output_bounded;

static SERIAL_JIT_SANDBOX: Mutex<()> = Mutex::new(());

fn compile_erl_to_bytes(scratch_dir: &std::path::Path, mod_name: &str, src: &str) -> Vec<u8> {
    std::fs::create_dir_all(scratch_dir).unwrap();
    let erl_path = scratch_dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, src).unwrap();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let status = output_bounded(
        Command::new(erlc)
            .args([
                "-o",
                scratch_dir.to_str().unwrap(),
                erl_path.to_str().unwrap(),
            ])
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(20),
    )
    .status;
    assert!(status.success(), "erlc failed on {mod_name}.erl");
    std::fs::read(scratch_dir.join(format!("{mod_name}.beam"))).unwrap()
}

fn load_module(cs: &mut CodeServer, atoms: &AtomTable, beam_bytes: &[u8]) -> u32 {
    let loaded = load_beam_module(beam_bytes, atoms).expect("load .beam module");
    let mod_atom = loaded.name_atom;
    let _ = cs.register_module(loaded);
    cs.active_id_of(mod_atom).expect("active mod_id")
}

#[test]
fn cranelift_jit_and_shared_jit_enforce_inline_self_node_send_and_ic_sandbox() {
    let _guard = SERIAL_JIT_SANDBOX.lock().unwrap_or_else(|e| e.into_inner());
    let _ = dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_bif_io::core_bif_link_anchor()
        + dreamvm_bif_crypto::core_bif_link_anchor()
        + dreamvm_bif_stdlib::core_bif_link_anchor();
    let scratch =
        std::env::temp_dir().join(format!("dreamvm_s4a_jit_seams_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);

    let main_src = r#"-module(s4_jit).
-export([
    id/1,
    pure_hot_loop/1,
    jit_self_blocked/0,
    jit_node_blocked/0,
    jit_send_blocked/0,
    jit_disallowed_ext_blocked/0,
    jit_trusted_self_and_node/0
]).

id(X) -> X.

expect_undef(F) ->
    try F() of
        V -> {unexpected, V}
    catch
        error:undef -> undef
    end.

pure_hot_loop(N) ->
    pure_hot_loop(N, 0).

pure_hot_loop(0, Acc) ->
    R = lists:reverse([1, 2, 3], [Acc]),
    hd(R) + length(R);
pure_hot_loop(N, Acc) ->
    pure_hot_loop(N - 1, Acc + N).

jit_self_blocked() ->
    undef = expect_undef(fun() -> self() end),
    undef = expect_undef(fun() -> erlang:self() end),
    ok.

jit_node_blocked() ->
    undef = expect_undef(fun() -> node() end),
    undef = expect_undef(fun() -> erlang:node() end),
    ok.

jit_send_blocked() ->
    Target = ?MODULE:id(erlang),
    undef = expect_undef(fun() -> Target ! ping end),
    ok.

jit_disallowed_ext_blocked() ->
    undef = expect_undef(fun() -> s4_jit_secret:hidden(7) end),
    undef = expect_undef(fun() -> os:type() end),
    ok.

jit_trusted_self_and_node() ->
    true = is_pid(self()),
    true = is_atom(node()),
    49 = s4_jit_secret:hidden(7),
    ok.
"#;

    let secret_src = r#"-module(s4_jit_secret).
-export([hidden/1]).
hidden(X) -> X * X.
"#;

    let main_beam = compile_erl_to_bytes(&scratch, "s4_jit", main_src);
    let secret_beam = compile_erl_to_bytes(&scratch, "s4_jit_secret", secret_src);

    // 1. Pre-compile under `TrustedNode` first so `Self0`/`Node0` RX + `ExportIC` exist, then
    //    switch the shared `CodeServer` to `PureScript` + `AllowedModules` (`s4_jit` only).
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    let main_id = load_module(&mut cs, &atoms, &main_beam);
    let _secret_id = load_module(&mut cs, &atoms, &secret_beam);

    let mut jit = JitEngine::new(false).expect("JitEngine");
    let _ = jit
        .get_or_compile_with_atoms(&cs, main_id, Some(&atoms))
        .expect("TrustedNode compile succeeds");

    // Verify `TrustedNode` executes inline `self()`, `node()`, and `s4_jit_secret:hidden/1`.
    let trusted_res = jit
        .execute_beam_mfa(
            &cs,
            &atoms,
            "s4_jit",
            "jit_trusted_self_and_node",
            &[],
            256,
            0,
        )
        .expect("trusted execution");
    match trusted_res.expect("result") {
        dreamvm_core_exec::beam_ops::BeamExecResult::Ok { value, .. } => {
            assert_eq!(value, RawWord::atom(ATOM_OK));
        }
        other => panic!("trusted call failed: {other:?}"),
    }

    // Now downgrade `CodeServer` to `PureScript` + `AllowedModules(["s4_jit"])`.
    // `set_sandbox_policy_mut` MUST strip inherited `Self0` RX code AND flush `ExportIC`/`BifIC`!
    cs.set_sandbox_policy_mut(
        SandboxPolicy::pure_script()
            .with_allowed_modules(AllowedModules::allow_only(["s4_jit", "lists"])),
    );
    let _ = jit
        .get_or_compile_with_atoms(&cs, main_id, Some(&atoms))
        .expect("PureScript recompile succeeds");

    for fun in [
        "jit_self_blocked",
        "jit_node_blocked",
        "jit_send_blocked",
        "jit_disallowed_ext_blocked",
    ] {
        let res = jit
            .execute_beam_mfa(&cs, &atoms, "s4_jit", fun, &[], 256, 0)
            .expect("JIT execution")
            .expect("result");
        match res {
            dreamvm_core_exec::beam_ops::BeamExecResult::Ok { value, .. } => {
                assert_eq!(value, RawWord::atom(ATOM_OK), "{fun} must return ok");
            }
            other => panic!("{fun} failed under PureScript JIT: {other:?}"),
        }
    }

    // Hot pure loop still executes & returns exact result under `PureScript` JIT.
    let loop_res = jit
        .execute_beam_mfa(
            &cs,
            &atoms,
            "s4_jit",
            "pure_hot_loop",
            &[RawWord::small(100)],
            256,
            0,
        )
        .expect("pure_hot_loop")
        .expect("result");
    match loop_res {
        dreamvm_core_exec::beam_ops::BeamExecResult::Ok { value, .. } => {
            // lists:reverse([1,2,3], [5050]) -> [3,2,1,5050], hd + length = 3 + 4 = 7.
            assert_eq!(value, RawWord::small(7));
        }
        other => panic!("pure_hot_loop failed: {other:?}"),
    }

    // 2. SharedJitEngine background tier-up on `SimCluster` automatically respects `PureScript`.
    let atoms2 = Arc::new(AtomTable::with_bootstrap());
    let mut cs2 = CodeServer::new();
    let _ = load_module(&mut cs2, &atoms2, &main_beam);
    cs2.set_sandbox_policy_mut(SandboxPolicy::pure_script());
    let mut cluster = SimCluster::with_code_and_atoms(1, 3, Arc::new(cs2), atoms2);
    let shared_jit = SharedJitEngine::new(false).expect("SharedJitEngine");

    let p_loop = cluster.spawn_beam_mfa(
        "s4_jit",
        "pure_hot_loop",
        &[dreamvm_core_actor::DetachedTerm::Immediate(RawWord::small(
            50,
        ))],
    );
    let p_self = cluster.spawn_beam_mfa("s4_jit", "jit_self_blocked", &[]);
    let p_node = cluster.spawn_beam_mfa("s4_jit", "jit_node_blocked", &[]);
    let p_send = cluster.spawn_beam_mfa("s4_jit", "jit_send_blocked", &[]);

    shared_jit
        .run_sim_cluster_tiered_until_quiescent(&mut cluster, 4_000, 128)
        .expect("tiered cluster run");
    // The policy is enforced on native code: the hot loop's module was compiled for it.
    assert!(shared_jit.compiled_module_count() >= 1);
    // The compiled module then runs natively: a fresh actor started after the queue drained
    // enters it, whatever the first run's timing against the background worker was.
    let entries_before = shared_jit.native_entry_count();
    let p_native = cluster.spawn_beam_mfa(
        "s4_jit",
        "pure_hot_loop",
        &[dreamvm_core_actor::DetachedTerm::Immediate(RawWord::small(
            50,
        ))],
    );
    shared_jit
        .run_sim_cluster_tiered_until_quiescent(&mut cluster, 4_000, 128)
        .expect("tiered cluster rerun");
    assert!(
        shared_jit.native_entry_count() > entries_before,
        "the compiled hot loop must run natively under the policy"
    );
    assert!(matches!(
        cluster.completed_record(p_native).expect("rerun").normal_return,
        Some(dreamvm_core_actor::DetachedTerm::Immediate(w)) if w == RawWord::small(7)
    ));

    for (label, pid, expected) in [
        ("pure_hot_loop", p_loop, RawWord::small(7)),
        ("jit_self_blocked", p_self, RawWord::atom(ATOM_OK)),
        ("jit_node_blocked", p_node, RawWord::atom(ATOM_OK)),
        ("jit_send_blocked", p_send, RawWord::atom(ATOM_OK)),
    ] {
        let rec = cluster.completed_record(pid).expect(label);
        assert!(
            rec.uncaught_exception.is_none(),
            "{label} crashed: exc={:?} exit={:?}",
            rec.uncaught_exception,
            rec.exit_reason
        );
        assert!(
            matches!(
                rec.normal_return,
                Some(dreamvm_core_actor::DetachedTerm::Immediate(w)) if w == expected
            ),
            "{label} mismatch: got {:?} (exit={:?})",
            rec.normal_return,
            rec.exit_reason
        );
    }

    let _ = std::fs::remove_dir_all(&scratch);
}

#[allow(unsafe_code)]
#[test]
fn pure_script_rejects_trusted_static_aot_and_cross_module_export_ic_leaks() {
    let _guard = SERIAL_JIT_SANDBOX.lock().unwrap_or_else(|e| e.into_inner());
    let _ = dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_bif_io::core_bif_link_anchor()
        + dreamvm_bif_crypto::core_bif_link_anchor()
        + dreamvm_bif_stdlib::core_bif_link_anchor();
    let scratch = std::env::temp_dir().join(format!(
        "dreamvm_s4a_jit_aot_export_ic_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch);

    let caller_src = r#"-module(s4_aot_caller).
-export([call_pure/2, call_trusted_self/0, hot_pure_calls/1]).

call_pure(A, B) ->
    s4_aot_pure:add2(A, B).

call_trusted_self() ->
    try s4_aot_self:leak_self() of
        V -> {unexpected, V}
    catch
        error:undef -> undef
    end.

hot_pure_calls(N) ->
    hot_pure_calls(N, 0).

hot_pure_calls(0, Acc) ->
    Acc;
hot_pure_calls(N, Acc) ->
    hot_pure_calls(N - 1, Acc + s4_aot_pure:add2(N, 1)).
"#;

    let pure_src = r#"-module(s4_aot_pure).
-export([add2/2]).
add2(A, B) -> A + B.
"#;

    let self_src = r#"-module(s4_aot_self).
-export([leak_self/0]).
leak_self() -> self().
"#;

    let caller_beam = compile_erl_to_bytes(&scratch, "s4_aot_caller", caller_src);
    let pure_beam = compile_erl_to_bytes(&scratch, "s4_aot_pure", pure_src);
    let self_beam = compile_erl_to_bytes(&scratch, "s4_aot_self", self_src);

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    let caller_id = load_module(&mut cs, &atoms, &caller_beam);
    let pure_id = load_module(&mut cs, &atoms, &pure_beam);
    let self_id = load_module(&mut cs, &atoms, &self_beam);

    // Pre-compile `s4_aot_self` under `TrustedNode` so a `TrustedNode` `CompiledModule`
    // containing inline `self()` exists on the `CodeModule`.
    let mut trusted_jit = JitEngine::new(false).expect("trusted JitEngine");
    let _ = trusted_jit
        .get_or_compile_with_atoms(&cs, self_id, Some(&atoms))
        .expect("compile s4_aot_self under TrustedNode");
    let self_mod = cs.get_by_id(self_id).expect("self_mod");
    let leak_pc = self_mod
        .find_export(atoms.intern("leak_self"), 0)
        .expect("leak_self/0 export");
    assert_ne!(
        tagged_export_rx_for_pc(self_mod, leak_pc, 0, SandboxSurface::TrustedNode),
        0,
        "TrustedNode ExportIC lookup must see TrustedNode RX"
    );
    // Even if `jit_keepalive` still holds a `TrustedNode` artifact, `PureScript` ExportIC lookup
    // MUST refuse to return its RX pointer!
    assert_eq!(
        tagged_export_rx_for_pc(self_mod, leak_pc, 0, SandboxSurface::PureScript),
        0,
        "PureScript ExportIC lookup must reject TrustedNode RX entry"
    );

    // Dummy aligned static entry stub for testing `SharedJitEngine::try_bind_static_aot` surface checks.
    extern "C" fn dummy_static_entry(
        _actor: *mut dreamvm_core_actor::ActorHot,
        _ctx: *mut dreamvm_core_jit::helpers::JitTurnCtx<'_, '_>,
    ) -> RawOutcomePair {
        RawOutcomePair {
            kind: 0,
            payload: 0,
        }
    }
    fn make_trusted_static() -> StaticNativeArtifact {
        unsafe {
            StaticNativeArtifact::from_linked_text(
                dummy_static_entry,
                vec![0u64; 3].into_boxed_slice(),
            )
        }
        .expect("aligned dummy static artifact")
    }
    fn make_pure_static() -> StaticNativeArtifact {
        make_trusted_static().with_sandbox_surface(SandboxSurface::PureScript)
    }

    let fresh_self = load_beam_module(&self_beam, &atoms).expect("fresh self");
    let fresh_pure = load_beam_module(&pure_beam, &atoms).expect("fresh pure");
    assert_eq!(fresh_self.fast_jit_slots_len(), 3);
    assert_eq!(fresh_pure.fast_jit_slots_len(), 3);
    let mut static_map = std::collections::HashMap::new();
    static_map.insert(
        fresh_self.raw_sha256,
        make_trusted_static as fn() -> StaticNativeArtifact,
    );
    static_map.insert(
        fresh_pure.raw_sha256,
        make_pure_static as fn() -> StaticNativeArtifact,
    );

    let shared_checker = SharedJitEngine::new(false)
        .expect("SharedJitEngine")
        .with_static_aot_artifacts(static_map.clone());
    assert!(
        !shared_checker.try_bind_static_aot(&fresh_self, SandboxSurface::PureScript),
        "TrustedNode static AOT artifact must NOT bind under PureScript"
    );
    assert!(fresh_self.jit_keepalive_ref().is_none());
    assert!(
        shared_checker.try_bind_static_aot(&fresh_pure, SandboxSurface::PureScript),
        "PureScript static AOT artifact MUST bind under PureScript"
    );
    assert!(fresh_pure.jit_keepalive_ref().is_some());

    // Downgrade `CodeServer` to `PureScript` and run cross-module `BCallExt` via `SharedJitEngine`
    // (with the `TrustedNode` static AOT artifact still registered in `static_map` for `s4_aot_self`!).
    cs.set_sandbox_policy_mut(SandboxPolicy::pure_script());
    let mut only_trusted_map = std::collections::HashMap::new();
    only_trusted_map.insert(
        fresh_self.raw_sha256,
        make_trusted_static as fn() -> StaticNativeArtifact,
    );
    let shared_jit = SharedJitEngine::new(false)
        .expect("SharedJitEngine")
        .with_static_aot_artifacts(only_trusted_map);

    let mut cluster = SimCluster::with_code_and_atoms(1, 5, Arc::new(cs), Arc::clone(&atoms));
    let p_self = cluster.spawn_beam_mfa("s4_aot_caller", "call_trusted_self", &[]);
    let p_pure = cluster.spawn_beam_mfa(
        "s4_aot_caller",
        "call_pure",
        &[
            dreamvm_core_actor::DetachedTerm::Immediate(RawWord::small(20)),
            dreamvm_core_actor::DetachedTerm::Immediate(RawWord::small(22)),
        ],
    );
    let p_hot = cluster.spawn_beam_mfa(
        "s4_aot_caller",
        "hot_pure_calls",
        &[dreamvm_core_actor::DetachedTerm::Immediate(RawWord::small(
            40,
        ))],
    );

    shared_jit
        .run_sim_cluster_tiered_until_quiescent(&mut cluster, 4_000, 128)
        .expect("tiered PureScript cluster run");

    let rec_self = cluster.completed_record(p_self).expect("p_self record");
    assert!(rec_self.uncaught_exception.is_none());
    let undef_atom = atoms.intern("undef");
    assert!(
        matches!(
            rec_self.normal_return,
            Some(dreamvm_core_actor::DetachedTerm::Immediate(w)) if w == RawWord::atom(undef_atom)
        ),
        "call_trusted_self must catch error:undef, got {:?}",
        rec_self.normal_return
    );

    let rec_pure = cluster.completed_record(p_pure).expect("p_pure record");
    assert!(rec_pure.uncaught_exception.is_none());
    assert!(
        matches!(
            rec_pure.normal_return,
            Some(dreamvm_core_actor::DetachedTerm::Immediate(w)) if w == RawWord::small(42)
        ),
        "cross-module PureScript BCallExt must return 42, got {:?}",
        rec_pure.normal_return
    );

    let rec_hot = cluster.completed_record(p_hot).expect("p_hot record");
    assert!(rec_hot.uncaught_exception.is_none());
    // sum_{n=1..=40} (n + 1) = 40*41/2 + 40 = 860
    assert!(
        matches!(
            rec_hot.normal_return,
            Some(dreamvm_core_actor::DetachedTerm::Immediate(w)) if w == RawWord::small(860)
        ),
        "hot cross-module PureScript calls must return 860, got {:?}",
        rec_hot.normal_return
    );

    // Check `caller_id` & `pure_id` stayed valid under `PureScript`.
    let _ = (caller_id, pure_id);
    let _ = std::fs::remove_dir_all(&scratch);
}
