#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! End-to-end verification of `compile_module_aot_object` (`cranelift-object` Tier-1 `.text` AOT),
//! `StaticNativeArtifact` (`< 250` LOC `safe_loader.rs`), and open-world OTP hot-code reload
//! (`v1` pre-linked `.text` AOT -> `v2` runtime `load_beam_module`) differentially against live `erl`.

use std::ffi::CString;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeServer, FAULT_BAD_INSN};
use dreamvm_core_exec::beam_ops::BeamExecResult;
use dreamvm_core_jit::aot_object_format::{
    BinaryFormat, File, Object, ObjectSection, ObjectSymbol, SymbolScope,
};
use dreamvm_core_jit::{
    AotModuleMeta, JitCompileError, JitEngine, JitModuleEntryFn, StaticNativeArtifact,
    bind_static_aot_module, compile_module_aot_object,
};
use dreamvm_core_word::{AtomTable, FrozenAtomBase, RawWord};
use dreamvm_test_toolchain::output_bounded;

static SERIAL_LOCK: Mutex<()> = Mutex::new(());

fn compile_erl_to_beam(dir: &Path, mod_name: &str, erl_src: &str) -> Vec<u8> {
    std::fs::create_dir_all(dir).unwrap();
    let erl_path = dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, erl_src).unwrap();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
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

fn eval_otp_oracle(code_paths: &[&Path], expr: &str) -> i64 {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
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
    cmd.args(["-eval", &full_eval])
        .env("ERL_CRASH_DUMP", "/dev/null");
    let out = output_bounded(&mut cmd, Duration::from_secs(20));
    assert!(
        out.status.success(),
        "OTP oracle failed on `{expr}`: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse::<i64>()
        .expect("expected integer result from OTP oracle")
}

fn unwrap_small_ok(res: Option<BeamExecResult>, ctx: &str) -> i64 {
    match res.unwrap_or_else(|| panic!("{ctx}: missing export")) {
        BeamExecResult::Ok { value, .. } => value
            .as_small()
            .unwrap_or_else(|| panic!("{ctx}: expected Small integer, got {value:?}")),
        other => panic!("{ctx}: expected Ok(Small), got {other:?}"),
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn entry_only_artifact_from_addr(addr: u64) -> StaticNativeArtifact {
    // SAFETY: `addr` was obtained from a validated linked `.text` `StaticNativeArtifact`.
    unsafe {
        StaticNativeArtifact::from_linked_text(
            core::mem::transmute::<usize, JitModuleEntryFn>(addr as usize),
            Box::new([]),
        )
        .unwrap()
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn link_and_load_aot_artifacts(
    scratch: &Path,
    objects: &[(&str, &[u8], &AotModuleMeta)],
) -> Vec<StaticNativeArtifact> {
    let mut obj_paths = Vec::with_capacity(objects.len());
    for (stem, bytes, _) in objects {
        let p = scratch.join(format!("{stem}.o"));
        std::fs::write(&p, bytes).expect("write .o file");
        obj_paths.push(p);
    }
    let so_path = scratch.join("libdreamvm_aot_test.so");
    let mut cc = Command::new("cc");
    cc.arg("-shared").arg("-o").arg(&so_path);
    for p in &obj_paths {
        cc.arg(p);
    }
    let out = output_bounded(&mut cc, Duration::from_secs(30));
    assert!(
        out.status.success(),
        "linking AOT .o files with `cc -shared` failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let c_so = CString::new(so_path.to_str().unwrap()).unwrap();
    // SAFETY: `libdreamvm_aot_test.so` was freshly linked above from Cranelift `ObjectModule`
    // `.o` outputs; we intentionally keep the library mapped (`no dlclose`) for `'static`
    // test duration so `StaticNativeArtifact` pointers remain valid RX `.text` addresses.
    let handle = unsafe { libc::dlopen(c_so.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    assert!(
        !handle.is_null(),
        "dlopen failed on linked AOT shared object"
    );

    let mut artifacts = Vec::with_capacity(objects.len());
    for (_, _, meta) in objects {
        let c_entry = CString::new(meta.entry_symbol.as_str()).unwrap();
        // SAFETY: `meta.entry_symbol` is the exported `CallConv::SystemV` `JitModuleEntryFn`
        // symbol emitted by `compile_module_aot_object` with 16-byte alignment.
        let entry_fn: JitModuleEntryFn = unsafe {
            let sym = libc::dlsym(handle, c_entry.as_ptr());
            assert!(
                !sym.is_null(),
                "missing exported entry symbol {}",
                meta.entry_symbol
            );
            core::mem::transmute(sym)
        };
        let mut fast_addrs = Vec::with_capacity(meta.func_fast_symbols.len());
        for sym_opt in &meta.func_fast_symbols {
            if let Some(sym_name) = sym_opt {
                let c_fast = CString::new(sym_name.as_str()).unwrap();
                // SAFETY: `sym_name` is an exported `CallConv::Tail` fast entry symbol.
                let fast_ptr = unsafe { libc::dlsym(handle, c_fast.as_ptr()) };
                assert!(
                    !fast_ptr.is_null(),
                    "missing exported fast symbol {sym_name}"
                );
                fast_addrs.push(fast_ptr as usize as u64);
            } else {
                fast_addrs.push(0);
            }
        }
        // SAFETY: `entry_fn` and `fast_addrs` come directly from the linked `.text` section of
        // `compile_module_aot_object` for this exact `.beam` SHA-256 and `FrozenAtomBase`.
        let art = unsafe {
            StaticNativeArtifact::from_linked_text(entry_fn, fast_addrs.into_boxed_slice())
                .expect("16-byte aligned static .text AOT entries")
        };
        artifacts.push(art);
    }
    artifacts
}

#[test]
fn tier1_aot_object_layout_compound_literals_closures_and_hot_reload_parity() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch_dir = tempfile::tempdir().expect("tempdir");
    let scratch = scratch_dir.path();
    let v1_dir = scratch.join("v1");
    let v2_dir = scratch.join("v2");

    // `aot_target` (v1): exercises compound literals (nested tuple, list, FlatMap, binary, float
    // in `SPACE_LITERAL`), recursive `fast_F_k` calls, and `MakeFun3` / `CallFun` closures!
    let target_v1_erl = r#"-module(aot_target).
-export([compute/1, make_adder/1, eval_fun/2]).

compute(N) ->
    TupleLit = {header_v1, [10, 20, 30], <<"ABCD">>},
    MapLit = #{alpha => 7, beta => 13, scale => 3},
    FloatLit = 2.5,
    {header_v1, [A, B, C], <<B0:8, B1:8, B2:8, B3:8>>} = TupleLit,
    #{alpha := Alpha, beta := Beta, scale := Scale} = MapLit,
    RecSum = sum_down(N, 0),
    Fun = make_adder(Alpha + Beta),
    Closed = Fun(Scale * N),
    FloatScaled = trunc(FloatLit * 4.0),
    A + B + C + B0 + B1 + B2 + B3 + RecSum + Closed + FloatScaled.

sum_down(0, Acc) -> Acc;
sum_down(K, Acc) -> sum_down(K - 1, Acc + K).

make_adder(Base) ->
    fun(X) -> Base + X + 100 end.

eval_fun(F, X) ->
    F(X).
"#;

    // `aot_caller`: compiled to `.o` too! Exercises cross-module `ExportIC` calls (`aot_caller -> aot_target`)
    // and proves open-world hot-reload invalidates `aot_caller`'s armed `.text` `ExportIC`!
    let caller_erl = r#"-module(aot_caller).
-export([drive/1, captured_across_reload/2]).

drive(N) ->
    First = aot_target:compute(N),
    Second = aot_target:compute(N + 1),
    F = aot_target:make_adder(N),
    Third = aot_target:eval_fun(F, 5),
    First + Second + Third.

%% Not driven by this test; a second function gives `aot_caller` more than one fast symbol.
captured_across_reload(FunBefore, X) ->
    FromOldFun = FunBefore(X),
    FromNewExport = aot_target:compute(X),
    FromOldFun * 100000 + FromNewExport.
"#;

    // `aot_target` (v2): hot-reload replacement loaded at runtime via `load_beam_module` (NOT AOT!).
    let target_v2_erl = r#"-module(aot_target).
-export([compute/1, make_adder/1, eval_fun/2]).

compute(N) ->
    TupleLit = {header_v2, [100, 200], <<9, 8>>},
    {header_v2, [X, Y], <<P:8, Q:8>>} = TupleLit,
    X + Y + P + Q + (N * 1000).

make_adder(Base) ->
    fun(X) -> Base + (X * 10) + 9000 end.

eval_fun(F, X) ->
    F(X).
"#;

    let padding_erl = r#"-module(aot_padding).
-export([pad/0]).
pad() -> {padding_literal_to_shift_global_literal_pool, [1, 2, 3, 4, 5, 6, 7, 8], <<"shift">>}.
"#;

    let target_v1_beam = compile_erl_to_beam(&v1_dir, "aot_target", target_v1_erl);
    let caller_beam = compile_erl_to_beam(&v1_dir, "aot_caller", caller_erl);
    let padding_beam = compile_erl_to_beam(&v1_dir, "aot_padding", padding_erl);
    let target_v2_beam = compile_erl_to_beam(&v2_dir, "aot_target", target_v2_erl);

    // --- Phase 1: Offline Build-Time Compilation (`fun_entry_id == u32::MAX`, no `CodeServer`) ---
    let frozen_base = Arc::new(
        FrozenAtomBase::from_beam_iff_slices([
            target_v1_beam.as_slice(),
            caller_beam.as_slice(),
            padding_beam.as_slice(),
        ])
        .expect("build FrozenAtomBase from .beam AtU8 chunks"),
    );

    let offline_atoms = AtomTable::with_frozen_base(Arc::clone(&frozen_base));
    let offline_target_mod =
        load_beam_module(&target_v1_beam, &offline_atoms).expect("offline load aot_target");
    let offline_caller_mod =
        load_beam_module(&caller_beam, &offline_atoms).expect("offline load aot_caller");
    assert_eq!(
        offline_target_mod.fun_entry_id,
        u32::MAX,
        "offline CodeModule before CodeServer registration has fun_entry_id == u32::MAX"
    );

    // Reject AOT compilation if a module contains an unfrozen atom!
    let tiny_bootstrap_only = FrozenAtomBase::bootstrap();
    assert!(matches!(
        compile_module_aot_object(&offline_target_mod, tiny_bootstrap_only, None),
        Err(JitCompileError::UnfrozenAtom { .. })
    ));

    let aot_target = compile_module_aot_object(&offline_target_mod, &frozen_base, None)
        .expect("offline AOT compile aot_target.o");
    let aot_caller = compile_module_aot_object(&offline_caller_mod, &frozen_base, None)
        .expect("offline AOT compile aot_caller.o");
    // Determinism check: compiling again emits identical `.o` bytes and metadata!
    let aot_target_repeat = compile_module_aot_object(&offline_target_mod, &frozen_base, None)
        .expect("repeat AOT compile");
    assert_eq!(aot_target.meta, aot_target_repeat.meta);
    assert_eq!(aot_target.object_bytes, aot_target_repeat.object_bytes);

    // --- Phase 2: Inspect Relocatable `.o` Section, Symbol, Alignment, & Relocation Layout ---
    for aot in [&aot_target, &aot_caller] {
        let parsed_obj = File::parse(aot.object_bytes.as_slice()).expect("valid .o object file");
        let text_sec = parsed_obj
            .sections()
            .find(|s| s.name() == Ok(".text") || s.name() == Ok("__text"))
            .expect(".o must carry a .text section");
        assert!(text_sec.size() > 64, ".text must contain machine code");
        assert!(
            text_sec.align() >= 16,
            ".text section alignment must be >= 16 for ExportIC low-bit tagging, got {}",
            text_sec.align()
        );

        // Mach-O stores global names with a leading `_`; the emitter metadata does not.
        let is_macho = parsed_obj.format() == BinaryFormat::MachO;
        let defined_syms: std::collections::HashMap<String, u64> = parsed_obj
            .symbols()
            .filter(|sym| sym.is_definition() && sym.scope() == SymbolScope::Dynamic)
            .filter_map(|sym| {
                let name = sym.name().ok()?;
                let name = if is_macho {
                    name.strip_prefix('_').unwrap_or(name)
                } else {
                    name
                };
                Some((name.to_owned(), sym.address()))
            })
            .collect();
        let entry_addr = *defined_syms
            .get(&aot.meta.entry_symbol)
            .expect("entry_symbol must be exported");
        assert_eq!(entry_addr & 0xF, 0, "entry_symbol must be 16-byte aligned");

        let fast_count = aot.meta.func_fast_symbols.iter().flatten().count();
        assert!(
            fast_count >= 2,
            "expected colocated CallConv::Tail fast symbols in {}, got {:?}",
            aot.meta.module_name,
            aot.meta.func_fast_symbols
        );
        for sym in aot.meta.func_fast_symbols.iter().flatten() {
            let addr = *defined_syms
                .get(sym)
                .unwrap_or_else(|| panic!("missing fast symbol {sym}"));
            assert_eq!(addr & 0xF, 0, "fast symbol {sym} must be 16-byte aligned");
        }

        // Zero undefined external symbol imports allowed!
        let undefined: Vec<String> = parsed_obj
            .symbols()
            .filter(|sym| sym.is_undefined() && !sym.name().unwrap_or("").is_empty())
            .map(|sym| sym.name().unwrap().to_owned())
            .collect();
        assert!(
            undefined.is_empty(),
            "AOT .o must be 100% self-contained with 0 undefined external symbols, got {undefined:?}"
        );
    }
    drop(offline_target_mod);
    drop(offline_caller_mod);
    drop(offline_atoms);

    // --- Phase 3: Link `.o` -> `.text`, Bind `StaticNativeArtifact` at Shifted Offsets, & Verify ---
    #[cfg(unix)]
    {
        let mut linked = link_and_load_aot_artifacts(
            scratch,
            &[
                ("aot_target_v1", &aot_target.object_bytes, &aot_target.meta),
                ("aot_caller", &aot_caller.object_bytes, &aot_caller.meta),
            ],
        );
        let static_caller = linked.pop().unwrap();
        let static_target = linked.pop().unwrap();

        // Fresh runtime VM state: register `aot_padding` FIRST so `LiteralPool` word offsets,
        // `mod_id`s, and `fun_entry_id`s differ completely from offline compile time!
        let runtime_atoms = AtomTable::with_frozen_base(Arc::clone(&frozen_base));
        let mut server = CodeServer::new();
        let pad_mod = load_beam_module(&padding_beam, &runtime_atoms).unwrap();
        let _ = server.register_module(pad_mod);

        let rt_target_v1 = load_beam_module(&target_v1_beam, &runtime_atoms).unwrap();
        // Verify key mismatch, zero key, and fast-slot count mismatch are rejected fail-closed.
        let mut wrong_sha = aot_target.meta.aot_key;
        wrong_sha[0] ^= 0xFF;
        let probe_dummy = entry_only_artifact_from_addr(static_target.entry_rx_addr());
        assert!(matches!(
            bind_static_aot_module(&rt_target_v1, wrong_sha, probe_dummy),
            Err(JitCompileError::AotKeyMismatch)
        ));
        let probe_zero = entry_only_artifact_from_addr(static_target.entry_rx_addr());
        assert!(matches!(
            bind_static_aot_module(&rt_target_v1, [0u8; 32], probe_zero),
            Err(JitCompileError::AotKeyMismatch)
        ));
        let probe_bad_slots = entry_only_artifact_from_addr(static_target.entry_rx_addr());
        assert!(matches!(
            bind_static_aot_module(&rt_target_v1, aot_target.meta.aot_key, probe_bad_slots),
            Err(JitCompileError::AotFastSlotsMismatch { .. })
        ));

        let target_atom = rt_target_v1.name_atom;
        let _ = server.register_module(rt_target_v1);
        let target_v1_mod_id = server.active_id_of(target_atom).unwrap();
        assert!(
            target_v1_mod_id >= 1,
            "padding module shifted runtime mod_id/fun_entry_id away from 0"
        );

        let rt_caller = load_beam_module(&caller_beam, &runtime_atoms).unwrap();
        let caller_atom = rt_caller.name_atom;
        let _ = server.register_module(rt_caller);
        let caller_mod_id = server.active_id_of(caller_atom).unwrap();

        let mut jit = JitEngine::new(false).expect("host JitEngine");
        jit.register_static_aot(
            &server,
            target_v1_mod_id,
            aot_target.meta.aot_key,
            static_target,
        )
        .expect("bind aot_target v1 static .text");
        jit.register_static_aot(
            &server,
            caller_mod_id,
            aot_caller.meta.aot_key,
            static_caller,
        )
        .expect("bind aot_caller static .text");

        // Run under `execute_tiered_mfa`: because both modules are pre-bound to `.text` AOT,
        // they MUST execute natively on turn 1 with `0` runtime `tiered_compilations`!
        let (v1_res, v1_stats) = jit
            .execute_tiered_mfa(
                &server,
                &runtime_atoms,
                "aot_caller",
                "drive",
                &[RawWord::small(12)],
                1024,
                1024,
            )
            .expect("execute pre-linked .text AOT");
        let v1_got = unwrap_small_ok(v1_res, "aot_caller:drive(12) with v1 AOT");
        let v1_expected = eval_otp_oracle(&[&v1_dir], "aot_caller:drive(12)");
        assert_eq!(v1_got, v1_expected, "AOT v1 parity with live OTP erl");
        assert_eq!(
            v1_stats.tiered_compilations, 0,
            "pre-linked .text AOT must incur 0 runtime JIT compilations"
        );
        assert!(v1_stats.native_turns >= 1);

        // Run a second time so `ExportIC` inside `aot_caller` is armed directly to `aot_target` v1's `.text`!
        let (v1_res_warm, v1_warm_stats) = jit
            .execute_tiered_mfa(
                &server,
                &runtime_atoms,
                "aot_caller",
                "drive",
                &[RawWord::small(12)],
                1024,
                1024,
            )
            .expect("warm ExportIC AOT execution");
        assert_eq!(unwrap_small_ok(v1_res_warm, "warm v1"), v1_expected);
        assert!(
            v1_warm_stats.native_ext_calls >= 3,
            "armed ExportIC must dispatch directly between linked .text AOT modules, got {v1_warm_stats:?}"
        );

        // --- Phase 4: Open-World OTP Hot-Reload (`v1` `.text` AOT -> `v2` `.beam` + Closure Parity) ---
        // Hot-reload `v2` over the linked `v1` `.text` and verify:
        // 1. `aot_caller:drive(12)` invalidates its armed `.text` `ExportIC` (`ModuleEpoch` bump!) and
        //    runs `v2`, including the closure `v2`'s `make_adder/1` creates, matching live OTP.
        // 2. Dynamic runtime atoms inside `v2` (`header_v2`) intern strictly at `> count_before_v2 >= N_frozen + 1`.
        let count_before_v2 = runtime_atoms.count();
        assert!(
            count_before_v2 >= frozen_base.len(),
            "runtime atom count ({count_before_v2}) starts at >= FrozenAtomBase ({})",
            frozen_base.len()
        );
        assert_eq!(runtime_atoms.lookup("header_v2"), None);
        let rt_target_v2 =
            load_beam_module(&target_v2_beam, &runtime_atoms).expect("load hot-reload v2 .beam");
        let header_v2_id = runtime_atoms
            .lookup("header_v2")
            .expect("header_v2 interned by v2 LitT");
        assert!(
            header_v2_id > count_before_v2 as u32 && header_v2_id > frozen_base.len() as u32,
            "hot-reloaded v2 atom `header_v2` ({header_v2_id}) must intern strictly above prior count ({count_before_v2})"
        );
        let _ = server.register_module(rt_target_v2);

        let (v2_res, _) = jit
            .execute_tiered_mfa(
                &server,
                &runtime_atoms,
                "aot_caller",
                "drive",
                &[RawWord::small(12)],
                1024,
                1024,
            )
            .expect("execute after hot-reloading v2 over AOT v1");
        let v2_got = unwrap_small_ok(v2_res, "aot_caller:drive(12) after v2 hot-reload");
        // Note: `erl -pa` prepends each path to the front in order, so `-pa v1 -pa v2` puts `v2` first!
        let v2_expected = eval_otp_oracle(&[&v1_dir, &v2_dir], "aot_caller:drive(12)");
        assert_ne!(v1_expected, v2_expected);
        assert_eq!(
            v2_got, v2_expected,
            "aot_caller (.text AOT) must seamlessly transition ExportIC to hot-reloaded v2 .beam"
        );
    }
}

#[test]
fn tier1_aot_rejects_unfrozen_synthetic_map_ic_atoms() {
    use dreamvm_core_code::{CodeModule, Insn};

    let frozen = FrozenAtomBase::bootstrap();
    let unfrozen_atom = (frozen.len() as u32) + 77;
    for map_insn in [
        Insn::map_get_atom_ic(0, 1, 0, unfrozen_atom),
        Insn::map_update_exact_ic(0, 1, 2, 0, unfrozen_atom),
    ] {
        let mut m = CodeModule::new(1, &[map_insn, Insn::ret(0)], [], &[], 1);
        m.raw_sha256 = [0xAA; 32];
        let err = compile_module_aot_object(&m, frozen, None)
            .expect_err("must reject unfrozen atom in MapGetAtomIc / MapUpdateExactIc");
        assert!(matches!(
            err,
            JitCompileError::UnfrozenAtom { atom_id, .. } if atom_id == unfrozen_atom
        ));
    }
}

#[test]
fn tier1_aot_and_jit_entry_caller_cross_module_fast_callee_gc_restores_mod_views() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch_dir = tempfile::tempdir().expect("tempdir");
    let scratch = scratch_dir.path();

    // `m2_gc_fast`: ZERO compound literals and ZERO imports (`export_ics` empty = null ptr in
    // `JitModView`), compiles `alloc_and_sum/2` as a `CallConv::Tail` `FastFunc` that builds a
    // long list on `Young` to force `rt_gc_alloc` (`ctx.refresh_raw_views()`) during the call!
    let m2_erl = r#"-module(m2_gc_fast).
-export([alloc_and_sum/2]).

alloc_and_sum(N, Seed) ->
    L = build_list(N, Seed, []),
    Res = sum_list(L, 0),
    Res band 16#3FFFFFFF.

build_list(0, _Seed, Acc) -> Acc;
build_list(K, Seed, Acc) ->
    build_list(K - 1, Seed, [K + Seed | Acc]).

sum_list([], Acc) -> Acc;
sum_list([H | T], Acc) -> sum_list(T, Acc + H).
"#;

    // `m3_post`: separate module called via `ExportIC` AFTER `m2_gc_fast:alloc_and_sum/2` returns!
    let m3_erl = r#"-module(m3_post).
-export([scale_tag/2, bonus_a/1, bonus_b/1]).

scale_tag({tag_v1, [A, B, C]}, Val) ->
    (Val * 3) + A + B + C.

bonus_a({extra_lit_a, X}) -> X + 3.
bonus_b({extra_lit_b, Y}) -> Y + 7.
"#;

    // `m1_entry_caller`:
    // - `entry_with_try/1` uses `try ... catch` so `is_fast_callable_func` is `false` (runs in
    //   `LowerMode::Entry`, where `load_cur_root_lits_ptr`, `load_cur_export_ics_ptr`, and
    //   `load_cur_fun_entry_id32` read live from `JitTurnCtx`!),
    // - Calls `m2_gc_fast:alloc_and_sum/2` AND `m2_null_views:force_gc/1` (which has literally
    //   `0` `root_literals` and `0` `export_ics`, so `ctx.refresh_raw_views()` during GC writes
    //   `null` into `ctx.root_lits_ptr` and `ctx.export_ics_ptr`!) both directly and transitively
    //   via `fast_bridge/1` (`M1 (Entry) -> M1:fast_bridge -> M2:fast_F_k`),
    // - Immediately reads `M1`'s compound `SPACE_LITERAL`s, creates a closure (`fun_entry_id`),
    //   and invokes `m3_post` exports via `M1`'s higher-indexed `ExportIC` slots!
    let m2_null_erl = r#"-module(m2_null_views).
-export([force_gc/3]).
force_gc(0, X, _Acc) ->
    X + 1;
force_gc(K, X, Acc) ->
    force_gc(K - 1, X, [X + K | Acc]).
"#;
    let m1_erl = r#"-module(m1_entry_caller).
-export([entry_with_try/1]).

entry_with_try(N) ->
    Direct = try m2_gc_fast:alloc_and_sum(N, 5) of
        V -> V
    catch
        throw:impossible -> -1
    end,
    NullDirect = m2_null_views:force_gc(80, Direct, []),
    ViaBridge = try fast_bridge(N) of
        W -> W
    catch
        error:impossible -> -2
    end,
    Lit = {tag_v1, [11, 22, 33]},
    Bonus = m3_post:bonus_a({extra_lit_a, 10}) + m3_post:bonus_b({extra_lit_b, 20}),
    F = fun(X) -> X + NullDirect + Bonus end,
    Post = m3_post:scale_tag(Lit, F(ViaBridge)),
    Post.

fast_bridge(N) ->
    A = m2_gc_fast:alloc_and_sum(N, 9),
    m2_null_views:force_gc(80, A, []) + 17.
"#;

    let m1_beam = compile_erl_to_beam(scratch, "m1_entry_caller", m1_erl);
    let m2_beam = compile_erl_to_beam(scratch, "m2_gc_fast", m2_erl);
    let m2_null_beam = compile_erl_to_beam(scratch, "m2_null_views", m2_null_erl);
    let m3_beam = compile_erl_to_beam(scratch, "m3_post", m3_erl);
    let expected = eval_otp_oracle(&[scratch], "m1_entry_caller:entry_with_try(120)");

    let frozen = Arc::new(
        FrozenAtomBase::from_beam_iff_slices([
            m1_beam.as_slice(),
            m2_beam.as_slice(),
            m2_null_beam.as_slice(),
            m3_beam.as_slice(),
        ])
        .expect("FrozenAtomBase"),
    );

    let make_null_views_gc_mod = |atoms: &AtomTable| -> dreamvm_core_code::CodeModule {
        let mut m = load_beam_module(&m2_null_beam, atoms).unwrap();
        let empty = dreamvm_core_code::CodeModule::new(m.name_atom, &[], [], &[], 0);
        m.root_literals = empty.root_literals;
        m.export_ics = empty.export_ics;
        assert!(m.root_literals.is_empty() && m.export_ics.is_empty());
        m
    };

    // 1. Verify runtime `JitEngine` (with warm `ExportIC`s + tight `young_cap = 32` to force GCs):
    {
        let atoms = AtomTable::with_frozen_base(Arc::clone(&frozen));
        let mut server = CodeServer::new();
        let m1_mod = load_beam_module(&m1_beam, &atoms).unwrap();
        let m2_mod = load_beam_module(&m2_beam, &atoms).unwrap();
        let m2_null_mod = make_null_views_gc_mod(&atoms);
        let m3_mod = load_beam_module(&m3_beam, &atoms).unwrap();
        assert!(
            m1_mod.export_ics.len() > m2_mod.export_ics.len() && m2_mod.lambdas.is_empty(),
            "m2_gc_fast has fewer ExportICs and 0 lambdas compared to m1_entry_caller"
        );
        let m1_a = m1_mod.name_atom;
        let m2_a = m2_mod.name_atom;
        let m2_null_a = m2_null_mod.name_atom;
        let m3_a = m3_mod.name_atom;
        let _ = server.register_module(m1_mod);
        let _ = server.register_module(m2_mod);
        let _ = server.register_module(m2_null_mod);
        let _ = server.register_module(m3_mod);

        let mut jit = JitEngine::new(false).unwrap();
        let _ = jit
            .get_or_compile(&server, server.active_id_of(m1_a).unwrap())
            .unwrap();
        let _ = jit
            .get_or_compile(&server, server.active_id_of(m2_a).unwrap())
            .unwrap();
        let _ = jit
            .get_or_compile(&server, server.active_id_of(m2_null_a).unwrap())
            .unwrap();
        let _ = jit
            .get_or_compile(&server, server.active_id_of(m3_a).unwrap())
            .unwrap();

        // Round 1 populates `ExportIC`s; Round 2 hits `fast_ext_blk` (`EXPORT_IC_RX_FAST_TAG`)!
        for round in 1..=3 {
            let (res, stats) = jit
                .execute_beam_mfa_with_stats(
                    &server,
                    &atoms,
                    "m1_entry_caller",
                    "entry_with_try",
                    &[RawWord::small(120)],
                    32,
                    512,
                )
                .unwrap();
            assert_eq!(
                unwrap_small_ok(res, &format!("JIT round {round}")),
                expected
            );
            if round >= 2 {
                assert!(stats.native_ext_calls >= 5);
            }
        }
    }

    // 2. Verify linked `.text` `StaticNativeArtifact` AOT under the exact same GC stress:
    #[cfg(unix)]
    {
        let offline_atoms = AtomTable::with_frozen_base(Arc::clone(&frozen));
        let off_m1 = load_beam_module(&m1_beam, &offline_atoms).unwrap();
        let off_m2 = load_beam_module(&m2_beam, &offline_atoms).unwrap();
        let off_m2_null = make_null_views_gc_mod(&offline_atoms);
        let off_m3 = load_beam_module(&m3_beam, &offline_atoms).unwrap();
        let aot_m1 = compile_module_aot_object(&off_m1, &frozen, None).unwrap();
        let aot_m2 = compile_module_aot_object(&off_m2, &frozen, None).unwrap();
        let aot_m2_null = compile_module_aot_object(&off_m2_null, &frozen, None).unwrap();
        let aot_m3 = compile_module_aot_object(&off_m3, &frozen, None).unwrap();
        assert_eq!(
            aot_m1.meta.func_fast_symbols[0], None,
            "entry_with_try/1 with try..catch must run in LowerMode::Entry"
        );
        assert!(
            aot_m2.meta.func_fast_symbols[0].is_some()
                && aot_m2_null.meta.func_fast_symbols[0].is_some(),
            "both m2_gc_fast and m2_null_views must export CallConv::Tail FastFunc symbols"
        );

        let mut linked = link_and_load_aot_artifacts(
            scratch,
            &[
                ("m1_entry_caller", &aot_m1.object_bytes, &aot_m1.meta),
                ("m2_gc_fast", &aot_m2.object_bytes, &aot_m2.meta),
                (
                    "m2_null_views",
                    &aot_m2_null.object_bytes,
                    &aot_m2_null.meta,
                ),
                ("m3_post", &aot_m3.object_bytes, &aot_m3.meta),
            ],
        );
        let st_m3 = linked.pop().unwrap();
        let st_m2_null = linked.pop().unwrap();
        let st_m2 = linked.pop().unwrap();
        let st_m1 = linked.pop().unwrap();

        let rt_atoms = AtomTable::with_frozen_base(Arc::clone(&frozen));
        let mut server = CodeServer::new();
        let rt_m1 = load_beam_module(&m1_beam, &rt_atoms).unwrap();
        let rt_m2 = load_beam_module(&m2_beam, &rt_atoms).unwrap();
        let rt_m2_null = make_null_views_gc_mod(&rt_atoms);
        let rt_m3 = load_beam_module(&m3_beam, &rt_atoms).unwrap();
        let m1_a = rt_m1.name_atom;
        let m2_a = rt_m2.name_atom;
        let m2_null_a = rt_m2_null.name_atom;
        let m3_a = rt_m3.name_atom;
        let _ = server.register_module(rt_m1);
        let _ = server.register_module(rt_m2);
        let _ = server.register_module(rt_m2_null);
        let _ = server.register_module(rt_m3);

        let mut jit = JitEngine::new(false).unwrap();
        jit.register_static_aot(
            &server,
            server.active_id_of(m1_a).unwrap(),
            aot_m1.meta.aot_key,
            st_m1,
        )
        .unwrap();
        jit.register_static_aot(
            &server,
            server.active_id_of(m2_a).unwrap(),
            aot_m2.meta.aot_key,
            st_m2,
        )
        .unwrap();
        jit.register_static_aot(
            &server,
            server.active_id_of(m2_null_a).unwrap(),
            aot_m2_null.meta.aot_key,
            st_m2_null,
        )
        .unwrap();
        jit.register_static_aot(
            &server,
            server.active_id_of(m3_a).unwrap(),
            aot_m3.meta.aot_key,
            st_m3,
        )
        .unwrap();

        for round in 1..=3 {
            let (res, stats) = jit
                .execute_tiered_mfa(
                    &server,
                    &rt_atoms,
                    "m1_entry_caller",
                    "entry_with_try",
                    &[RawWord::small(120)],
                    32,
                    512,
                )
                .unwrap();
            assert_eq!(
                unwrap_small_ok(res, &format!("AOT round {round}")),
                expected
            );
            assert_eq!(stats.tiered_compilations, 0);
            if round >= 2 {
                assert!(stats.native_ext_calls >= 5);
            }
        }
    }
}

#[test]
fn per_function_entry_intra_sysv_to_cross_module_fast_tail_bif_preserves_caller_slots() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch_dir = tempfile::tempdir().expect("tempdir");
    let scratch = scratch_dir.path();

    // Reproduces the exact `filelib:wildcard` (`compile_wildcard_2 -> compile_part/1 ->
    // compile_part/3 -> tail lists:reverse/1 (FastFunc) -> tail lists:reverse/2 (BIF)`) shape:
    // 1. `wc_like` has multiple `Entry`-mode functions (`outer_loop/2`, `mid_step/1`, `part_acc/2`)
    //    because each uses `BCallOnly` to another local function (or `try ... catch`), PLUS an
    //    unrelated function `poison_slot/5` at a matching slot index in `rev_like`!
    // 2. `mid_step/1` (`Entry`, entered via `probe_sysv_blk` with `native_floor_depth == call_depth`)
    //    tail-calls `part_acc/2`, which tail-calls `rev_like:rev1/1` (`FastFunc` in `rev_like`),
    //    which tail-calls native BIF `lists:reverse/2` (`finish_fast_tail_bif_return` at
    //    `call_depth == native_floor_depth` -> `RAW_KIND_COMPLETED`)!
    // 3. On return to `outer_loop/2` in `wc_like`, `wc_like` immediately invokes another local
    //    function `post_local/2` via `func_jit_slots_ptr` — which previously jumped into
    //    `rev_like:poison_slot/5` when `ctx.func_jit_slots_ptr` remained pointing at `rev_like`!
    let rev_like_erl = r#"-module(rev_like).
-export([rev1/1, poison_a/5, poison_b/5, poison_c/5, poison_d/5]).

rev1([]) -> [];
rev1([X]) -> [X];
rev1([A, B]) -> [B, A];
rev1([A, B | Rest]) -> lists:reverse(Rest, [B, A]).

poison_a(bad_atom_only, _, _, _, _) -> 0.
poison_b(bad_atom_only, _, _, _, _) -> 0.
poison_c(bad_atom_only, _, _, _, _) -> 0.
poison_d(bad_atom_only, _, _, _, _) -> 0.
"#;

    let wc_like_erl = r#"-module(wc_like).
-export([run_many/2]).

run_many(0, Acc) -> Acc;
run_many(K, Acc) ->
    V = outer_entry(["tmp", "nonexistent_probe_xyz"], {root, 0, "/"}),
    run_many(K - 1, (Acc + V) band 16#3FFFFFFF).

outer_entry([], {root, Z, _}) ->
    Z;
outer_entry([Seg | Rest], State) ->
    Rev = try mid_step(Seg) of
        R -> R
    catch
        throw:never -> []
    end,
    NextState = post_local(Rev, State),
    outer_entry(Rest, NextState).

mid_step(Chars) ->
    part_acc(Chars, []).

part_acc([C | Rest], Acc) ->
    part_acc(Rest, [C + 1 | Acc]);
part_acc([], Acc) ->
    rev_like:rev1(Acc).

post_local(Rev, {root, Score, Tag}) ->
    try score_chars(Rev, Score) of
        S -> {root, S, Tag}
    catch
        throw:never -> {root, -1, Tag}
    end.

score_chars([], S) -> S;
score_chars([H | T], S) -> score_chars(T, (S * 31 + H) band 16#1FFFFFFF).
"#;

    let rev_beam = compile_erl_to_beam(scratch, "rev_like", rev_like_erl);
    let wc_beam = compile_erl_to_beam(scratch, "wc_like", wc_like_erl);
    let expected = eval_otp_oracle(&[scratch], "wc_like:run_many(2000, 0)");

    let frozen = Arc::new(
        FrozenAtomBase::from_beam_iff_slices([rev_beam.as_slice(), wc_beam.as_slice()])
            .expect("FrozenAtomBase"),
    );
    let atoms = AtomTable::with_frozen_base(Arc::clone(&frozen));
    let mut server = CodeServer::new();
    let rev_mod = load_beam_module(&rev_beam, &atoms).unwrap();
    let wc_mod = load_beam_module(&wc_beam, &atoms).unwrap();
    let rev_a = rev_mod.name_atom;
    let wc_a = wc_mod.name_atom;
    let _ = server.register_module(rev_mod);
    let _ = server.register_module(wc_mod);

    // 1. Per-function tiered JIT warmup across 2,000 iterations:
    let mut jit = JitEngine::new(false).unwrap();
    let (tiered_res, _stats) = jit
        .execute_tiered_mfa(
            &server,
            &atoms,
            "wc_like",
            "run_many",
            &[RawWord::small(2000), RawWord::small(0)],
            64,
            512,
        )
        .unwrap();
    assert_eq!(unwrap_small_ok(tiered_res, "tiered wc_like"), expected);

    // 2. Also compile every function of both modules explicitly (`probe_sysv_blk` + `fast_ext_blk` armed):
    let rev_id = server.active_id_of(rev_a).unwrap();
    let wc_id = server.active_id_of(wc_a).unwrap();
    let _ = jit.get_or_compile(&server, rev_id).unwrap();
    let wc_len = server.get_by_id(wc_id).unwrap().functions.len();
    for fi in 0..wc_len {
        let _ = jit.get_or_compile_function(&server, wc_id, fi);
    }
    for _ in 0..2 {
        let (res, _) = jit
            .execute_beam_mfa_with_stats(
                &server,
                &atoms,
                "wc_like",
                "run_many",
                &[RawWord::small(2000), RawWord::small(0)],
                64,
                512,
            )
            .unwrap();
        assert_eq!(
            unwrap_small_ok(res, "explicit per-fn JIT wc_like"),
            expected
        );
    }
}

#[cfg(unix)]
#[test]
fn aot_code_without_its_descriptor_faults_as_a_bad_instruction() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = tempfile::tempdir().expect("tempdir");
    let beam = compile_erl_to_beam(
        scratch.path(),
        "aot_no_map_op",
        "-module(aot_no_map_op).\n-export([run/0, get/1]).\n\
         run() -> get(#{k => 1}).\nget(#{k := V}) -> V;\nget(_) -> none.\n",
    );
    let frozen = Arc::new(FrozenAtomBase::from_beam_iff_slices([beam.as_slice()]).unwrap());
    let load = |atoms: &AtomTable| {
        let mut module = load_beam_module(&beam, atoms).unwrap();
        assert!(!module.map_ops.is_empty());
        module.map_ops.clear();
        module
    };
    let offline = load(&AtomTable::with_frozen_base(Arc::clone(&frozen)));
    let aot = compile_module_aot_object(&offline, &frozen, None).expect("AOT compile");
    let artifact = link_and_load_aot_artifacts(
        scratch.path(),
        &[("aot_no_map_op", &aot.object_bytes, &aot.meta)],
    )
    .remove(0);

    let atoms = AtomTable::with_frozen_base(frozen);
    let mut server = CodeServer::new();
    let name = server.register_module(load(&atoms)).name_atom;
    let mod_id = server.active_id_of(name).unwrap();
    let mut engine = dreamvm_core_jit::AotRuntimeEngine::new();
    engine
        .register_static_aot(&server, mod_id, aot.meta.aot_key, artifact)
        .expect("bind");
    let (result, stats) = engine
        .execute_beam_mfa_with_stats(&server, &atoms, "aot_no_map_op", "run", &[], 64, 0)
        .unwrap();
    assert!(stats.native_turns > 0);
    assert!(
        matches!(result, Some(BeamExecResult::Fault { code, .. }) if code == FAULT_BAD_INSN),
        "{result:?}"
    );
}
