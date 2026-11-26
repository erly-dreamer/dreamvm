//! Per-function Cranelift JIT admission and compilation for large OTP modules
//! (`lists`, `unicode_util`, etc.) without whole-module size caps.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::{JIT_UNIT_INSN_LIMIT, JitEngine, SharedJitEngine, admits, admits_function};
use dreamvm_core_actor::{DetachedTerm, ExecutionHome, LocalTimerWheel, XRegFile};
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeServer, JIT_STATE_READY, JIT_WHOLE_MODULE_INSN_LIMIT};
use dreamvm_core_exec::MultiSchedulerPool;
use dreamvm_core_exec::beam_ops::BeamExecResult;
use dreamvm_core_exec::interp::{InterpTurnEnv, run_turn};
use dreamvm_core_word::{AtomTable, RawWord};

#[test]
fn host_mfa_rejects_compound_arguments_before_starting_a_turn() {
    let atoms = AtomTable::with_bootstrap();
    let cs = CodeServer::new();
    let mut jit = JitEngine::new(false).unwrap();
    let mut owner = dreamvm_core_heap::region::RegionOwner::with_capacity(32, 32);
    let (tuple, _) = owner
        .with_heap_mut(|heap| heap.alloc_tuple2(RawWord::small(1), RawWord::nil()))
        .unwrap();
    let args = &[RawWord::small(0), tuple];

    assert!(matches!(
        jit.execute_beam_mfa(&cs, &atoms, "test", "run", args, 32, 32),
        Err(crate::JitCompileError::NonImmediateMfaArgument { index: 1 })
    ));
    assert!(matches!(
        jit.execute_tiered_mfa(&cs, &atoms, "test", "run", args, 32, 32),
        Err(crate::JitCompileError::NonImmediateMfaArgument { index: 1 })
    ));
    assert!(matches!(
        crate::AotRuntimeEngine::new()
            .execute_beam_mfa_with_stats(&cs, &atoms, "test", "run", args, 32, 32),
        Err(crate::JitCompileError::NonImmediateMfaArgument { index: 1 })
    ));
}

#[test]
fn host_mfa_rejects_arity_above_u8_max_without_wrapping() {
    let beam = compile_beam_src(
        "mfa_arity_u8",
        "mfa_arity_u8.erl",
        "-module(mfa_arity_u8).\n-export([zero/0]).\nzero() -> ok.\n",
    );
    let atoms = AtomTable::with_bootstrap();
    let mut cs = CodeServer::new();
    let module = load_beam_module(&beam, &atoms).expect("load fixture");
    cs.register_module(module);

    let args = vec![RawWord::small(1); 256];
    let mut jit = JitEngine::new(false).expect("host JitEngine");

    let res = jit
        .execute_beam_mfa(&cs, &atoms, "mfa_arity_u8", "zero", &args, 64, 64)
        .expect("execute_beam_mfa");
    assert!(
        res.is_none(),
        "256 arguments must not wrap to arity 0 and match zero/0"
    );

    let (res, _) = jit
        .execute_tiered_mfa(&cs, &atoms, "mfa_arity_u8", "zero", &args, 64, 64)
        .expect("execute_tiered_mfa");
    assert!(
        res.is_none(),
        "256 arguments must not wrap to arity 0 in execute_tiered_mfa"
    );

    let (res, _) = crate::AotRuntimeEngine::new()
        .execute_beam_mfa_with_stats(&cs, &atoms, "mfa_arity_u8", "zero", &args, 64, 64)
        .expect("AotRuntimeEngine::execute_beam_mfa_with_stats");
    assert!(
        res.is_none(),
        "256 arguments must not wrap to arity 0 in AotRuntimeEngine"
    );
}

#[test]
fn not_admitted_display_distinguishes_rejection_reasons() {
    let empty = crate::JitCompileError::NotAdmitted { insns: 0 }.to_string();
    assert!(
        empty.contains("0 instructions") && !empty.contains("exceeds"),
        "empty rejection should not claim limit overflow: {empty}"
    );

    let instrumented = crate::JitCompileError::NotAdmitted { insns: 12 }.to_string();
    assert!(
        instrumented.contains("debug breakpoints or coverage") && !instrumented.contains("exceeds"),
        "small-unit rejection should not claim limit overflow: {instrumented}"
    );

    let oversized = crate::JitCompileError::NotAdmitted {
        insns: JIT_UNIT_INSN_LIMIT + 1,
    }
    .to_string();
    assert!(
        oversized.contains("exceeds"),
        "oversized rejection should report limit overflow: {oversized}"
    );
}

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-support/fixtures/otp")
        .join(format!("{name}.beam"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn compile_beam_src(tag: &str, filename: &str, src: &str) -> Vec<u8> {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("discover pinned OTP");
    otp.require_canonical_beam()
        .expect("canonical C BEAM installation");
    let erlc = otp.executable("erlc").expect("locate pinned erlc");
    let dir = std::env::temp_dir().join(format!("dreamvm_w3a_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let src_path = dir.join(filename);
    std::fs::write(&src_path, src).expect("write source");
    let output = dreamvm_test::toolchain::output_bounded(
        std::process::Command::new(&erlc)
            .arg("-o")
            .arg(&dir)
            .arg(&src_path),
        Duration::from_secs(15),
    );
    assert!(
        output.status.success(),
        "erlc failed on {filename}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stem = filename.rsplit_once('.').map_or(filename, |(s, _)| s);
    let beam = std::fs::read(dir.join(format!("{stem}.beam"))).expect("read beam");
    let _ = std::fs::remove_dir_all(&dir);
    beam
}

#[test]
fn large_modules_admit_and_compile_per_function() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut code_server = CodeServer::new();
    let mut ids = Vec::new();
    for name in ["lists", "unicode_util"] {
        let module = load_beam_module(&fixture(name), &atoms).expect("fixture loads");
        assert!(
            module.insns.len() > JIT_WHOLE_MODULE_INSN_LIMIT,
            "{name} should exceed whole-module threshold ({})",
            module.insns.len()
        );
        assert!(admits(&module), "{name} must be admitted per function");
        code_server.register_module(module);
        ids.push(
            code_server
                .active_id_of(atoms.intern(name))
                .expect("registered"),
        );
    }

    let mut jit = JitEngine::new(false).expect("host Cranelift");

    // Compile individual functions from `lists` (`> 6,000` insns) and `unicode_util` (`> 21,000` insns).
    for (name, mod_id) in [("lists", ids[0]), ("unicode_util", ids[1])] {
        let module = code_server.get_by_id(mod_id).expect("registered");
        let target_idx = (0..module.functions.len())
            .find(|&fi| admits_function(module, fi))
            .unwrap_or_else(|| panic!("{name} has at least one admitted function"));
        let (s, e) = module.function_pc_range(target_idx).expect("range");
        assert!(e - s <= JIT_UNIT_INSN_LIMIT);

        let compiled = jit
            .get_or_compile_function(&code_server, mod_id, target_idx)
            .unwrap_or_else(|err| panic!("{name}[{target_idx}] should compile: {err}"));
        assert!(compiled.code_len() > 0);
        let rx = module.func_jit_slots()[target_idx].rx_entry(Ordering::Acquire);
        assert_ne!(rx, 0, "{name}[{target_idx}] must publish non-zero RX entry");
        assert_eq!(
            module.func_jit_slots()[target_idx].state(Ordering::Acquire),
            JIT_STATE_READY
        );
        assert_eq!(
            module.module_rx_entry(Ordering::Acquire),
            0,
            "{name} compiles per function without whole-module publication"
        );
        assert_eq!(
            module.rx_entry_for_pc(module.functions[target_idx].entry_pc),
            rx
        );
        assert!(
            module
                .jit_keepalive_for_pc(module.functions[target_idx].entry_pc)
                .is_some()
        );
    }
}

#[test]
fn multi_scheduler_pool_tiers_up_oversized_module_and_cross_func_calls() {
    // Generate a real OTP 29 `.beam` module with `> 8,500` instructions (`> 8,192`) so it
    // compiles strictly per-function and exercises intra-module `BCall` + mutual tail-call
    // `BCallOnly` (`even/1 <-> odd/1` > 16 deep -> `RAW_KIND_MODULE_SWITCH` + in-place
    // `JitTurnCtx` reuse).
    let mut erl = String::from(
        "-module(w3a_oversized_cross).\n\
         -compile(export_all).\n\
         -compile(nowarn_export_all).\n\
         entry(N) -> even(N) + 1.\n\
         even(0) -> 1;\n\
         even(N) -> odd(N - 1).\n\
         odd(0) -> 0;\n\
         odd(N) -> even(N - 1).\n",
    );
    for i in 0..1_200 {
        erl.push_str(&format!(
            "pad_{i}(X) -> A = X + {i}, B = A * 3, C = B - {i}, {{A, B, C}}.\n"
        ));
    }
    let cross_beam = compile_beam_src("oversized_cross", "w3a_oversized_cross.erl", &erl);

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs_val = CodeServer::new();
    let cross_mod = load_beam_module(&cross_beam, &atoms).expect("cross module loads");
    assert!(
        cross_mod.insns.len() > 8_192,
        "w3a_oversized_cross must exceed 8,192 insns (got {})",
        cross_mod.insns.len()
    );
    cs_val.register_module(cross_mod);
    let cs = Arc::new(cs_val);

    // 1. Eager per-function `JitEngine` across 200 mutual tail calls (`>> 16` native depth cap).
    {
        let mut jit = JitEngine::new(false).expect("host Cranelift");
        let (res_even, _) = jit
            .execute_beam_mfa_with_stats(
                &cs,
                &atoms,
                "w3a_oversized_cross",
                "entry",
                &[RawWord::small(200)],
                256,
                256,
            )
            .expect("jit execute_beam_mfa even");
        assert!(matches!(
            res_even,
            Some(BeamExecResult::Ok { value, .. }) if value == RawWord::small(2)
        ));
        let (res_odd, _) = jit
            .execute_beam_mfa_with_stats(
                &cs,
                &atoms,
                "w3a_oversized_cross",
                "entry",
                &[RawWord::small(201)],
                256,
                256,
            )
            .expect("jit execute_beam_mfa odd");
        assert!(matches!(
            res_odd,
            Some(BeamExecResult::Ok { value, .. }) if value == RawWord::small(1)
        ));
    }

    // 2. `MultiSchedulerPool` + `SharedJitEngine` proving modules with `> 8,192` instructions
    //    (`unicode_util` > 21k insns AND `w3a_oversized_cross` > 8.5k insns) enter `custom_beam`,
    //    tier up per-function, and execute natively on OS worker threads.
    let mut cs2_val = CodeServer::new();
    cs2_val.register_module(load_beam_module(&cross_beam, &atoms).expect("cross reloads"));
    let unicode = load_beam_module(&fixture("unicode_util"), &atoms).expect("unicode_util loads");
    assert!(unicode.insns.len() > 8_192);
    cs2_val.register_module(unicode);
    let cs2 = Arc::new(cs2_val);

    let cross_mod_id = cs2
        .active_id_of(atoms.intern("w3a_oversized_cross"))
        .expect("registered");
    let unicode_mod_id = cs2
        .active_id_of(atoms.intern("unicode_util"))
        .expect("registered");

    let shared_jit = SharedJitEngine::new(false).expect("shared jit");
    let mut pool = MultiSchedulerPool::new(2, Arc::clone(&cs2), Arc::clone(&atoms), 4_000);
    pool.set_custom_beam_factory(Some(shared_jit.custom_beam_factory(4_000)));

    let mut cross_pids = Vec::new();
    let mut uni_pids = Vec::new();
    for i in 0..48i64 {
        cross_pids.push((
            i,
            pool.spawn_beam_mfa(
                "w3a_oversized_cross",
                "entry",
                &[DetachedTerm::immediate(RawWord::small(100 + (i & 1)))],
            ),
        ));
        uni_pids.push(pool.spawn_beam_mfa(
            "unicode_util",
            "lookup",
            &[DetachedTerm::immediate(RawWord::small(97))],
        ));
    }
    assert!(
        pool.wait_until_idle(Duration::from_secs(10)),
        "MultiSchedulerPool warmup wave must settle"
    );
    assert!(
        shared_jit.compiled_module_count() > 0,
        "SharedJitEngine must compile hot functions from > 8,192-insn modules"
    );

    let cross_m = cs2.get_by_id(cross_mod_id).expect("cross mod");
    let uni_m = cs2.get_by_id(unicode_mod_id).expect("unicode_util mod");
    let entry_pc = cross_m.exports[&(atoms.intern("entry"), 1)];
    let even_pc = cross_m.exports[&(atoms.intern("even"), 1)];
    let odd_pc = cross_m.exports[&(atoms.intern("odd"), 1)];
    let lookup_pc = uni_m.exports[&(atoms.intern("lookup"), 1)];
    assert_ne!(
        cross_m.rx_entry_for_pc(entry_pc),
        0,
        "entry/1 must publish native RX entry"
    );
    assert_ne!(
        cross_m.rx_entry_for_pc(even_pc),
        0,
        "even/1 must publish native RX entry"
    );
    assert_ne!(
        cross_m.rx_entry_for_pc(odd_pc),
        0,
        "odd/1 must publish native RX entry"
    );
    assert_ne!(
        uni_m.rx_entry_for_pc(lookup_pc),
        0,
        "unicode_util:lookup/1 (> 21k-insn module) must publish native RX entry on MultiSchedulerPool"
    );

    // Run a second wave directly through published native RX entries and verify exact results.
    let mut wave2_pids = Vec::new();
    for i in 0..16i64 {
        wave2_pids.push((
            i,
            pool.spawn_beam_mfa(
                "w3a_oversized_cross",
                "entry",
                &[DetachedTerm::immediate(RawWord::small(200 + (i & 1)))],
            ),
        ));
    }
    assert!(
        pool.wait_until_idle(Duration::from_secs(10)),
        "MultiSchedulerPool native wave must settle"
    );

    for (i, pid) in cross_pids.into_iter().chain(wave2_pids) {
        let expected = if (i & 1) == 0 { 2 } else { 1 };
        let got = match pool
            .completed_record(pid)
            .expect("completed record")
            .normal_return
            .expect("normal return")
        {
            DetachedTerm::Immediate(w) => w.as_small().expect("small"),
            other => panic!("unexpected return: {other:?}"),
        };
        assert_eq!(got, expected);
    }
    for pid in uni_pids {
        let rec = pool.completed_record(pid).expect("unicode_util record");
        assert!(
            rec.normal_return.is_some(),
            "unicode_util:lookup($a) must succeed cleanly"
        );
    }
    pool.shutdown_and_join();
}

#[test]
fn has_map_fields_and_partial_get_map_elements_jit_matches_interp() {
    let asm = r#"{module, w3a_map_ops}.
{exports, [{has_atom,1},{has_int,1},{get_partial,2},{lit_atom_map,0},{get_atom_pair,1}]}.
{attributes, []}.
{labels, 15}.

{function, has_atom, 1, 2}.
  {label,1}.
    {func_info,{atom,w3a_map_ops},{atom,has_atom},1}.
  {label,2}.
    {test,is_map,{f,3},[{x,0}]}.
    {test,has_map_fields,{f,3},{x,0},{list,[{atom,ka},{atom,kb}]}}.
    {move,{integer,1},{x,0}}.
    return.
  {label,3}.
    {move,{integer,0},{x,0}}.
    return.

{function, has_int, 1, 5}.
  {label,4}.
    {func_info,{atom,w3a_map_ops},{atom,has_int},1}.
  {label,5}.
    {test,is_map,{f,6},[{x,0}]}.
    {test,has_map_fields,{f,6},{x,0},{list,[{integer,1},{integer,2}]}}.
    {move,{integer,1},{x,0}}.
    return.
  {label,6}.
    {move,{integer,0},{x,0}}.
    return.

{function, get_partial, 2, 8}.
  {label,7}.
    {func_info,{atom,w3a_map_ops},{atom,get_partial},2}.
  {label,8}.
    {test,is_map,{f,9},[{x,0}]}.
    {get_map_elements,{f,9},{tr,{x,0},{t_map,any,any}},{list,[{integer,1},{x,1},{integer,999},{x,2}]}}.
    {move,{x,2},{x,0}}.
    return.
  {label,9}.
    {move,{x,1},{x,0}}.
    return.

{function, lit_atom_map, 0, 11}.
  {label,10}.
    {func_info,{atom,w3a_map_ops},{atom,lit_atom_map},0}.
  {label,11}.
    {put_map_assoc,{f,0},{literal,#{}},{x,0},0,{list,[{atom,ka},{integer,10},{atom,kb},{integer,20}]}}.
    return.

{function, get_atom_pair, 1, 13}.
  {label,12}.
    {func_info,{atom,w3a_map_ops},{atom,get_atom_pair},1}.
  {label,13}.
    {test,is_map,{f,14},[{x,0}]}.
    {get_map_elements,{f,14},{tr,{x,0},{t_map,any,any}},{list,[{atom,ka},{x,1},{atom,kb},{x,2}]}}.
    {gc_bif,'+',{f,0},3,[{x,1},{x,2}],{x,0}}.
    return.
  {label,14}.
    {move,{integer,-1},{x,0}}.
    return.
"#;
    let beam = compile_beam_src("map_ops", "w3a_map_ops.S", asm);

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    let loaded = load_beam_module(&beam, &atoms).expect("load w3a_map_ops");
    let mod_atom = loaded.name_atom;
    cs.register_module(loaded);
    let _ = cs.global_literals();
    let mod_id = cs.active_id_of(mod_atom).expect("registered");
    let fn_has_atom = atoms.intern("has_atom");
    let fn_has_int = atoms.intern("has_int");
    let fn_get_partial = atoms.intern("get_partial");
    let fn_lit_atom_map = atoms.intern("lit_atom_map");
    let fn_get_atom_pair = atoms.intern("get_atom_pair");
    let k_a = RawWord::atom(atoms.intern("ka"));
    let k_b = RawWord::atom(atoms.intern("kb"));
    let mut jit = JitEngine::new(false).expect("jit");

    let run_both = |jit: &mut JitEngine,
                    fn_atom: u32,
                    arity: u8,
                    build_args: &dyn Fn(&mut dreamvm_core_heap::RegionOwner) -> Vec<RawWord>|
     -> (RawWord, u64) {
        let entry_pc = cs.get_by_id(mod_id).unwrap().exports[&(fn_atom, arity)];
        let mut actor_i = dreamvm_core_actor::Actor::new_beam(
            RawWord::pid(1, 1),
            Arc::clone(cs.get_arc_by_id(mod_id).unwrap()),
            256,
            256,
        );
        actor_i.exec.heap.refresh_literals(cs.literal_pool());
        actor_i.hot.pc = entry_pc;
        let args_i = build_args(&mut actor_i.exec.heap);
        for (idx, w) in args_i.iter().enumerate() {
            actor_i.hot.x[idx] = *w;
        }
        actor_i.hot.reds = 1_000;
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; dreamvm_core_code::NUM_F_REGS];
        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let interp_val = {
            let ExecutionHome::Beam(beam) = &mut actor_i.exec.home else {
                unreachable!()
            };
            beam.active_mod_id = mod_id;
            let x_window = xregs.load(&actor_i.hot.x, &actor_i.exec.x_ext);
            let mut active_id = mod_id;
            let mut env = InterpTurnEnv {
                raising_bif: None,
                self_pid: actor_i.hot.pid,
                regs: xregs.regs(),
                x_window,
                fregs: &mut fregs,
                pc: &mut actor_i.hot.pc,
                reductions_left: &mut actor_i.hot.reds,
                msg_head: &mut actor_i.hot.msg_head,
                save_cursor: &mut actor_i.hot.save_cursor,
                prio_save_cursor: &mut actor_i.hot.prio_save_cursor,
                heap: &mut actor_i.exec.heap,
                gc_reductions: &mut actor_i.exec.gc_reductions,
                mailbox: &mut actor_i.exec.mailbox,
                cold_suspended: &mut actor_i.exec.cold_suspended,
                call_frames: &mut beam.call_frames,
                catch_frames: &mut beam.catch_frames,
                saved_words: &mut beam.saved_words,
                young_stack_watermark: &mut beam.young_stack_watermark,
                ic_table: &mut beam.ic_table,
                module: cs.get_by_id(mod_id).unwrap(),
                active_mod_id: &mut active_id,
                code_server: Some(&cs),
                atoms: Some(&atoms),
                timer_wheel: &mut wheel,
                outbox: &mut outbox,
            };
            let out = run_turn(&mut env);
            match out.view() {
                dreamvm_core_actor::TurnOutcomeView::Completed(v) => v,
                other => panic!("interp unexpected outcome: {other:?}"),
            }
        };

        // Run JIT twice on the same actor/ic_table to exercise BOTH cold IC miss and warm IC hit!
        let mut actor_j = dreamvm_core_actor::Actor::new_beam(
            RawWord::pid(2, 1),
            Arc::clone(cs.get_arc_by_id(mod_id).unwrap()),
            256,
            256,
        );
        actor_j.exec.heap.refresh_literals(cs.literal_pool());
        if let ExecutionHome::Beam(beam) = &mut actor_j.exec.home {
            beam.active_mod_id = mod_id;
        }
        let args_j = build_args(&mut actor_j.exec.heap);
        let compiled = jit
            .get_or_compile(&cs, mod_id)
            .expect("compile map ops module");
        let mut jit_val = RawWord::nil();
        let mut second_callouts = 0u64;
        for iter in 0..2 {
            actor_j.hot.pc = entry_pc;
            actor_j.hot.reds = 1_000;
            actor_j.hot.young_top = actor_j.exec.heap.young_top as u32;
            actor_j.hot.young_limit = actor_j.exec.heap.young_alloc_limit() as u32;
            actor_j.hot.y_top = 0;
            for (idx, w) in args_j.iter().enumerate() {
                actor_j.hot.x[idx] = *w;
            }
            let _ = xregs.load(&actor_j.hot.x, &actor_j.exec.x_ext);
            let mut ctx = crate::helpers::JitTurnCtx::new(crate::helpers::JitRustEnv {
                exec: &mut actor_j.exec,
                module: cs.get_by_id(mod_id).unwrap(),
                active_mod_id: mod_id,
                code_server: Some(&cs),
                atoms: Some(&atoms),
                timer_wheel: &mut wheel,
                outbox: &mut outbox,
                xregs: &mut xregs,
                fregs: &mut fregs,
                kernel: None,
                callout_count: 0,
            });
            let pair = compiled
                .artifact
                .enter_jit_module(&mut actor_j.hot, &mut ctx)
                .expect("enter jit");
            ctx.sync_native_depths_into_exec(&actor_j.hot);
            if iter == 1 {
                second_callouts = ctx.rust_env.callout_count;
            }
            assert_eq!(pair.kind, 0, "expected Completed");
            jit_val = RawWord(pair.payload);
        }
        assert_eq!(jit_val, interp_val, "JIT vs interp mismatch");
        (jit_val, second_callouts)
    };

    // Literal-keyed FlatMap (`SPACE_LITERAL` key tuple): iter 1 MUST hit inline `MapKeyIC` with 0 callouts!
    let build_lit_map = |heap: &mut dreamvm_core_heap::RegionOwner| -> Vec<RawWord> {
        heap.refresh_literals(cs.literal_pool());
        let mut actor_m = dreamvm_core_actor::Actor::new_beam(
            RawWord::pid(3, 1),
            Arc::clone(cs.get_arc_by_id(mod_id).unwrap()),
            256,
            256,
        );
        actor_m.exec.heap.refresh_literals(cs.literal_pool());
        actor_m.hot.pc = cs.get_by_id(mod_id).unwrap().exports[&(fn_lit_atom_map, 0)];
        actor_m.hot.reds = 100;
        let mut xr = XRegFile::new();
        let mut fr = [0.0f64; dreamvm_core_code::NUM_F_REGS];
        let mut wh = LocalTimerWheel::new(0);
        let mut ob = Vec::new();
        let ExecutionHome::Beam(beam) = &mut actor_m.exec.home else {
            unreachable!()
        };
        let xw = xr.load(&actor_m.hot.x, &actor_m.exec.x_ext);
        let mut aid = mod_id;
        let mut env = InterpTurnEnv {
            raising_bif: None,
            self_pid: actor_m.hot.pid,
            regs: xr.regs(),
            x_window: xw,
            fregs: &mut fr,
            pc: &mut actor_m.hot.pc,
            reductions_left: &mut actor_m.hot.reds,
            msg_head: &mut actor_m.hot.msg_head,
            save_cursor: &mut actor_m.hot.save_cursor,
            prio_save_cursor: &mut actor_m.hot.prio_save_cursor,
            heap,
            gc_reductions: &mut actor_m.exec.gc_reductions,
            mailbox: &mut actor_m.exec.mailbox,
            cold_suspended: &mut actor_m.exec.cold_suspended,
            call_frames: &mut beam.call_frames,
            catch_frames: &mut beam.catch_frames,
            saved_words: &mut beam.saved_words,
            young_stack_watermark: &mut beam.young_stack_watermark,
            ic_table: &mut beam.ic_table,
            module: cs.get_by_id(mod_id).unwrap(),
            active_mod_id: &mut aid,
            code_server: Some(&cs),
            atoms: Some(&atoms),
            timer_wheel: &mut wh,
            outbox: &mut ob,
        };
        match run_turn(&mut env).view() {
            dreamvm_core_actor::TurnOutcomeView::Completed(v) => vec![v],
            other => panic!("lit_atom_map unexpected: {other:?}"),
        }
    };
    let (r, callouts_has) = run_both(&mut jit, fn_has_atom, 1, &build_lit_map);
    assert_eq!(r, RawWord::small(1));
    assert_eq!(
        callouts_has, 0,
        "warm BHasMapFields MapKeyIC hit must execute inline with 0 helper callouts"
    );
    let (r, callouts_get) = run_both(&mut jit, fn_get_atom_pair, 1, &build_lit_map);
    assert_eq!(r, RawWord::small(30));
    assert_eq!(
        callouts_get, 0,
        "warm BGetMapElements MapKeyIC hit must execute inline with 0 helper callouts"
    );

    // Young-keyed FlatMap with both atom keys -> 1
    let (r, _) = run_both(&mut jit, fn_has_atom, 1, &|heap| {
        let m = heap
            .with_heap_mut(|h| {
                dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
                    h,
                    &[(k_a, RawWord::small(10)), (k_b, RawWord::small(20))],
                )
            })
            .unwrap()
            .0
            .unwrap();
        vec![m]
    });
    assert_eq!(r, RawWord::small(1));

    // FlatMap missing one atom key -> 0
    let (r, _) = run_both(&mut jit, fn_has_atom, 1, &|heap| {
        let m = heap
            .with_heap_mut(|h| {
                dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(h, &[(k_a, RawWord::small(10))])
            })
            .unwrap()
            .0
            .unwrap();
        vec![m]
    });
    assert_eq!(r, RawWord::small(0));

    // HAMT (> 32 keys) with both atom keys -> 1
    let (r, _) = run_both(&mut jit, fn_has_atom, 1, &|heap| {
        let mut pairs = Vec::with_capacity(40);
        pairs.push((k_a, RawWord::small(10)));
        pairs.push((k_b, RawWord::small(20)));
        for i in 0..38i64 {
            pairs.push((RawWord::small(100 + i), RawWord::small(i)));
        }
        let m = heap
            .with_heap_mut(|h| dreamvm_core_heap::hamt::alloc_hamt_from_pairs(h, &pairs))
            .unwrap()
            .0;
        vec![m]
    });
    assert_eq!(r, RawWord::small(1));

    // Non-map immediate -> 0
    let (r, _) = run_both(&mut jit, fn_has_atom, 1, &|_| vec![RawWord::small(7)]);
    assert_eq!(r, RawWord::small(0));

    // Integer-key `BHasMapFields` hit & miss
    let (r, _) = run_both(&mut jit, fn_has_int, 1, &|heap| {
        let m = heap
            .with_heap_mut(|h| {
                dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
                    h,
                    &[
                        (RawWord::small(1), RawWord::small(11)),
                        (RawWord::small(2), RawWord::small(22)),
                    ],
                )
            })
            .unwrap()
            .0
            .unwrap();
        vec![m]
    });
    assert_eq!(r, RawWord::small(1));

    let (r, _) = run_both(&mut jit, fn_has_int, 1, &|heap| {
        let m = heap
            .with_heap_mut(|h| {
                dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
                    h,
                    &[(RawWord::small(1), RawWord::small(11))],
                )
            })
            .unwrap()
            .0
            .unwrap();
        vec![m]
    });
    assert_eq!(r, RawWord::small(0));

    // Multi-key non-atom `BGetMapElements` partial write: key 1 (`42`) matches, key 999 misses ->
    // `X1` must hold `42` (not initial `99`) at `fail_pc` in BOTH interpreter and JIT!
    let (r, _) = run_both(&mut jit, fn_get_partial, 2, &|heap| {
        let m = heap
            .with_heap_mut(|h| {
                dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
                    h,
                    &[(RawWord::small(1), RawWord::small(42))],
                )
            })
            .unwrap()
            .0
            .unwrap();
        vec![m, RawWord::small(99)]
    });
    assert_eq!(r, RawWord::small(42));
}

#[test]
fn multi_scheduler_gen_server_call_selective_receive_jit() {
    let src = r#"-module(w3a_sel_recv).
-export([run/1, server/0]).

server() ->
    receive
        {{call, Alias}, N} ->
            Alias ! {reply, N + 1},
            server();
        stop ->
            ok
    end.

run(Count) ->
    Srv = spawn(?MODULE, server, []),
    self() ! noise_1,
    self() ! noise_2,
    Sum = call_loop(Srv, Count, 0),
    Srv ! stop,
    BadMon = try erlang:monitor(process, Srv, [bogus_opt]) catch error:badarg -> ok end,
    BadDem = try erlang:demonitor(make_ref(), [bogus_opt]) catch error:badarg -> ok end,
    BadAli = try erlang:alias([bogus_opt]) catch error:badarg -> ok end,
    A = erlang:alias([reply]),
    true = erlang:unalias(A),
    {Sum, BadMon, BadDem, BadAli}.

call_loop(_Srv, 0, Acc) ->
    Acc;
call_loop(Srv, N, Acc) ->
    Mref = erlang:monitor(process, Srv, [{alias, reply_demonitor}]),
    Srv ! {{call, Mref}, N},
    Val = receive
        {reply, V} -> V;
        {'DOWN', Mref, process, Srv, Reason} -> error(Reason)
    after 5000 ->
        error(timeout)
    end,
    _ = erlang:demonitor(Mref, [flush, info]),
    call_loop(Srv, N - 1, Acc + Val).
"#;
    let beam_bytes = compile_beam_src("sel_recv", "w3a_sel_recv.erl", src);

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs_val = CodeServer::new();
    cs_val.register_module(load_beam_module(&beam_bytes, &atoms).expect("load beam"));
    let cs = Arc::new(cs_val);

    let shared_jit = SharedJitEngine::new(false).expect("shared jit");
    let mut pool = MultiSchedulerPool::new(4, Arc::clone(&cs), Arc::clone(&atoms), 4_000);
    pool.set_custom_beam_factory(Some(shared_jit.custom_beam_factory(4_000)));

    let count = 64i64;
    let pid = pool.spawn_beam_mfa(
        "w3a_sel_recv",
        "run",
        &[DetachedTerm::immediate(RawWord::small(count))],
    );
    assert!(
        pool.wait_until_idle(Duration::from_secs(10)),
        "selective receive JIT test must complete"
    );
    assert!(
        shared_jit.compiled_module_count() > 0,
        "w3a_sel_recv must compile and run natively via SharedJitEngine"
    );
    let rec = pool.completed_record(pid).expect("completed record");
    let ret = rec.normal_return.expect("normal return");
    let expected_sum = count * (count + 1) / 2 + count;
    let ok_atom = RawWord::atom(atoms.intern("ok"));
    let mut heap = dreamvm_core_heap::RegionOwner::with_capacity(256, 256);
    let w = ret.materialize_into(&mut heap);
    let elems = heap
        .with_turn_read(w, |read, bw| {
            let arity = read.tuple_arity(bw)?;
            if arity != 4 {
                return None;
            }
            Some([
                read.tuple_element_1based(bw, 1)?.raw(),
                read.tuple_element_1based(bw, 2)?.raw(),
                read.tuple_element_1based(bw, 3)?.raw(),
                read.tuple_element_1based(bw, 4)?.raw(),
            ])
        })
        .flatten()
        .expect("4-tuple result");
    assert_eq!(elems[0], RawWord::small(expected_sum));
    assert_eq!(elems[1], ok_atom);
    assert_eq!(elems[2], ok_atom);
    assert_eq!(elems[3], ok_atom);
    pool.shutdown_and_join();
}
