//! Compiled code belongs to one module instance and surface, and every tier-up claim
//! ends: published, refused, or released to be claimed again.

#![forbid(unsafe_code)]

use core::sync::atomic::Ordering;

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{
    JIT_STATE_COMPILING, JIT_STATE_REFUSED, JIT_WARMUP_THRESHOLD, WHOLE_MODULE_COMPILING,
    WHOLE_MODULE_IDLE, WHOLE_MODULE_READY, WHOLE_MODULE_REFUSED,
};

use super::*;
use crate::module_admission::fixture;

/// A code server with one module `small`, which compiles as a whole.
fn small_module() -> (CodeServer, u32) {
    let mut cs = CodeServer::new();
    let atom = dreamvm_core_word::ATOM_OK;
    let mut module = CodeModule::new(atom, &[Insn::ret(0)], [], &[], 0);
    module.exports.insert((atom, 1), 0);
    cs.register_module(module);
    let id = cs.active_id_of(atom).expect("registered");
    (cs, id)
}

/// A code server with the `unicode_util` module, which compiles per function, and the entry pc
/// of a function too large for the fast lane.
fn large_function() -> (CodeServer, u32, u32) {
    let atoms = AtomTable::with_bootstrap();
    let mut cs = CodeServer::new();
    let module = load_beam_module(&fixture("unicode_util"), &atoms).expect("load");
    let pc = (0..module.functions.len())
        .find(|&fi| {
            module
                .function_pc_range(fi)
                .is_some_and(|(s, e)| (JIT_WHOLE_MODULE_LIMIT + 1..2_000).contains(&(e - s)))
        })
        .map(|fi| module.functions[fi].entry_pc)
        .expect("a large function");
    let name = module.name_atom;
    cs.register_module(module);
    let id = cs.active_id_of(name).expect("registered");
    (cs, id, pc)
}

fn warm(module: &CodeModule, pc: u32) {
    for _ in 0..1_000 {
        module.note_warmup_call(pc);
    }
}

fn claim(cs: &CodeServer, id: u32, pc: u32) -> JitClaimToken {
    let module = cs.get_arc_by_id(id).expect("module");
    warm(module, pc);
    module.try_claim_tierup(pc).expect("claimable")
}

fn job(cs: &CodeServer, id: u32, pc: u32) -> CompileJob {
    let token = claim(cs, id, pc);
    let unit_insns = match token.claim() {
        JitTierClaim::WholeModule => token.module().insns.len(),
        JitTierClaim::Function(fi) => {
            let (start, end) = token.module().function_pc_range(fi).expect("range");
            end - start
        }
    };
    CompileJob {
        mod_id: id,
        token,
        unit_insns,
        literals: cs.global_literals(),
        sandbox_surface: SandboxSurface::TrustedNode,
    }
}

fn whole_claim(cs: &CodeServer, id: u32) -> u8 {
    cs.get_by_id(id)
        .expect("module")
        .whole_module_claim(Ordering::Acquire)
}

/// Counts a worker that `spawn_worker_thread` then fails to start: no address space
/// holds its stack.
fn fail_to_spawn(engine: &SharedJitEngine, fast_lane_only: bool) {
    {
        let mut st = engine.compiles.state.lock().unwrap();
        st.live_workers += 1;
        if fast_lane_only {
            st.spawned_fast = true;
        } else {
            st.spawned_general += 1;
        }
    }
    engine.spawn_worker_thread("unstartable".to_owned(), fast_lane_only, 1 << 50);
}

#[test]
fn copied_code_servers_do_not_share_compiled_code() {
    let (original, id) = small_module();
    let mut jit = JitEngine::new(false).expect("host JIT");
    let trusted_code = jit.get_or_compile(&original, id).expect("compile");
    // The copy replaces the published module; both share the new surface.
    let mut copy = original.clone();
    copy.set_sandbox_surface_mut(SandboxSurface::PureScript);
    let instance = |cs: &CodeServer| cs.get_by_id(id).expect("module").instance_id();
    assert_ne!(instance(&original), instance(&copy));

    let copy_code = jit.get_or_compile(&copy, id).expect("compile");
    assert_eq!(copy_code.sandbox_surface, SandboxSurface::PureScript);
    assert!(Arc::ptr_eq(
        &jit.get_or_compile(&copy, id).unwrap(),
        &copy_code
    ));
    // The original keeps its code, which the new surface no longer admits.
    assert!(is_unpublished(jit.get_or_compile(&original, id)));
    for (cs, code) in [(&original, &trusted_code), (&copy, &copy_code)] {
        let key = (instance(cs), code.sandbox_surface);
        assert!(Arc::ptr_eq(&jit.cache.compiled_by_id[&key], code));
    }
    assert_eq!(jit.cache.compiled_by_id.len(), 2);
    assert_eq!(jit.compiled_module_count(), 2);
}

fn is_unpublished(compiled: Result<Arc<CompiledModule>, JitCompileError>) -> bool {
    matches!(compiled, Err(JitCompileError::NotPublished))
}

#[test]
fn code_compiled_before_a_clear_is_neither_cached_nor_returned() {
    let mut jit = JitEngine::new(false).expect("host JIT");
    let compiler = Arc::clone(&jit.compiler);
    let (small, small_id) = small_module();
    let (large, large_id, pc) = large_function();

    let module = small.get_arc_by_id(small_id).unwrap();
    let stale = module.jit_epoch();
    module.clear_jit_entries_and_ics();
    let lost = jit.get_or_compile_module_with(small_id, module, stale, &compiler, None, None);
    assert!(is_unpublished(lost));
    assert_eq!(module.rx_entry_for_pc(0), 0);

    let module = large.get_arc_by_id(large_id).unwrap();
    let func = module.func_slot_index_containing_pc(pc).unwrap();
    let stale = module.jit_epoch();
    module.clear_jit_entries_and_ics();
    let literals = large.global_literals();
    let lost = jit.get_or_compile_func_module_with(
        large_id,
        module,
        stale,
        func,
        &compiler,
        None,
        Some(&literals),
    );
    assert!(is_unpublished(lost));
    assert_eq!(module.rx_entry_for_pc(pc), 0);

    assert_eq!(jit.compiled_module_count(), 0);
    assert_eq!(jit.compiled_function_count(), 0);
    // Both units can still be compiled at the current epoch.
    jit.get_or_compile(&small, small_id).expect("compile");
    jit.get_or_compile_for_pc(&large, large_id, pc)
        .expect("compile");
}

#[test]
fn a_module_with_retired_code_is_interpreted() {
    let (cs, id) = small_module();
    let atoms = AtomTable::with_bootstrap();
    let mut jit = JitEngine::new(false).expect("host JIT");
    let mut native_turns = || {
        let args = [RawWord::small(7)];
        let (result, stats) = jit
            .execute_beam_mfa_with_stats(&cs, &atoms, "ok", "ok", &args, 128, 0)
            .expect("run");
        assert!(matches!(
            result,
            Some(BeamExecResult::Ok { value, .. }) if value == args[0]
        ));
        stats.native_turns
    };
    assert_eq!(native_turns(), 1);
    cs.get_by_id(id).unwrap().clear_jit_entries_and_ics();
    assert_eq!(native_turns(), 0);
}

#[test]
fn a_function_that_loses_to_its_module_returns_the_modules_code() {
    let (cs, id) = small_module();
    let module = cs.get_arc_by_id(id).unwrap();
    let mut jit = JitEngine::new(false).expect("host JIT");
    let epoch = module.jit_epoch();
    let late = jit
        .compiler
        .compile_function_with_context(module, 0, None, None)
        .expect("compile");
    let whole = jit.get_or_compile(&cs, id).expect("compile");

    let current = jit.publish_unit(id, module, epoch, Some(0), late);
    assert!(Arc::ptr_eq(&current.unwrap(), &whole));
    assert_eq!(jit.compiled_function_count(), 0);
    assert!(Arc::ptr_eq(jit.compiled_module(id).unwrap(), &whole));
}

#[test]
fn a_module_that_loses_to_its_function_runs_the_functions_code() {
    let (cs, id) = small_module();
    let module = cs.get_arc_by_id(id).unwrap();
    let mut jit = JitEngine::new(false).expect("host JIT");
    let epoch = module.jit_epoch();
    let late = jit
        .compiler
        .compile_module_with_context(module, None, None)
        .expect("compile");
    let function = jit.get_or_compile_function(&cs, id, 0).expect("compile");

    assert!(is_unpublished(
        jit.publish_unit(id, module, epoch, None, late)
    ));
    assert!(is_unpublished(jit.get_or_compile(&cs, id)));
    let current = jit.get_or_compile_for_pc(&cs, id, 0).expect("published");
    assert!(Arc::ptr_eq(&current, &function));
    assert!(jit.cache.compiled_by_id.is_empty());
}

#[test]
fn a_stale_refusal_keeps_the_next_claim() {
    let (cs, id, pc) = large_function();
    let module = cs.get_arc_by_id(id).unwrap();
    let func = module.func_slot_index_containing_pc(pc).unwrap();
    let state = || module.func_jit_slots()[func].state(Ordering::Acquire);
    let stale = module.jit_epoch();
    module.clear_jit_entries_and_ics();
    let current = claim(&cs, id, pc);
    assert_eq!(state(), JIT_STATE_COMPILING);

    module.mark_func_jit_refused(stale, func);
    assert_eq!(state(), JIT_STATE_COMPILING);
    module.mark_func_jit_refused(current.epoch(), func);
    assert_eq!(state(), JIT_STATE_REFUSED);
}

#[test]
fn the_caches_drop_code_of_dead_modules() {
    let mut jit = JitEngine::new(false).expect("host JIT");
    jit.cache.instances.sweep_at = 4;
    let (kept, id) = small_module();
    jit.get_or_compile(&kept, id).expect("compile");
    let kept_key = (
        kept.get_by_id(id).unwrap().instance_id(),
        SandboxSurface::TrustedNode,
    );
    {
        // Two instances share one artifact, which therefore never looks unused.
        let (original, id) = small_module();
        let artifact = jit.get_or_compile(&original, id).expect("compile");
        let mut copy = CodeServer::new();
        copy.register_module(original.get_by_id(id).unwrap().clone_with_fresh_ics());
        let shared = jit.get_or_compile(&copy, id).expect("compile");
        assert!(Arc::ptr_eq(&artifact, &shared));
        assert_eq!(jit.compiled_module_count(), 3);
    }
    let (last, last_id) = small_module();
    jit.get_or_compile(&last, last_id).expect("compile");
    assert_eq!(jit.compiled_module_count(), 2);
    assert_eq!(jit.cache.compiled_by_id.len(), 2);
    assert!(jit.cache.compiled_by_id.contains_key(&kept_key));
}

#[test]
fn the_function_cache_drops_code_of_dead_modules() {
    let mut jit = JitEngine::new(false).expect("host JIT");
    jit.cache.instances.sweep_at = 2;
    {
        let (dead, id, pc) = large_function();
        jit.get_or_compile_for_pc(&dead, id, pc).expect("compile");
    }
    assert_eq!(jit.compiled_function_count(), 1);
    let (kept, id) = small_module();
    jit.get_or_compile(&kept, id).expect("compile");
    assert_eq!(jit.compiled_function_count(), 0);
    assert_eq!(jit.compiled_module_count(), 1);
}

#[test]
fn one_thread_claims_a_whole_module_and_a_dropped_claim_returns() {
    let (cs, id) = small_module();
    let module = cs.get_arc_by_id(id).unwrap();
    warm(module, 0);
    let tokens: Vec<_> = std::thread::scope(|scope| {
        let claims: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| module.try_claim_tierup(0)))
            .collect();
        claims
            .into_iter()
            .filter_map(|claim| claim.join().unwrap())
            .collect()
    });
    assert_eq!(tokens.len(), 1);
    assert_eq!(whole_claim(&cs, id), WHOLE_MODULE_COMPILING);
    drop(tokens);
    assert_eq!(whole_claim(&cs, id), WHOLE_MODULE_IDLE);
    claim(&cs, id, 0).finish();
    assert_eq!(whole_claim(&cs, id), WHOLE_MODULE_REFUSED);
    assert!(module.try_claim_tierup(0).is_none());
}

#[test]
fn an_invalidated_claim_neither_publishes_nor_settles_the_next_one() {
    let (cs, id) = small_module();
    let stale = claim(&cs, id, 0);
    cs.get_by_id(id).unwrap().clear_jit_entries_and_ics();
    let current = claim(&cs, id, 0);
    let code = Arc::new(
        JitCompiler::new_host(false)
            .unwrap()
            .compile_module_with_context(stale.module(), None, None)
            .expect("compile"),
    );
    assert!(!code.publish_module(stale.module(), stale.epoch()).unwrap());
    stale.finish();
    assert_eq!(whole_claim(&cs, id), WHOLE_MODULE_COMPILING);
    assert!(
        code.publish_module(current.module(), current.epoch())
            .unwrap()
    );
    assert_eq!(whole_claim(&cs, id), WHOLE_MODULE_READY);
}

#[test]
fn a_publication_loser_keeps_the_winners_code() {
    let (cs, id) = small_module();
    let engine = SharedJitEngine::new(false).expect("host JIT");
    let late = job(&cs, id, 0);
    let module = cs.get_by_id(id).unwrap();
    let winner = JitEngine::new(false)
        .unwrap()
        .get_or_compile(&cs, id)
        .expect("compile");
    assert_eq!(whole_claim(&cs, id), WHOLE_MODULE_READY);

    let loser = Arc::new(
        engine
            .compiler
            .compile_module_with_context(module, None, None)
            .expect("compile"),
    );
    assert!(
        !loser
            .publish_module(module, module.jit_epoch())
            .expect("entry address")
    );
    execute_background_compile_job(&engine.inner, Some(&engine.compiler), late);
    assert_eq!(whole_claim(&cs, id), WHOLE_MODULE_READY);
    let published = crate::runtime::published_module(module).expect("published");
    assert!(Arc::ptr_eq(&published, &winner));
    let other = JitEngine::new(false).unwrap().get_or_compile(&cs, id);
    assert!(Arc::ptr_eq(&other.unwrap(), &winner));
}

#[test]
fn a_job_without_a_compiler_for_its_surface_is_refused() {
    let engine = SharedJitEngine::new(false).expect("host JIT");
    let (cs, id) = small_module();
    execute_background_compile_job(&engine.inner, None, job(&cs, id, 0));
    assert_eq!(whole_claim(&cs, id), WHOLE_MODULE_REFUSED);
    assert_eq!(
        cs.get_by_id(id).unwrap().module_rx_entry(Ordering::Acquire),
        0
    );

    let (cs, id, pc) = large_function();
    let module = cs.get_by_id(id).unwrap();
    let slot = module.func_slot_index_containing_pc(pc).unwrap();
    execute_background_compile_job(&engine.inner, None, job(&cs, id, pc));
    assert_eq!(
        module.func_jit_slots()[slot].state(Ordering::Acquire),
        JIT_STATE_REFUSED
    );
}

#[test]
fn queue_shutdown_releases_queued_claims() {
    let (cs, id) = small_module();
    let engine = SharedJitEngine::new(false).expect("host JIT");
    let queued = job(&cs, id, 0);
    engine.compiles.state.lock().unwrap().jobs.push_back(queued);
    drop(engine);
    assert_eq!(whole_claim(&cs, id), WHOLE_MODULE_IDLE);
}

#[test]
fn the_queue_hands_out_the_newest_job_of_the_smallest_size_class() {
    let engine = SharedJitEngine::new(false).expect("host JIT");
    // Queue order, oldest first, with the size each job claims.
    let sizes = [
        JIT_WHOLE_MODULE_LIMIT + 1,
        256,
        JIT_WHOLE_MODULE_LIMIT,
        1,
        JIT_WHOLE_MODULE_LIMIT + 2,
        257,
    ];
    // Each claim needs its own module.
    let modules: Vec<_> = sizes.iter().map(|_| small_module()).collect();
    {
        let mut st = engine.compiles.state.lock().unwrap();
        for (&unit_insns, (cs, id)) in sizes.iter().zip(&modules) {
            let mut queued = job(cs, *id, 0);
            queued.unit_insns = unit_insns;
            st.jobs.push_back(queued);
        }
    }
    let drained = |fast_lane_only: bool, count: usize| -> Vec<usize> {
        (0..count)
            .map(|_| {
                let job = engine.compiles.pop_next(fast_lane_only).expect("a job");
                let insns = job.unit_insns;
                drop(job);
                engine.compiles.finish(1);
                insns
            })
            .collect()
    };
    // The fast lane takes the small classes newest first and then leaves the large units.
    assert_eq!(drained(true, 4), [1, 256, 257, JIT_WHOLE_MODULE_LIMIT]);
    // The general lane then takes the large units, newest first.
    assert_eq!(
        drained(false, 2),
        [JIT_WHOLE_MODULE_LIMIT + 2, JIT_WHOLE_MODULE_LIMIT + 1]
    );
}

#[test]
fn a_worker_panic_releases_its_claim_and_the_queue_behind_it() {
    let (running, running_id) = small_module();
    let (queued, queued_id) = small_module();
    let engine = SharedJitEngine::new(false).expect("host JIT");
    {
        let mut st = engine.compiles.state.lock().unwrap();
        st.jobs.push_back(job(&queued, queued_id, 0));
        st.jobs.push_back(job(&running, running_id, 0));
        st.live_workers = 1;
        st.spawned_general = 1;
    }
    let compiles = Arc::clone(&engine.compiles);
    std::thread::spawn(move || {
        let _worker_exit = WorkerExitGuard {
            compiles: &compiles,
            fast_lane_only: false,
        };
        let job = compiles.pop_next(false).expect("a job");
        let _finished = FinishOnDrop(&compiles);
        let _job = job;
        panic!("worker");
    })
    .join()
    .expect_err("panicked");
    assert_eq!(whole_claim(&running, running_id), WHOLE_MODULE_IDLE);
    assert_eq!(whole_claim(&queued, queued_id), WHOLE_MODULE_IDLE);
    assert_eq!(engine.live_worker_count(), 0);

    // The queue still takes work.
    engine.compile_in_background(&queued, queued_id, claim(&queued, queued_id, 0));
    assert_eq!(engine.compiled_module_count(), 1);
    assert_eq!(whole_claim(&queued, queued_id), WHOLE_MODULE_READY);
}

#[test]
fn a_failed_general_spawn_releases_the_jobs_the_fast_lane_cannot_take() {
    let (small, small_id) = small_module();
    let (large, large_id, pc) = large_function();
    let engine = SharedJitEngine::new(false).expect("host JIT");
    {
        // A fast-lane worker that is alive but has not taken its job yet.
        let mut st = engine.compiles.state.lock().unwrap();
        st.live_workers = 1;
        st.spawned_fast = true;
        st.jobs.push_back(job(&small, small_id, 0));
        st.jobs.push_back(job(&large, large_id, pc));
    }
    fail_to_spawn(&engine, false);
    {
        let st = engine.compiles.state.lock().unwrap();
        assert_eq!((st.live_workers, st.spawned_general), (1, 0));
        assert!(st.spawned_fast && !st.closed);
        assert_eq!(st.jobs.len(), 1);
    }
    assert_eq!(whole_claim(&small, small_id), WHOLE_MODULE_COMPILING);
    let module = large.get_by_id(large_id).unwrap();
    let slot = module.func_slot_index_containing_pc(pc).unwrap();
    let state = module.func_jit_slots()[slot].state(Ordering::Acquire);
    assert_eq!(state, JIT_WARMUP_THRESHOLD);

    // Without any worker the rest is released too, and waiters return.
    engine.compiles.on_worker_exit(true);
    fail_to_spawn(&engine, true);
    assert_eq!(whole_claim(&small, small_id), WHOLE_MODULE_IDLE);
    assert_eq!(engine.compiled_module_count(), 0);
}

/// Whoever sees the queue settled finds the claims of cancelled jobs released.
#[test]
fn cancelled_claims_are_released_before_the_queue_settles() {
    for _ in 0..200 {
        let (cs, id) = small_module();
        let engine = SharedJitEngine::new(false).expect("host JIT");
        {
            let mut st = engine.compiles.state.lock().unwrap();
            st.live_workers = 1;
            st.spawned_general = 1;
            st.jobs.push_back(job(&cs, id, 0));
        }
        std::thread::scope(|scope| {
            scope.spawn(|| engine.compiles.on_worker_exit(false));
            assert_eq!(engine.compiled_module_count(), 0); // Waits for the queue.
            assert_eq!(whole_claim(&cs, id), WHOLE_MODULE_IDLE);
        });
    }
}

#[test]
fn a_dynamic_budget_turn_runs_the_slice_less_what_the_scheduler_billed() {
    // Unbilled: the live budget is the limit, whatever the scheduler seeded.
    assert_eq!(dynamic_turn_limit(1_000, 1_000, 1_000), 1_000);
    assert_eq!(dynamic_turn_limit(4_000, 1_000, 1_000), 4_000);
    // 400 of a 1000 slice went to collections between turns.
    assert_eq!(dynamic_turn_limit(1_000, 1_000, 600), 600);
    // A raised budget keeps the bill, and a lowered one still charges it.
    assert_eq!(dynamic_turn_limit(2_000, 1_000, 600), 1_600);
    assert_eq!(dynamic_turn_limit(500, 1_000, 600), 100);
    assert_eq!(dynamic_turn_limit(300, 1_000, 600), 0);
}

#[test]
fn a_dynamic_budget_turn_leaves_the_scheduler_one_balance_and_the_overdraft() {
    assert_eq!(settle_dynamic_turn(600, 250), (350, 0));
    assert_eq!(settle_dynamic_turn(600, 600), (0, 0));
    // Only a budget raised above the slice runs past the seed.
    assert_eq!(settle_dynamic_turn(600, 1_600), (0, 1_000));
    assert_eq!(settle_dynamic_turn(0, 0), (0, 0));
}

/// A call that never finishes is not a missing export: only the latter is `Ok(None)`.
#[test]
fn the_mfa_driver_tells_a_call_that_never_finishes_from_a_missing_export() {
    let mut cs = CodeServer::new();
    let atom = dreamvm_core_word::ATOM_OK;
    let mut module = CodeModule::new(atom, &[Insn::jump(0)], [], &[], 0);
    module.exports.insert((atom, 0), 0);
    cs.register_module(module);
    let atoms = AtomTable::with_bootstrap();
    let mut jit = JitEngine::new(false).expect("host JIT");

    let missing = jit.execute_beam_mfa(&cs, &atoms, "ok", "absent", &[], 128, 0);
    assert!(matches!(missing, Ok(None)));
    for tiered in [false, true] {
        let outcome = if tiered {
            jit.execute_tiered_mfa(&cs, &atoms, "ok", "ok", &[], 128, 0)
                .map(|(result, _)| result)
        } else {
            jit.execute_beam_mfa(&cs, &atoms, "ok", "ok", &[], 128, 0)
        };
        assert!(
            matches!(
                outcome,
                Err(JitCompileError::MfaTurnLimit {
                    turns: MFA_DRIVER_MAX_TURNS
                })
            ),
            "tiered={tiered}: {outcome:?}"
        );
    }
}
