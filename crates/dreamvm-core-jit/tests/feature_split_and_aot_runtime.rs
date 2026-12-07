#![deny(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Feature-split and `aot-runtime` verification suite.
//!
//! Runs under ALL feature configurations (`aot-runtime`, `jit`, `aot-emit`, and `--all-features`),
//! proving:
//! 1. `--no-default-features --features aot-runtime` pulls in `0` `cranelift-*`, `0` `memmap2`,
//!    and `0` `target-lexicon` normal dependencies (`jit` pulls `0` `cranelift-object`;
//!    `aot-emit` pulls `0` `memmap2` and `0` `cranelift-native`).
//! 2. `StaticNativeArtifact::from_linked_text`, `BifHelperTable`, `bind_static_aot_module`, and
//!    `AotRuntimeEngine` execute linked `.text` native entries with SHA-256 verification and
//!    fall back cleanly to the interpreter upon hot-code reload (`0` Cranelift, `0` `mmap`).

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_actor::{ActorHot, DetachedTerm};
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeServer, SandboxSurface};
use dreamvm_core_exec::SimCluster;
use dreamvm_core_exec::beam_ops::BeamExecResult;
use dreamvm_core_jit::helpers::{JIT_HELPERS, JitTurnCtx, RAW_KIND_COMPLETED, RawOutcomePair};
use dreamvm_core_jit::{
    AotRuntimeEngine, BifHelperTable, JitCompileError, SafeLoaderError, StaticNativeArtifact,
    bind_static_aot_module,
};
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_test_toolchain::output_bounded;

fn compile_erl_to_beam(dir: &Path, mod_name: &str, erl_src: &str) -> Vec<u8> {
    std::fs::create_dir_all(dir).unwrap();
    let erl_path = dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, erl_src).unwrap();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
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

#[allow(unsafe_code)]
#[inline(never)]
unsafe extern "C" fn linked_text_mul7_add3_0(
    actor_hot: *mut ActorHot,
    _ctx: *mut JitTurnCtx<'_, '_>,
) -> RawOutcomePair {
    // SAFETY: `enter_static_module` passes a valid, uniquely borrowed `ActorHot`.
    let hot = unsafe { &mut *actor_hot };
    let x0 = RawWord(hot.x[0].0).as_small().unwrap_or(0);
    let out = RawWord::small(x0 * 7 + 3);
    hot.x[0] = out;
    RawOutcomePair {
        kind: RAW_KIND_COMPLETED,
        payload: out.0,
    }
}

#[allow(unsafe_code)]
#[inline(never)]
unsafe extern "C" fn linked_text_mul7_add3_1(
    actor_hot: *mut ActorHot,
    ctx: *mut JitTurnCtx<'_, '_>,
) -> RawOutcomePair {
    core::hint::black_box(1u8);
    // SAFETY: forwards caller invariants to `linked_text_mul7_add3_0`.
    unsafe { linked_text_mul7_add3_0(actor_hot, ctx) }
}

#[allow(unsafe_code)]
#[inline(never)]
unsafe extern "C" fn linked_text_mul7_add3_2(
    actor_hot: *mut ActorHot,
    ctx: *mut JitTurnCtx<'_, '_>,
) -> RawOutcomePair {
    core::hint::black_box(0x1234u16);
    // SAFETY: forwards caller invariants to `linked_text_mul7_add3_0`.
    unsafe { linked_text_mul7_add3_0(actor_hot, ctx) }
}

#[allow(unsafe_code)]
#[inline(never)]
unsafe extern "C" fn linked_text_mul7_add3_3(
    actor_hot: *mut ActorHot,
    ctx: *mut JitTurnCtx<'_, '_>,
) -> RawOutcomePair {
    core::hint::black_box(0x1234_5678u32);
    // SAFETY: forwards caller invariants to `linked_text_mul7_add3_0`.
    unsafe { linked_text_mul7_add3_0(actor_hot, ctx) }
}

fn pick_aligned_text_entry() -> dreamvm_core_jit::JitModuleEntryFn {
    let candidates: [dreamvm_core_jit::JitModuleEntryFn; 4] = [
        linked_text_mul7_add3_0,
        linked_text_mul7_add3_1,
        linked_text_mul7_add3_2,
        linked_text_mul7_add3_3,
    ];
    candidates
        .into_iter()
        .find(|&f| ((f as usize) & 0b11) == 0)
        .unwrap_or(linked_text_mul7_add3_0)
}

#[allow(unsafe_code)]
fn wrap_demo_static_artifact(fast_slots: usize) -> StaticNativeArtifact {
    let entry_fn = pick_aligned_text_entry();
    // SAFETY: `entry_fn` is an immutable `.text` `extern "C"` function with zero traps and zero
    // stackmaps matching `JitModuleEntryFn`.
    unsafe {
        StaticNativeArtifact::from_linked_text(entry_fn, vec![0u64; fast_slots].into_boxed_slice())
            .expect("aligned static .text entry must validate")
    }
}

#[allow(unsafe_code)]
fn check_unaligned_rejection() {
    let fn_ptr: dreamvm_core_jit::JitModuleEntryFn = linked_text_mul7_add3_0;
    let unaligned_addr = (fn_ptr as usize) | 1;
    // SAFETY: testing fail-closed alignment validation before any call can ever be made;
    // `from_linked_text` inspects `(entry_fn as usize) & 0b11 != 0` and rejects without calling.
    let res = unsafe {
        StaticNativeArtifact::from_linked_text(
            core::mem::transmute::<usize, dreamvm_core_jit::JitModuleEntryFn>(unaligned_addr),
            Box::new([]),
        )
    };
    assert!(matches!(res, Err(SafeLoaderError::UnalignedStaticEntry(_))));
}

#[test]
fn aot_runtime_executes_linked_text_and_hot_reloads_without_cranelift_or_mmap() {
    // Verify BifHelperTable type export is live in `aot-runtime` builds.
    let helpers_ref: &'static BifHelperTable = &JIT_HELPERS;
    assert_ne!(helpers_ref as *const BifHelperTable as usize, 0);

    check_unaligned_rejection();

    let tmp = tempfile::tempdir().expect("tempdir");
    let v1_erl = r#"-module(aot_rt_demo).
-export([compute/1]).
compute(X) -> X * 7 + 3.
"#;
    let v2_erl = r#"-module(aot_rt_demo).
-export([compute/1]).
compute(X) -> X * 10 + 1.
"#;
    let v1_dir = tmp.path().join("v1");
    let v2_dir = tmp.path().join("v2");
    let v1_beam = compile_erl_to_beam(&v1_dir, "aot_rt_demo", v1_erl);
    let v2_beam = compile_erl_to_beam(&v2_dir, "aot_rt_demo", v2_erl);

    let atoms = AtomTable::new();
    let mut server = CodeServer::new();
    let m1 = load_beam_module(&v1_beam, &atoms).expect("load v1 .beam");
    let v1_sha = m1.raw_sha256;
    let fast_slots = m1.fast_jit_slots_len();
    let mod_atom = m1.name_atom;
    let _ = server.register_module(m1);
    let mod_id_v1 = server.active_id_of(mod_atom).expect("v1 mod_id");
    let _ = server.global_literals();

    // 1. Mismatched SHA-256 and mismatched fast-slot lengths must fail closed.
    let code_mod_v1 = server.get_by_id(mod_id_v1).unwrap();
    let mut bad_sha = v1_sha;
    bad_sha[0] ^= 0xFF;
    assert!(matches!(
        bind_static_aot_module(code_mod_v1, bad_sha, wrap_demo_static_artifact(fast_slots)),
        Err(JitCompileError::AotKeyMismatch)
    ));
    assert!(matches!(
        bind_static_aot_module(
            code_mod_v1,
            v1_sha,
            wrap_demo_static_artifact(fast_slots + 1)
        ),
        Err(JitCompileError::AotFastSlotsMismatch { .. })
    ));

    // 2. Valid SHA-256 binds and executes directly in `.text` via `AotRuntimeEngine`.
    let mut engine = AotRuntimeEngine::new();
    engine
        .register_static_aot(
            &server,
            mod_id_v1,
            v1_sha,
            wrap_demo_static_artifact(fast_slots),
        )
        .expect("register_static_aot v1");
    assert_eq!(engine.bound_module_count(), 1);

    let (res_v1, stats_v1) = engine
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "aot_rt_demo",
            "compute",
            &[RawWord::small(6)],
            512,
            256,
        )
        .expect("execute v1 via AotRuntimeEngine");
    assert_eq!(stats_v1.native_turns, 1);
    assert_eq!(stats_v1.interp_turns, 0);
    match res_v1.expect("v1 result") {
        BeamExecResult::Ok { value, .. } => assert_eq!(value.as_small(), Some(45)),
        other => panic!("expected Ok(45), got {other:?}"),
    }

    // 3. Hot-reloading `v2` replaces the active module in `CodeServer` and runs in interpreter.
    let m2 = load_beam_module(&v2_beam, &atoms).expect("load v2 .beam");
    let _ = server.register_module(m2);
    let _ = server.global_literals();
    let (res_v2, stats_v2) = engine
        .execute_beam_mfa_with_stats(
            &server,
            &atoms,
            "aot_rt_demo",
            "compute",
            &[RawWord::small(6)],
            512,
            256,
        )
        .expect("execute hot-reloaded v2 via AotRuntimeEngine");
    assert_eq!(stats_v2.native_turns, 0);
    assert!(stats_v2.interp_turns >= 1);
    match res_v2.expect("v2 result") {
        BeamExecResult::Ok { value, .. } => assert_eq!(value.as_small(), Some(61)),
        other => panic!("expected Ok(61), got {other:?}"),
    }
}

fn run_cargo_tree(features: &str) -> String {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = output_bounded(
        Command::new(env!("CARGO")).current_dir(manifest_dir).args([
            "tree",
            "-p",
            "dreamvm-core-jit",
            "--no-default-features",
            "--features",
            features,
            "-e",
            "normal",
        ]),
        Duration::from_secs(40),
    );
    assert!(
        out.status.success(),
        "`cargo tree --features {features}` failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf-8 cargo tree output")
}

#[test]
fn three_feature_split_dependency_graphs_are_strictly_isolated() {
    // 1. `aot-runtime`: zero Cranelift, zero memmap2, zero target-lexicon.
    let aot_rt_tree = run_cargo_tree("aot-runtime");
    assert!(
        !aot_rt_tree.contains("cranelift"),
        "`aot-runtime` must pull 0 `cranelift-*` crates, got:\n{aot_rt_tree}"
    );
    assert!(
        !aot_rt_tree.contains("memmap2"),
        "`aot-runtime` must pull 0 `memmap2`, got:\n{aot_rt_tree}"
    );
    assert!(
        !aot_rt_tree.contains("target-lexicon"),
        "`aot-runtime` must pull 0 `target-lexicon`, got:\n{aot_rt_tree}"
    );

    // 2. `jit`: has `cranelift-codegen` + `memmap2`, zero `cranelift-object`.
    let jit_tree = run_cargo_tree("jit");
    assert!(jit_tree.contains("cranelift-codegen"));
    assert!(jit_tree.contains("memmap2"));
    assert!(
        !jit_tree.contains("cranelift-object"),
        "`jit` without `aot-emit` must pull 0 `cranelift-object`, got:\n{jit_tree}"
    );

    // 3. `aot-emit`: has `cranelift-object` + `target-lexicon`, zero `memmap2` / `cranelift-native`.
    let aot_emit_tree = run_cargo_tree("aot-emit");
    assert!(aot_emit_tree.contains("cranelift-object"));
    assert!(aot_emit_tree.contains("target-lexicon"));
    assert!(
        !aot_emit_tree.contains("memmap2"),
        "`aot-emit` without `jit` must pull 0 `memmap2`, got:\n{aot_emit_tree}"
    );
    assert!(
        !aot_emit_tree.contains("cranelift-native"),
        "`aot-emit` without `jit` must pull 0 `cranelift-native`, got:\n{aot_emit_tree}"
    );
}

/// Copies of a module share its artifact, so the engine must watch the modules themselves.
#[test]
fn the_aot_engine_drops_code_of_dead_modules() {
    let name = dreamvm_core_word::ATOM_OK;
    let mut engine = AotRuntimeEngine::new();
    for _ in 0..200 {
        let mut module = dreamvm_core_code::CodeModule::new(
            name,
            &[dreamvm_core_code::Insn::ret(0)],
            [],
            &[],
            0,
        );
        module.raw_sha256 = [1; 32];
        let (key, fast_slots) = (module.raw_sha256, module.fast_jit_slots_len());
        let mut bind = |module| {
            let mut server = CodeServer::new();
            let module = server.register_module(module);
            let id = server.active_id_of(name).expect("registered");
            let artifact = wrap_demo_static_artifact(fast_slots);
            let bound = engine.register_static_aot(&server, id, key, artifact);
            (module, bound.expect("bind"))
        };
        let (original, bound) = bind(module);
        let (_copy, shared) = bind(original.clone_with_fresh_ics());
        assert!(std::sync::Arc::ptr_eq(&bound, &shared));
    }
    // The 256th of the 400 instances swept the dead ones out.
    assert!(engine.bound_module_count() < 256);
}

#[test]
fn the_aot_runner_interprets_code_linked_for_a_higher_surface() {
    const FAST_SLOTS: usize = 1;
    fn trusted() -> StaticNativeArtifact {
        wrap_demo_static_artifact(FAST_SLOTS)
    }
    fn pure() -> StaticNativeArtifact {
        trusted().with_sandbox_surface(SandboxSurface::PureScript)
    }
    let name = dreamvm_core_word::ATOM_OK;
    let key = [1; 32];
    // `ok:ok(X)` returns X, and the linked code returns X * 7 + 3.
    let run = |server: &CodeServer, make: fn() -> StaticNativeArtifact| {
        let by_hash = Arc::new(HashMap::from([(key, make)]));
        let mut runner = AotRuntimeEngine::custom_beam_runner(by_hash, 1_000);
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut sim = SimCluster::with_code_and_atoms(1, 7, Arc::new(server.clone()), atoms);
        let six = DetachedTerm::Immediate(RawWord::small(6));
        let pid = sim.spawn_beam_mfa("ok", "ok", &[six]);
        sim.run_until_quiescent_with(1_000, 100, Some(&mut *runner));
        match &sim.completed_record(pid).expect("completed").normal_return {
            Some(DetachedTerm::Immediate(value)) => value.as_small().expect("a small"),
            other => panic!("{other:?}"),
        }
    };
    let insns = [dreamvm_core_code::Insn::ret(0)];
    let mut module = dreamvm_core_code::CodeModule::new(name, &insns, [], &[], 0);
    module.raw_sha256 = key;
    module.exports.insert((name, 1), 0);
    assert_eq!(module.fast_jit_slots_len(), FAST_SLOTS);
    let mut server = CodeServer::new();
    server.register_module(module);
    assert_eq!(run(&server, trusted), 45);

    let previous_view = server.clone();
    server.set_sandbox_surface_mut(SandboxSurface::PureScript);
    // The previous view still has the trusted code bound.
    assert!(
        previous_view
            .get_active(name)
            .unwrap()
            .jit_keepalive_ref()
            .is_some()
    );
    assert_eq!(run(&previous_view, trusted), 6);
    // The detached module does not bind it again.
    assert_eq!(run(&server, trusted), 6);
    assert!(
        server
            .get_active(name)
            .unwrap()
            .jit_keepalive_ref()
            .is_none()
    );
    assert_eq!(run(&server, pure), 45);
}
