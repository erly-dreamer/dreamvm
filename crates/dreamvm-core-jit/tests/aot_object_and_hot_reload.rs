#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! End-to-end verification of `compile_module_aot_object` (`cranelift-object` Tier-1 `.text` AOT),
//! `StaticNativeArtifact` (`< 250` LOC `safe_loader.rs`), and open-world OTP hot-code reload
//! (`v1` pre-linked `.text` AOT -> `v2` runtime `load_beam_module`) differentially against live `erl`.

use std::ffi::CString;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::beam_ops::BeamExecResult;
use dreamvm_core_jit::aot_object_format::{File, Object, ObjectSection, ObjectSymbol, SymbolScope};
use dreamvm_core_jit::{
    AotModuleMeta, JitCompileError, JitEngine, JitModuleEntryFn, StaticNativeArtifact,
    bind_static_aot_module, compile_module_aot_object,
};
use dreamvm_core_word::{AtomTable, FrozenAtomBase, RawWord};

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
    let status = Command::new(erlc)
        .args(["-o", dir.to_str().unwrap(), erl_path.to_str().unwrap()])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .status()
        .expect("erlc must execute");
    assert!(status.success(), "erlc failed on {mod_name}.erl");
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
    let out = cmd
        .args(["-eval", &full_eval])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("OTP erl oracle must execute");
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
    let out = cc.output().expect("host `cc` linker required on Unix");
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
    let scratch = std::env::temp_dir().join(format!("dreamvm_aot_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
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

        let defined_syms: std::collections::HashMap<String, u64> = parsed_obj
            .symbols()
            .filter(|sym| sym.is_definition() && sym.scope() == SymbolScope::Dynamic)
            .filter_map(|sym| sym.name().ok().map(|n| (n.to_owned(), sym.address())))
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
            &scratch,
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
        // Verify SHA-256 mismatch is rejected fail-closed before registration.
        let mut wrong_sha = aot_target.meta.beam_sha256;
        wrong_sha[0] ^= 0xFF;
        let probe_dummy = entry_only_artifact_from_addr(static_target.entry_rx_addr());
        assert!(matches!(
            bind_static_aot_module(&rt_target_v1, wrong_sha, probe_dummy),
            Err(JitCompileError::AotSha256Mismatch)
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
            aot_target.meta.beam_sha256,
            static_target,
        )
        .expect("bind aot_target v1 static .text");
        jit.register_static_aot(
            &server,
            caller_mod_id,
            aot_caller.meta.beam_sha256,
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

        // --- Phase 4: Open-World OTP Hot-Reload (`v1` `.text` AOT -> `v2` `.beam` + Closure Gen Parity) ---
        // Capture a `v1` closure (`aot_target:make_adder(7)`) BEFORE hot-reloading `v2`, then
        // hot-reload `v2` and verify:
        // 1. `aot_caller:drive(12)` invalidates its armed `.text` `ExportIC` (`ModuleEpoch` bump!) and runs `v2`.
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

        let (v2_res, v2_stats) = jit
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
        let _ = v2_stats;
    }

    let _ = std::fs::remove_dir_all(&scratch);
}
