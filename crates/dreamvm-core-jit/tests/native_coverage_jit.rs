#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::beam_loader::{LoadOptions, load_beam_module, load_beam_module_with};
use dreamvm_core_code::{CodeServer, CoverageMode};
use dreamvm_core_exec::MultiSchedulerPool;
use dreamvm_core_jit::aot::compile_module_aot_object;
use dreamvm_core_jit::compiler::{JitCompiler, SharedJitEngine};
use dreamvm_core_jit::runtime::JitCompileError;
use dreamvm_core_word::{AtomTable, FrozenAtomBase, RawWord};
use dreamvm_test::toolchain::output_bounded;

#[test]
fn zero_overhead_under_none_and_accurate_tier2_jit_counters_under_line_counters() {
    let scratch_dir = std::env::temp_dir().join(format!("dreamvm_cov_jit_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch_dir);
    std::fs::create_dir_all(&scratch_dir).unwrap();

    let erl_path = scratch_dir.join("cov_jit_hot.erl");
    std::fs::write(
        &erl_path,
        r#"-module(cov_jit_hot).
-export([sum_loop/2]).

sum_loop(0, Acc) ->
    Acc;
sum_loop(N, Acc) ->
    sum_loop(N - 1, Acc + N).
"#,
    )
    .unwrap();

    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP 29.1.2");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let erlc = otp.executable("erlc").expect("erlc executable");

    let erlc_out = output_bounded(
        Command::new(erlc)
            .arg("+line_coverage")
            .arg("-o")
            .arg(&scratch_dir)
            .arg(&erl_path),
        Duration::from_secs(20),
    );
    assert!(
        erlc_out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&erlc_out.stderr)
    );
    let beam_bytes = std::fs::read(scratch_dir.join("cov_jit_hot.beam")).unwrap();

    let frozen = Arc::new(
        FrozenAtomBase::from_beam_iff_slices([beam_bytes.as_slice()]).expect("FrozenAtomBase"),
    );
    let atoms = Arc::new(AtomTable::with_frozen_base(Arc::clone(&frozen)));
    let mod_default = load_beam_module(&beam_bytes, &atoms).unwrap();
    let mod_none_explicit = load_beam_module_with(
        &beam_bytes,
        &atoms,
        LoadOptions {
            line_breakpoints: false,
            coverage_mode: CoverageMode::None,
            ..LoadOptions::default()
        },
    )
    .unwrap();

    // 1. Exact zero bytecode and Cranelift codegen overhead when `CoverageMode::None`.
    assert!(mod_default.coverage.is_none());
    assert_eq!(mod_default.insns.as_ref(), mod_none_explicit.insns.as_ref());

    let compiler = JitCompiler::new_host(true).unwrap();
    let compiled_default = compiler.compile_module(&mod_default).unwrap();
    let compiled_none = compiler.compile_module(&mod_none_explicit).unwrap();
    assert_eq!(compiled_default.disasm, compiled_none.disasm);
    assert_eq!(
        compiled_default.inline_fast_ops,
        compiled_none.inline_fast_ops
    );
    assert!(
        !compiled_default.disasm.contains("lock ") && !compiled_default.disasm.contains("mfence"),
        "CoverageMode::None must emit zero atomic coverage RMWs or stores:\n{}",
        compiled_default.disasm
    );
    assert!(compile_module_aot_object(&mod_default, &frozen, None).is_ok());

    // 2. Offline AOT emission and `try_bind_static_aot` refuse coverage-instrumented modules.
    let mod_fc = load_beam_module_with(
        &beam_bytes,
        &atoms,
        LoadOptions {
            line_breakpoints: false,
            coverage_mode: CoverageMode::FunctionCounters,
            ..LoadOptions::default()
        },
    )
    .unwrap();
    let mod_lc = load_beam_module_with(
        &beam_bytes,
        &atoms,
        LoadOptions {
            line_breakpoints: false,
            coverage_mode: CoverageMode::LineCounters,
            ..LoadOptions::default()
        },
    )
    .unwrap();
    assert!(mod_fc.coverage.is_some());
    assert!(mod_lc.coverage.is_some());
    // Guard counter retention after the loaded module drops and release with the compiled code.
    let isolated = mod_lc.clone_with_fresh_ics();
    let coverage = Arc::downgrade(isolated.coverage.as_ref().unwrap());
    let compiled = compiler.compile_module(&isolated).unwrap();
    drop(isolated);
    assert!(coverage.upgrade().is_some());
    drop(compiled);
    assert!(coverage.upgrade().is_none());
    assert!(matches!(
        compile_module_aot_object(&mod_lc, &frozen, None),
        Err(JitCompileError::NotAdmitted { .. })
    ));

    let shared_jit = SharedJitEngine::new(false).unwrap();
    assert!(
        !shared_jit.try_bind_static_aot(&mod_lc, dreamvm_core_code::SandboxSurface::TrustedNode),
        "covered CodeModule must never bind coverage-blind static AOT artifact"
    );

    // 3. Tier-2 Cranelift JIT hot-loop (`sum_loop(5000, 0)`) records exact line & function counts.
    let mut cs = CodeServer::new();
    cs.set_coverage_mode(CoverageMode::LineCounters);
    let mod_atom = mod_lc.name_atom;
    cs.register_module(mod_lc);
    let cs = Arc::new(cs);

    let pool = MultiSchedulerPool::new(2, Arc::clone(&cs), Arc::clone(&atoms), 4_000);
    pool.set_custom_beam_factory(Some(shared_jit.custom_beam_factory(4_000)));

    // Warm up to trigger Cranelift background compilation, then reset and run 5,000 iterations natively.
    for _ in 0..16 {
        let p = pool.spawn_beam_mfa(
            "cov_jit_hot",
            "sum_loop",
            &[
                DetachedTerm::immediate(RawWord::small(64)),
                DetachedTerm::immediate(RawWord::small(0)),
            ],
        );
        assert!(pool.wait_for_target_or_halt(p, Duration::from_secs(5)));
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while cs
        .get_active(mod_atom)
        .unwrap()
        .jit_keepalive_ref()
        .is_none()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    let active = cs.get_active(mod_atom).unwrap();
    assert!(
        active.jit_keepalive_ref().is_some(),
        "cov_jit_hot must compile to native Cranelift RX under LineCounters"
    );
    let cov = active.coverage.as_ref().unwrap();
    cov.reset();

    let p = pool.spawn_beam_mfa(
        "cov_jit_hot",
        "sum_loop",
        &[
            DetachedTerm::immediate(RawWord::small(5_000)),
            DetachedTerm::immediate(RawWord::small(0)),
        ],
    );
    assert!(pool.wait_for_target_or_halt(p, Duration::from_secs(5)));
    let rec = pool.completed_record(p).unwrap();
    assert!(
        matches!(
            rec.normal_return,
            Some(DetachedTerm::Immediate(w)) if w == RawWord::small(12_502_500)
        ),
        "unexpected return: {:?}",
        rec.normal_return
    );

    assert_eq!(cov.func_entries.len(), 1);
    let line_counts: Vec<(u32, u64)> = cov
        .line_entries
        .iter()
        .zip(cov.line_counters.iter())
        .map(|(&(ln, _), c)| (ln, c.load(core::sync::atomic::Ordering::Relaxed)))
        .collect();
    assert_eq!(
        line_counts,
        vec![(5, 1), (7, 5_000)],
        "native Tier-2 loop must record exact base-clause (1) and recursive-clause (5000) line counts"
    );

    // 4. Verify `FunctionCounters` mode in native Cranelift JIT (`5_001` entries on `sum_loop(5000, 0)`).
    let mut cs_fc = CodeServer::new();
    cs_fc.set_coverage_mode(CoverageMode::FunctionCounters);
    cs_fc.register_module(mod_fc);
    let cs_fc = Arc::new(cs_fc);
    let pool_fc = MultiSchedulerPool::new(2, Arc::clone(&cs_fc), Arc::clone(&atoms), 4_000);
    pool_fc.set_custom_beam_factory(Some(shared_jit.custom_beam_factory(4_000)));
    for _ in 0..16 {
        let p = pool_fc.spawn_beam_mfa(
            "cov_jit_hot",
            "sum_loop",
            &[
                DetachedTerm::immediate(RawWord::small(64)),
                DetachedTerm::immediate(RawWord::small(0)),
            ],
        );
        assert!(pool_fc.wait_for_target_or_halt(p, Duration::from_secs(5)));
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while cs_fc
        .get_active(mod_atom)
        .unwrap()
        .jit_keepalive_ref()
        .is_none()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    let active_fc = cs_fc.get_active(mod_atom).unwrap();
    assert!(active_fc.jit_keepalive_ref().is_some());
    let cov_fc = active_fc.coverage.as_ref().unwrap();
    cov_fc.reset();
    let p_fc = pool_fc.spawn_beam_mfa(
        "cov_jit_hot",
        "sum_loop",
        &[
            DetachedTerm::immediate(RawWord::small(5_000)),
            DetachedTerm::immediate(RawWord::small(0)),
        ],
    );
    assert!(pool_fc.wait_for_target_or_halt(p_fc, Duration::from_secs(5)));
    assert_eq!(
        cov_fc.func_counters[0].load(core::sync::atomic::Ordering::Relaxed),
        5_001,
        "sum_loop/2 must record 5000 recursive entries + 1 base entry in native JIT under FunctionCounters"
    );

    // 5. Verify boolean flag modes (`Line` and `Function`) lower to atomic stores and mark slots.
    for (mode, label) in [
        (CoverageMode::Line, "Line"),
        (CoverageMode::Function, "Function"),
    ] {
        let mod_flag = load_beam_module_with(
            &beam_bytes,
            &atoms,
            LoadOptions {
                line_breakpoints: false,
                coverage_mode: mode,
                ..LoadOptions::default()
            },
        )
        .unwrap();
        let compiled_flag = compiler.compile_module(&mod_flag).unwrap();
        let has_atomic_store = if cfg!(target_arch = "x86_64") {
            compiled_flag.disasm.contains("mfence")
        } else if cfg!(target_arch = "aarch64") {
            compiled_flag.disasm.contains("stlr")
        } else {
            true
        };
        assert!(
            has_atomic_store,
            "CoverageMode::{label} must emit atomic store instructions in native codegen:\n{}",
            compiled_flag.disasm
        );

        let mut cs_flag = CodeServer::new();
        cs_flag.set_coverage_mode(mode);
        cs_flag.register_module(mod_flag);
        let mod_id = cs_flag.active_id_of(mod_atom).unwrap();
        let mut jit = dreamvm_core_jit::JitEngine::new(false).unwrap();
        jit.get_or_compile(&cs_flag, mod_id).unwrap();
        let active_flag = cs_flag.get_by_id(mod_id).unwrap();
        let cov_flag = active_flag.coverage.as_ref().unwrap();
        cov_flag.reset();

        let res = jit
            .execute_beam_mfa(
                &cs_flag,
                &atoms,
                "cov_jit_hot",
                "sum_loop",
                &[RawWord::small(10), RawWord::small(0)],
                256,
                256,
            )
            .unwrap();
        assert!(matches!(
            res,
            Some(dreamvm_core_exec::beam_ops::BeamExecResult::Ok { value, .. })
                if value == RawWord::small(55)
        ));
        if mode == CoverageMode::Line {
            let flags: Vec<u64> = cov_flag
                .line_counters
                .iter()
                .map(|c| c.load(core::sync::atomic::Ordering::Relaxed))
                .collect();
            assert_eq!(
                flags,
                vec![1, 1],
                "Line flag mode must set executed line slots to 1"
            );
        } else {
            assert_eq!(
                cov_flag.func_counters[0].load(core::sync::atomic::Ordering::Relaxed),
                1,
                "Function flag mode must set executed function slot to 1"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&scratch_dir);
}
