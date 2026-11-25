#![forbid(unsafe_code)]

//! Runner runtime execution adapter over [`CoreVm`] (`ADR 0048` single runtime authority).

use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};

#[cfg(feature = "distribution")]
use dreamvm_cluster::{
    BootNode, NodeBringup, NodeVmHooks, NodeVmIdentity, NodeVmParts, PreparedNode,
};
#[cfg(feature = "distribution")]
use dreamvm_core_actor::CoreSubsystemHooks;
use dreamvm_core_actor::PidSlotDirectory;
use dreamvm_core_code::{CodePath, CodeServer, RuntimeBundle};
#[cfg(feature = "distribution")]
use dreamvm_core_heap::etf_wire::VmIdentity;
use dreamvm_host_runtime::core_vm::{
    CoreExecOutcome, CoreJitBackend, CoreVm, CoreVmConfig, CoreVmError, PrevalidatedBootImage,
};
use dreamvm_host_runtime::{AttachedVm, NativeChildAttachment, VmNativeChildren};

#[cfg(feature = "distribution")]
use crate::daemon_cmd::DistBringup;
use crate::{
    EXIT_EXCEPTION, EXIT_INTERNAL, EXIT_LOAD_ERROR, EXIT_SUCCESS, EXIT_USAGE, RunTarget, daemon_cmd,
};

static ACTIVE_BOOT_SNAPSHOT: OnceLock<&'static PrevalidatedBootImage> = OnceLock::new();

pub(crate) fn register_static_boot_snapshot(snapshot: &'static PrevalidatedBootImage) {
    let _ = ACTIVE_BOOT_SNAPSHOT.set(snapshot);
}

pub(crate) fn has_static_boot_snapshot() -> bool {
    ACTIVE_BOOT_SNAPSHOT.get().is_some()
}

pub(crate) fn dev_mode_hooks_active() -> bool {
    DEV_MODE_HOOKS
        .get()
        .is_some_and(|hooks| (hooks.is_active)())
}

pub(crate) fn runner_support_modules_fingerprint() -> [u8; 32] {
    use sha2::{Digest as _, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(dreamvm_host_runtime::core_vm::boot_support_modules_fingerprint());
    for blob in [
        dreamvm_host_runtime::DREAMVM_MODULE_BEAM,
        dreamvm_host_runtime::DREAMVM_NATIVE_MODULE_BEAM,
        dreamvm_host_runtime::DREAMVM_DEBUG_MODULE_BEAM,
        dreamvm_host_runtime::DREAMVM_SIM_MODULE_BEAM,
    ] {
        hasher.update((blob.len() as u64).to_le_bytes());
        hasher.update(blob);
    }
    hasher.finalize().into()
}

/// Optional workstation development-loop callbacks registered by `dreamvm-cli`.
#[derive(Clone, Copy)]
pub struct DevModeHooks {
    /// Returns `true` when `dreamvm dev` or implicit Mix IEx reload mode is active.
    pub is_active: fn() -> bool,
    /// Activates implicit Mix IEx development mode when `iex` runs inside a Mix project.
    pub activate_implicit_mix_iex: fn(),
    /// Installs code-reload hooks onto a newly created [`CoreVm`].
    pub install_on_core_vm: fn(&CoreVm),
    /// Attaches the live [`dreamvm_host_runtime::Node`] to the active dev session.
    pub attach_live_node: fn(&CoreVm, dreamvm_host_runtime::Node),
}

static DEV_MODE_HOOKS: OnceLock<DevModeHooks> = OnceLock::new();

pub(crate) fn set_dev_mode_hooks(hooks: DevModeHooks) {
    let _ = DEV_MODE_HOOKS.set(hooks);
}

pub(crate) fn activate_implicit_mix_iex_if_registered() {
    if let Some(hooks) = DEV_MODE_HOOKS.get() {
        (hooks.activate_implicit_mix_iex)();
    }
}

/// Static `.text` AOT module descriptor registered by `dreamvm build` when `codegen != "jit"`.
#[cfg(feature = "aot")]
#[derive(Clone, Copy)]
pub struct StaticAotModuleSpec {
    /// Module name (`"Elixir.MyApp"`, `"lists"`, etc.).
    pub module_name: &'static str,
    /// Expected SHA-256 of the raw `.beam` container bytes.
    pub beam_sha256: [u8; 32],
    /// Safe constructor binding the linked `.text` symbols into a [`dreamvm_core_jit::StaticNativeArtifact`].
    pub make_artifact: fn() -> dreamvm_core_jit::StaticNativeArtifact,
}

#[cfg(feature = "aot")]
static STATIC_AOT_MODULES: OnceLock<&'static [StaticAotModuleSpec]> = OnceLock::new();

#[cfg(feature = "aot")]
static STATIC_AOT_FROZEN_ATOMS: OnceLock<&'static [u8]> = OnceLock::new();

#[cfg(feature = "aot")]
pub(crate) fn set_static_aot_modules(specs: &'static [StaticAotModuleSpec]) {
    let _ = STATIC_AOT_MODULES.set(specs);
}

#[cfg(feature = "aot")]
pub(crate) fn set_static_aot_frozen_atoms(bytes: &'static [u8]) {
    let _ = STATIC_AOT_FROZEN_ATOMS.set(bytes);
}

#[cfg(feature = "aot")]
fn static_aot_artifact_map() -> HashMap<[u8; 32], fn() -> dreamvm_core_jit::StaticNativeArtifact> {
    STATIC_AOT_MODULES
        .get()
        .copied()
        .unwrap_or(&[])
        .iter()
        .map(|s| (s.beam_sha256, s.make_artifact))
        .collect()
}

#[cfg(feature = "aot")]
fn bind_preloaded_aot_modules(cs: &CodeServer) {
    let Some(&specs) = STATIC_AOT_MODULES.get() else {
        return;
    };
    let by_hash: HashMap<[u8; 32], fn() -> dreamvm_core_jit::StaticNativeArtifact> = specs
        .iter()
        .map(|s| (s.beam_sha256, s.make_artifact))
        .collect();
    for mod_atom in cs.loaded_module_atoms() {
        if let Some(mod_id) = cs.active_id_of(mod_atom)
            && let Some(module) = cs.get_by_id(mod_id)
            && module.jit_keepalive_ref().is_none()
            && let Some(&make_fn) = by_hash.get(&module.raw_sha256)
        {
            let _ = dreamvm_core_jit::bind_static_aot_module(module, module.raw_sha256, make_fn());
        }
    }
}

/// Execution tier selected for [`CoreVm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoreEngineMode {
    /// Bytecode interpreter over `dreamvm-core-exec`.
    Interp,
    /// Precompiled `.text` AOT + interpreter fallback (`0` Cranelift, `0` `memmap2`).
    Aot,
    /// Tiered Cranelift W^X native JIT over `dreamvm-core-jit` + `dreamvm-core-exec`.
    Jit,
}

/// Returns the canonical execution tier for this build's enabled features and target architecture.
pub(crate) const fn default_engine_mode() -> CoreEngineMode {
    if cfg!(feature = "jit") && cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        CoreEngineMode::Jit
    } else if cfg!(feature = "aot") && cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        CoreEngineMode::Aot
    } else {
        CoreEngineMode::Interp
    }
}

#[cfg(feature = "jit")]
struct CraneliftCoreJitBackend {
    engine: Arc<OnceLock<Result<dreamvm_core_jit::SharedJitEngine, String>>>,
    startup_grace: Option<Arc<core::sync::atomic::AtomicBool>>,
    preemption_enabled: bool,
}

#[cfg(feature = "jit")]
impl CraneliftCoreJitBackend {
    fn build_shared_engine(
        preemption_enabled: bool,
    ) -> Result<dreamvm_core_jit::SharedJitEngine, String> {
        let eng = dreamvm_core_jit::SharedJitEngine::new_with_preemption(false, preemption_enabled)
            .map_err(|e| e.to_string())?;
        #[cfg(feature = "aot")]
        let eng = {
            let map = static_aot_artifact_map();
            if map.is_empty() {
                eng
            } else {
                eng.with_static_aot_artifacts(map)
            }
        };
        Ok(eng)
    }

    fn new(
        startup_grace: Option<Arc<core::sync::atomic::AtomicBool>>,
        preemption_enabled: bool,
    ) -> Result<Self, String> {
        let cell = Arc::new(OnceLock::new());
        if startup_grace.is_none() {
            let eng = Self::build_shared_engine(preemption_enabled)?;
            let _ = cell.set(Ok(eng));
        }
        Ok(Self {
            engine: cell,
            startup_grace,
            preemption_enabled,
        })
    }

    fn get_or_init_engine(
        cell: &OnceLock<Result<dreamvm_core_jit::SharedJitEngine, String>>,
        preemption_enabled: bool,
    ) -> Result<&dreamvm_core_jit::SharedJitEngine, String> {
        cell.get_or_init(|| Self::build_shared_engine(preemption_enabled))
            .as_ref()
            .map_err(Clone::clone)
    }
}

#[cfg(feature = "jit")]
impl CoreJitBackend for CraneliftCoreJitBackend {
    fn run_cluster_until_quiescent(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, String> {
        if self
            .startup_grace
            .as_ref()
            .is_some_and(|g| g.load(core::sync::atomic::Ordering::Relaxed))
        {
            return Ok(cluster.run_until_quiescent(reduction_budget, max_turns));
        }
        Self::get_or_init_engine(&self.engine, self.preemption_enabled)?
            .run_sim_cluster_tiered_until_quiescent(cluster, reduction_budget, max_turns)
            .map_err(|e| e.to_string())
    }

    fn park_cluster_until_halt_or_stop(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        stop_flag: &core::sync::atomic::AtomicBool,
    ) -> Result<Option<i32>, String> {
        Ok(
            Self::get_or_init_engine(&self.engine, self.preemption_enabled)?
                .park_sim_cluster_until_halt_or_stop(cluster, reduction_budget, stop_flag),
        )
    }

    fn multi_pool_beam_factory(
        &self,
        reduction_budget: u32,
    ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
        self.multi_pool_beam_factory_with_handle(
            dreamvm_host_runtime::core_vm::CoreSliceBudgetHandle::new(
                std::num::NonZeroU32::new(reduction_budget).map_or(
                    dreamvm_host_runtime::core_vm::CoreSlicePolicy::Cooperative,
                    dreamvm_host_runtime::core_vm::CoreSlicePolicy::Preemptive,
                ),
            ),
        )
    }

    fn multi_pool_beam_factory_with_handle(
        &self,
        slice_budget: dreamvm_host_runtime::core_vm::CoreSliceBudgetHandle,
    ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
        let initial_pool_budget = slice_budget.load_turn_budget();
        let grace = self.startup_grace.clone();
        let cell = Arc::clone(&self.engine);
        let preemption_enabled = self.preemption_enabled;
        if grace.is_none() {
            let _ = Self::get_or_init_engine(&cell, preemption_enabled).ok()?;
        }
        Some(Arc::new(move || {
            use dreamvm_core_actor::{
                Actor, ExecutionHome, LocalTimerWheel, OutboundMsg, TurnOutcome, XRegFile,
            };
            use dreamvm_core_code::{FAULT_BAD_PC, NUM_F_REGS};
            use dreamvm_core_exec::interp::{InterpTurnEnv, run_turn_with_kernel_osr_tracked};

            let slice_budget = slice_budget.clone();
            let grace = grace.clone();
            let cell = Arc::clone(&cell);
            let mut jit_runner: Option<dreamvm_core_exec::cluster::CustomBeamRunner> = None;
            let mut cached_jit_budget = initial_pool_budget;
            let mut init_failed = false;

            Box::new(
                move |actor: &mut Actor,
                      cs: &CodeServer,
                      atoms: &dreamvm_core_word::AtomTable,
                      dir: &PidSlotDirectory,
                      xregs: &mut XRegFile,
                      fregs: &mut [f64; NUM_F_REGS],
                      timer_wheel: &mut LocalTimerWheel,
                      outbox: &mut Vec<OutboundMsg>,
                      events: &mut Vec<dreamvm_core_exec::cluster::KernelTurnEvent>,
                      terminate_self: &mut Option<dreamvm_core_actor::DetachedTerm>,
                      default_young_cap: usize,
                      default_old_cap: usize|
                      -> TurnOutcome {
                    let current_budget = slice_budget.load_turn_budget();
                    let in_grace = grace
                        .as_ref()
                        .is_some_and(|g| g.load(core::sync::atomic::Ordering::Relaxed));
                    let billed_before = initial_pool_budget.saturating_sub(actor.hot.reds);
                    if current_budget != initial_pool_budget {
                        actor.hot.reds = current_budget.saturating_sub(billed_before);
                    }
                    let start_reds = actor.hot.reds;

                    let out = if !init_failed && !in_grace {
                        if jit_runner.is_none() || cached_jit_budget != current_budget {
                            match Self::get_or_init_engine(&cell, preemption_enabled) {
                                Ok(eng) => {
                                    let f = eng.custom_beam_factory(current_budget);
                                    jit_runner = Some(f());
                                    cached_jit_budget = current_budget;
                                }
                                Err(_) => init_failed = true,
                            }
                        }
                        if let Some(runner) = jit_runner.as_mut() {
                            runner(
                                actor,
                                cs,
                                atoms,
                                dir,
                                xregs,
                                fregs,
                                timer_wheel,
                                outbox,
                                events,
                                terminate_self,
                                default_young_cap,
                                default_old_cap,
                            )
                        } else {
                            let mut osr_yielded = false;
                            let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
                                return TurnOutcome::fault(FAULT_BAD_PC);
                            };
                            let Some(active_mod) = cs.get_by_id(beam.active_mod_id) else {
                                return TurnOutcome::fault(FAULT_BAD_PC);
                            };
                            let x_window = xregs.load(&actor.hot.x, &actor.exec.x_ext);
                            let mut active_id = beam.active_mod_id;
                            let mut env = InterpTurnEnv {
                                raising_bif: None,
                                self_pid: actor.hot.pid,
                                regs: xregs.regs(),
                                x_window,
                                fregs,
                                pc: &mut actor.hot.pc,
                                reductions_left: &mut actor.hot.reds,
                                msg_head: &mut actor.hot.msg_head,
                                save_cursor: &mut actor.hot.save_cursor,
                                prio_save_cursor: &mut actor.hot.prio_save_cursor,
                                heap: &mut actor.exec.heap,
                                gc_reductions: &mut actor.exec.gc_reductions,
                                mailbox: &mut actor.exec.mailbox,
                                cold_suspended: &mut actor.exec.cold_suspended,
                                call_frames: &mut beam.call_frames,
                                catch_frames: &mut beam.catch_frames,
                                saved_words: &mut beam.saved_words,
                                young_stack_watermark: &mut beam.young_stack_watermark,
                                ic_table: &mut beam.ic_table,
                                module: active_mod,
                                active_mod_id: &mut active_id,
                                code_server: Some(cs),
                                atoms: Some(atoms),
                                timer_wheel,
                                outbox,
                            };
                            let mut kctx = dreamvm_core_exec::cluster::KernelTurnCtx {
                                dir,
                                gates: &mut actor.hot.gates,
                                trap_exit: &mut actor.hot.trap_exit,
                                links: &mut actor.exec.links,
                                monitored_by: &actor.exec.monitors,
                                events,
                                terminate_self: None,
                                default_young_cap,
                                default_old_cap,
                                total_reds_base: actor.hot.total_reds,
                                turn_budget: current_budget,
                                answering_for_rust_home: false,
                            };
                            let res = run_turn_with_kernel_osr_tracked(
                                &mut env,
                                Some(&mut kctx),
                                false,
                                &mut osr_yielded,
                            );
                            let x_window = env.x_window;
                            *terminate_self = kctx.terminate_self;
                            beam.active_mod_id = active_id;
                            if let Some(cur_arc) = cs.get_arc_by_id(active_id)
                                && !Arc::ptr_eq(&beam.module, cur_arc)
                            {
                                beam.module = Arc::clone(cur_arc);
                            }
                            xregs.save(x_window, &mut actor.hot.x, &mut actor.exec.x_ext);
                            actor.hot.young_top = actor.exec.heap.young_top as u32;
                            actor.hot.y_top = beam.saved_words.len() as u32;
                            res
                        }
                    } else {
                        let mut osr_yielded = false;
                        let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
                            return TurnOutcome::fault(FAULT_BAD_PC);
                        };
                        let Some(active_mod) = cs.get_by_id(beam.active_mod_id) else {
                            return TurnOutcome::fault(FAULT_BAD_PC);
                        };
                        let x_window = xregs.load(&actor.hot.x, &actor.exec.x_ext);
                        let mut active_id = beam.active_mod_id;
                        let mut env = InterpTurnEnv {
                            raising_bif: None,
                            self_pid: actor.hot.pid,
                            regs: xregs.regs(),
                            x_window,
                            fregs,
                            pc: &mut actor.hot.pc,
                            reductions_left: &mut actor.hot.reds,
                            msg_head: &mut actor.hot.msg_head,
                            save_cursor: &mut actor.hot.save_cursor,
                            prio_save_cursor: &mut actor.hot.prio_save_cursor,
                            heap: &mut actor.exec.heap,
                            gc_reductions: &mut actor.exec.gc_reductions,
                            mailbox: &mut actor.exec.mailbox,
                            cold_suspended: &mut actor.exec.cold_suspended,
                            call_frames: &mut beam.call_frames,
                            catch_frames: &mut beam.catch_frames,
                            saved_words: &mut beam.saved_words,
                            young_stack_watermark: &mut beam.young_stack_watermark,
                            ic_table: &mut beam.ic_table,
                            module: active_mod,
                            active_mod_id: &mut active_id,
                            code_server: Some(cs),
                            atoms: Some(atoms),
                            timer_wheel,
                            outbox,
                        };
                        let mut kctx = dreamvm_core_exec::cluster::KernelTurnCtx {
                            dir,
                            gates: &mut actor.hot.gates,
                            trap_exit: &mut actor.hot.trap_exit,
                            links: &mut actor.exec.links,
                            monitored_by: &actor.exec.monitors,
                            events,
                            terminate_self: None,
                            default_young_cap,
                            default_old_cap,
                            total_reds_base: actor.hot.total_reds,
                            turn_budget: current_budget,
                            answering_for_rust_home: false,
                        };
                        let res = run_turn_with_kernel_osr_tracked(
                            &mut env,
                            Some(&mut kctx),
                            false,
                            &mut osr_yielded,
                        );
                        let x_window = env.x_window;
                        *terminate_self = kctx.terminate_self;
                        beam.active_mod_id = active_id;
                        if let Some(cur_arc) = cs.get_arc_by_id(active_id)
                            && !Arc::ptr_eq(&beam.module, cur_arc)
                        {
                            beam.module = Arc::clone(cur_arc);
                        }
                        xregs.save(x_window, &mut actor.hot.x, &mut actor.exec.x_ext);
                        actor.hot.young_top = actor.exec.heap.young_top as u32;
                        actor.hot.y_top = beam.saved_words.len() as u32;
                        res
                    };

                    if current_budget != initial_pool_budget {
                        let used = start_reds.saturating_sub(actor.hot.reds);
                        actor.hot.reds =
                            initial_pool_budget.saturating_sub(billed_before.saturating_add(used));
                    }
                    out
                },
            )
        }))
    }
}

#[cfg(all(feature = "aot", not(feature = "jit")))]
type StaticAotArtifactMap = HashMap<[u8; 32], fn() -> dreamvm_core_jit::StaticNativeArtifact>;

#[cfg(all(feature = "aot", not(feature = "jit")))]
#[derive(Clone)]
struct AotOnlyCoreBackend {
    by_hash: Arc<StaticAotArtifactMap>,
}

#[cfg(all(feature = "aot", not(feature = "jit")))]
impl AotOnlyCoreBackend {
    fn new() -> Self {
        Self {
            by_hash: Arc::new(static_aot_artifact_map()),
        }
    }

    fn make_runner(
        by_hash: Arc<StaticAotArtifactMap>,
        reduction_budget: u32,
    ) -> dreamvm_core_exec::cluster::CustomBeamRunner {
        use dreamvm_core_actor::{
            Actor, ExecutionHome, LocalTimerWheel, OutboundMsg, TurnOutcome, XRegFile,
        };
        use dreamvm_core_code::{FAULT_BAD_PC, NUM_F_REGS};
        use dreamvm_core_exec::interp::{InterpTurnEnv, run_turn_with_kernel_osr_tracked};
        use dreamvm_core_jit::CompiledModule;
        use dreamvm_core_jit::helpers::{
            JitKernelHooks, JitRustEnv, JitTurnCtx, RAW_KIND_MODULE_SWITCH,
        };

        Box::new(
            move |actor: &mut Actor,
                  cs: &CodeServer,
                  atoms: &dreamvm_core_word::AtomTable,
                  dir: &PidSlotDirectory,
                  xregs: &mut XRegFile,
                  fregs: &mut [f64; NUM_F_REGS],
                  timer_wheel: &mut LocalTimerWheel,
                  outbox: &mut Vec<OutboundMsg>,
                  events: &mut Vec<dreamvm_core_exec::cluster::KernelTurnEvent>,
                  terminate_self: &mut Option<dreamvm_core_actor::DetachedTerm>,
                  default_young_cap: usize,
                  default_old_cap: usize|
                  -> TurnOutcome {
                loop {
                    let active_mod_id = match &actor.exec.home {
                        ExecutionHome::Beam(b) => b.active_mod_id,
                        _ => return TurnOutcome::fault(FAULT_BAD_PC),
                    };
                    let Some(active_mod) = cs.get_by_id(active_mod_id) else {
                        return TurnOutcome::fault(FAULT_BAD_PC);
                    };
                    if active_mod.jit_keepalive_ref().is_none()
                        && let Some(&make_fn) = by_hash.get(&active_mod.raw_sha256)
                    {
                        let _ = dreamvm_core_jit::bind_static_aot_module(
                            active_mod,
                            active_mod.raw_sha256,
                            make_fn(),
                        );
                    }
                    let compiled_opt = if actor.parked_bif_mfa().is_none()
                        && (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) == 0
                        && !cs.has_every_process_breakpoints()
                    {
                        active_mod
                            .jit_keepalive_for_pc(actor.hot.pc)
                            .and_then(|any| any.downcast_ref::<CompiledModule>())
                    } else {
                        None
                    };

                    let Some(compiled) = compiled_opt else {
                        let mut osr_yielded = false;
                        let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
                            return TurnOutcome::fault(FAULT_BAD_PC);
                        };
                        let x_window = xregs.load(&actor.hot.x, &actor.exec.x_ext);
                        let mut active_id = beam.active_mod_id;
                        let mut env = InterpTurnEnv {
                            raising_bif: None,
                            self_pid: actor.hot.pid,
                            regs: xregs.regs(),
                            x_window,
                            fregs,
                            pc: &mut actor.hot.pc,
                            reductions_left: &mut actor.hot.reds,
                            msg_head: &mut actor.hot.msg_head,
                            save_cursor: &mut actor.hot.save_cursor,
                            prio_save_cursor: &mut actor.hot.prio_save_cursor,
                            heap: &mut actor.exec.heap,
                            gc_reductions: &mut actor.exec.gc_reductions,
                            mailbox: &mut actor.exec.mailbox,
                            cold_suspended: &mut actor.exec.cold_suspended,
                            call_frames: &mut beam.call_frames,
                            catch_frames: &mut beam.catch_frames,
                            saved_words: &mut beam.saved_words,
                            young_stack_watermark: &mut beam.young_stack_watermark,
                            ic_table: &mut beam.ic_table,
                            module: active_mod,
                            active_mod_id: &mut active_id,
                            code_server: Some(cs),
                            atoms: Some(atoms),
                            timer_wheel,
                            outbox,
                        };
                        let mut kctx = dreamvm_core_exec::cluster::KernelTurnCtx {
                            dir,
                            gates: &mut actor.hot.gates,
                            trap_exit: &mut actor.hot.trap_exit,
                            links: &mut actor.exec.links,
                            monitored_by: &actor.exec.monitors,
                            events,
                            terminate_self: None,
                            default_young_cap,
                            default_old_cap,
                            total_reds_base: actor.hot.total_reds,
                            turn_budget: reduction_budget,
                            answering_for_rust_home: false,
                        };
                        let out = run_turn_with_kernel_osr_tracked(
                            &mut env,
                            Some(&mut kctx),
                            false,
                            &mut osr_yielded,
                        );
                        let x_window = env.x_window;
                        *terminate_self = kctx.terminate_self;
                        beam.active_mod_id = active_id;
                        if let Some(cur_arc) = cs.get_arc_by_id(active_id)
                            && !Arc::ptr_eq(&beam.module, cur_arc)
                        {
                            beam.module = Arc::clone(cur_arc);
                        }
                        xregs.save(x_window, &mut actor.hot.x, &mut actor.exec.x_ext);
                        actor.hot.young_top = actor.exec.heap.young_top as u32;
                        actor.hot.y_top = beam.saved_words.len() as u32;
                        return out;
                    };

                    actor.hot.young_top = actor.exec.heap.young_top as u32;
                    actor.hot.young_limit = if actor.exec.heap.needs_gc
                        || actor
                            .exec
                            .cold_suspended
                            .as_ref()
                            .is_some_and(|c| c.max_heap.size > 0)
                    {
                        0
                    } else {
                        actor.exec.heap.young_alloc_limit() as u32
                    };
                    actor.hot.y_top = match &actor.exec.home {
                        ExecutionHome::Beam(b) => b.saved_words.len() as u32,
                        _ => 0,
                    };

                    let raw_pair = {
                        let mut ctx = JitTurnCtx::new(JitRustEnv {
                            exec: &mut actor.exec,
                            module: active_mod,
                            active_mod_id,
                            code_server: Some(cs),
                            atoms: Some(atoms),
                            timer_wheel,
                            outbox,
                            xregs,
                            fregs,
                            kernel: Some(JitKernelHooks {
                                dir,
                                events,
                                terminate_self,
                                default_young_cap,
                                default_old_cap,
                                turn_budget: reduction_budget,
                            }),
                            callout_count: 0,
                        });
                        let mut cur_compiled = compiled;
                        let pair = loop {
                            let p = match cur_compiled.artifact.enter_jit_module(
                                0,
                                &mut actor.hot,
                                &mut ctx,
                            ) {
                                Ok(p) => p,
                                Err(_) => {
                                    ctx.sync_native_depths_into_exec(&actor.hot);
                                    return TurnOutcome::fault(FAULT_BAD_PC);
                                }
                            };
                            if p.kind != RAW_KIND_MODULE_SWITCH
                                || actor.hot.reds == 0
                                || ctx.has_parked_bif()
                                || (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE)
                                    != 0
                                || cs.has_every_process_breakpoints()
                                || ctx
                                    .rust_env
                                    .kernel
                                    .as_ref()
                                    .is_some_and(|k| k.terminate_self.is_some())
                            {
                                break p;
                            }
                            let next_mod_id = ctx.active_mod_id;
                            let Some(next_mod) = cs.get_by_id(next_mod_id) else {
                                break p;
                            };
                            if next_mod.jit_keepalive_ref().is_none()
                                && let Some(&make_fn) = by_hash.get(&next_mod.raw_sha256)
                            {
                                let _ = dreamvm_core_jit::bind_static_aot_module(
                                    next_mod,
                                    next_mod.raw_sha256,
                                    make_fn(),
                                );
                            }
                            let Some(next_c) = next_mod
                                .jit_keepalive_for_pc(actor.hot.pc)
                                .and_then(|any| any.downcast_ref::<CompiledModule>())
                            else {
                                break p;
                            };
                            ctx.switch_to_module_in_place(next_mod_id, next_mod);
                            cur_compiled = next_c;
                        };
                        ctx.sync_native_depths_into_exec(&actor.hot);
                        pair
                    };

                    if let ExecutionHome::Beam(beam) = &mut actor.exec.home
                        && let Some(cur_arc) = cs.get_arc_by_id(beam.active_mod_id)
                        && !Arc::ptr_eq(&beam.module, cur_arc)
                    {
                        beam.module = Arc::clone(cur_arc);
                    }

                    if raw_pair.kind == RAW_KIND_MODULE_SWITCH {
                        if terminate_self.is_some()
                            || actor.hot.reds == 0
                            || (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) != 0
                            || cs.has_every_process_breakpoints()
                        {
                            return TurnOutcome::YIELD;
                        }
                        continue;
                    }
                    return raw_pair
                        .into_turn_outcome()
                        .unwrap_or(TurnOutcome::fault(FAULT_BAD_PC));
                }
            },
        )
    }
}

#[cfg(all(feature = "aot", not(feature = "jit")))]
impl CoreJitBackend for AotOnlyCoreBackend {
    fn run_cluster_until_quiescent(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, String> {
        let mut runner = Self::make_runner(Arc::clone(&self.by_hash), reduction_budget);
        Ok(cluster.run_until_quiescent_with(
            reduction_budget,
            max_turns,
            Some(&mut *runner as &mut dreamvm_core_exec::cluster::CustomBeamFn<'_>),
        ))
    }

    fn park_cluster_until_halt_or_stop(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        stop_flag: &core::sync::atomic::AtomicBool,
    ) -> Result<Option<i32>, String> {
        let mut runner = Self::make_runner(Arc::clone(&self.by_hash), reduction_budget);
        Ok(cluster.park_until_halt_or_stop(
            reduction_budget,
            stop_flag,
            Some(&mut *runner as &mut dreamvm_core_exec::cluster::CustomBeamFn<'_>),
        ))
    }

    fn multi_pool_beam_factory(
        &self,
        reduction_budget: u32,
    ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
        let map = Arc::clone(&self.by_hash);
        Some(Arc::new(move || {
            Self::make_runner(Arc::clone(&map), reduction_budget)
        }))
    }
}

/// Capacity limits and VM slice policy selected by `erl +P`, `+t`, and `--slice-reductions`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CoreVmLimits {
    pub process: dreamvm_core_actor::ProcessLimit,
    pub atom: dreamvm_core_word::AtomLimit,
    pub slice_policy: dreamvm_host_runtime::core_vm::CoreSlicePolicy,
}

pub(crate) const fn core_slice_policy_from_config(
    cfg: dreamvm_host_runtime::config::SlicePolicyConfig,
) -> dreamvm_host_runtime::core_vm::CoreSlicePolicy {
    match cfg {
        dreamvm_host_runtime::config::SlicePolicyConfig::Preemptive(n) => {
            dreamvm_host_runtime::core_vm::CoreSlicePolicy::Preemptive(n)
        }
        dreamvm_host_runtime::config::SlicePolicyConfig::Cooperative => {
            dreamvm_host_runtime::core_vm::CoreSlicePolicy::Cooperative
        }
    }
}

pub(crate) fn build_core_vm_configured(
    mode: CoreEngineMode,
    schedulers_total: usize,
    schedulers_online: usize,
    limits: CoreVmLimits,
    environment: std::sync::Arc<dreamvm_resources::env_store::EnvStore>,
) -> Result<CoreVm, String> {
    build_core_vm_configured_with_jit_grace(
        mode,
        schedulers_total,
        schedulers_online,
        limits,
        environment,
        None,
    )
}

pub(crate) fn build_core_vm_configured_with_jit_grace(
    mode: CoreEngineMode,
    schedulers_total: usize,
    schedulers_online: usize,
    limits: CoreVmLimits,
    environment: std::sync::Arc<dreamvm_resources::env_store::EnvStore>,
    jit_startup_grace: Option<Arc<core::sync::atomic::AtomicBool>>,
) -> Result<CoreVm, String> {
    let total = schedulers_total.clamp(1, 1024);
    let online = schedulers_online.clamp(1, total);
    let cfg = CoreVmConfig {
        schedulers: total,
        multi_threaded: total > 1,
        max_turns: usize::MAX,
        unicode_stdio: dreamvm_host_runtime::core_vm::host_locale_is_utf8(),
        seed: 0xC0DE_2905_2026,
        process_limit: limits.process,
        atom_limit: limits.atom,
        environment,
        slice_policy: limits.slice_policy,
    };
    let vm = if let Some(&snapshot) = ACTIVE_BOOT_SNAPSHOT.get() {
        CoreVm::from_snapshot_with_config(snapshot, cfg)
            .map_err(|e| format!("failed to restore compiled boot snapshot: {e}"))?
    } else {
        #[cfg(feature = "aot")]
        let aot_frozen = match STATIC_AOT_FROZEN_ATOMS.get() {
            Some(&bytes) => Some(Arc::new(
                dreamvm_core_word::FrozenAtomBase::from_static_bytes(bytes)
                    .map_err(|e| format!("failed to decode compiled AOT frozen atoms: {e}"))?,
            )),
            None => None,
        };
        #[cfg(not(feature = "aot"))]
        let aot_frozen: Option<Arc<dreamvm_core_word::FrozenAtomBase>> = None;
        let base_frozen = aot_frozen.or_else(|| {
            #[cfg(feature = "embedded-otp")]
            {
                // Pre-seeding the ~28K-atom embedded archive base enables zero-alloc
                // frozen atom resolution across OTP/Elixir modules, while explicit
                // small `+t` limits must retain free capacity for user/probe atoms.
                dreamvm_embedded_bundles::embedded_frozen_atoms_arc().filter(|frozen| {
                    (frozen.len() as u64).saturating_add(16_384) <= limits.atom.capacity()
                })
            }
            #[cfg(not(feature = "embedded-otp"))]
            {
                None
            }
        });
        match base_frozen {
            Some(frozen) => CoreVm::with_config_and_frozen_atoms(cfg, frozen),
            None => CoreVm::with_config(cfg),
        }
    };
    finish_core_vm_setup(vm, mode, online, jit_startup_grace)
}

pub(crate) fn build_core_vm_from_boot_snapshot(
    snapshot: &PrevalidatedBootImage,
    mode: CoreEngineMode,
    schedulers_total: usize,
    schedulers_online: usize,
    limits: CoreVmLimits,
    environment: std::sync::Arc<dreamvm_resources::env_store::EnvStore>,
    jit_startup_grace: Option<Arc<core::sync::atomic::AtomicBool>>,
) -> Result<CoreVm, String> {
    let total = schedulers_total.clamp(1, 1024);
    let online = schedulers_online.clamp(1, total);
    let cfg = CoreVmConfig {
        schedulers: total,
        multi_threaded: false,
        max_turns: usize::MAX,
        unicode_stdio: dreamvm_host_runtime::core_vm::host_locale_is_utf8(),
        seed: 0xC0DE_2905_2026,
        process_limit: limits.process,
        atom_limit: limits.atom,
        environment,
        slice_policy: limits.slice_policy,
    };
    let vm = CoreVm::from_snapshot_with_config(snapshot, cfg)
        .map_err(|e| format!("failed to restore cached boot snapshot: {e}"))?;
    finish_core_vm_setup(vm, mode, online, jit_startup_grace)
}

fn finish_core_vm_setup(
    mut vm: CoreVm,
    mode: CoreEngineMode,
    online: usize,
    jit_startup_grace: Option<Arc<core::sync::atomic::AtomicBool>>,
) -> Result<CoreVm, String> {
    vm.claim_os_signals(daemon_cmd::undelivered_os_signal)
        .map_err(|e| format!("failed to claim OS signals: {e}"))?;
    if vm
        .atoms()
        .lookup("dreamvm")
        .and_then(|a| vm.code_server().active_id_of(a))
        .is_none()
    {
        vm.load_bytes(dreamvm_host_runtime::DREAMVM_MODULE_BEAM, "dreamvm.beam")
            .map_err(|e| format!("failed to load the dreamvm support module: {e}"))?;
    }
    for (mod_name, bytes, file_label) in [
        (
            "dreamvm_native",
            dreamvm_host_runtime::DREAMVM_NATIVE_MODULE_BEAM,
            "dreamvm_native.beam",
        ),
        (
            "dreamvm_debug",
            dreamvm_host_runtime::DREAMVM_DEBUG_MODULE_BEAM,
            "dreamvm_debug.beam",
        ),
        (
            "dreamvm_sim",
            dreamvm_host_runtime::DREAMVM_SIM_MODULE_BEAM,
            "dreamvm_sim.beam",
        ),
    ] {
        if vm
            .atoms()
            .lookup(mod_name)
            .and_then(|a| vm.code_server().active_id_of(a))
            .is_none()
        {
            vm.load_bytes(bytes, file_label)
                .map_err(|e| format!("failed to load the {mod_name} support module: {e}"))?;
        }
    }
    #[cfg(feature = "aot")]
    bind_preloaded_aot_modules(&vm.code_server());

    vm.set_online_schedulers(online);
    vm.enable_real_time_clock();
    if let Some(hooks) = DEV_MODE_HOOKS.get()
        && (hooks.is_active)()
    {
        (hooks.install_on_core_vm)(&vm);
    }
    let preemption_enabled = !vm.slice_policy().is_cooperative();
    match mode {
        CoreEngineMode::Interp => {
            let _ = (jit_startup_grace, preemption_enabled);
        }
        CoreEngineMode::Jit => {
            #[cfg(feature = "jit")]
            {
                let backend =
                    CraneliftCoreJitBackend::new(jit_startup_grace, preemption_enabled)
                        .map_err(|e| format!("failed to initialize Cranelift JIT backend: {e}"))?;
                vm.set_jit_backend(Some(Box::new(backend)));
            }
            #[cfg(all(feature = "aot", not(feature = "jit")))]
            {
                let _ = (jit_startup_grace, preemption_enabled);
                vm.set_jit_backend(Some(Box::new(AotOnlyCoreBackend::new())));
            }
        }
        CoreEngineMode::Aot => {
            #[cfg(all(feature = "aot", not(feature = "jit")))]
            {
                let _ = (jit_startup_grace, preemption_enabled);
                vm.set_jit_backend(Some(Box::new(AotOnlyCoreBackend::new())));
            }
            #[cfg(feature = "jit")]
            {
                let backend =
                    CraneliftCoreJitBackend::new(jit_startup_grace, preemption_enabled)
                        .map_err(|e| format!("failed to initialize Cranelift JIT backend: {e}"))?;
                vm.set_jit_backend(Some(Box::new(backend)));
            }
        }
    }
    Ok(vm)
}

fn parse_schedulers_from_tokens_and_env(tokens: &[String], default_single: bool) -> (usize, usize) {
    let mut s_spec: Option<String> = None;
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok == "-extra" || tok == "--" {
            break;
        }
        if tok == "+S" {
            if let Some(val) = tokens.get(i + 1) {
                s_spec = Some(val.clone());
                i += 2;
                continue;
            }
        } else if let Some(rest) = tok.strip_prefix("+S")
            && !rest.is_empty()
            && rest.as_bytes()[0].is_ascii_digit()
        {
            s_spec = Some(rest.to_owned());
        }
        i += 1;
    }
    if s_spec.is_none() {
        for var in ["DREAM_SCHEDULERS", "SCHEDULERS"] {
            if let Ok(v) = std::env::var(var)
                && !v.trim().is_empty()
            {
                s_spec = Some(v.trim().to_owned());
                break;
            }
        }
    }
    if let Some(spec) = s_spec {
        if let Some((tot_s, on_s)) = spec.split_once(':') {
            let tot = tot_s.parse::<usize>().unwrap_or(1).clamp(1, 1024);
            let on = on_s.parse::<usize>().unwrap_or(tot).clamp(1, tot);
            return (tot, on);
        }
        if let Ok(n) = spec.parse::<usize>() {
            let tot = n.clamp(1, 1024);
            return (tot, tot);
        }
    }
    if default_single {
        (1, 1)
    } else {
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get().clamp(1, 1024));
        (cpus, cpus)
    }
}

/// How the installed hooks reach a distribution node.
pub(crate) enum CoreDistAttachment {
    /// Not distributed, and `net_kernel:start/1,2` cannot start a node (`dreamvm run`).
    Unavailable,
    /// A `-sname`/`-name` boot node, fixed for the VM's lifetime.
    #[cfg(feature = "distribution")]
    Boot {
        prepared: PreparedNode,
        longnames: bool,
        bringup: Arc<DistBringup>,
    },
    /// Not distributed yet; `net_kernel:start/1,2` starts a node from this configuration.
    #[cfg(feature = "distribution")]
    OnDemand(Arc<DistBringup>),
}

/// The subsystems installed on the runner's VM, kept for the VM's lifetime.
pub(crate) struct CoreVmSubsystems {
    /// Distribution.
    #[cfg(feature = "distribution")]
    pub(crate) node: Arc<NodeVmHooks>,
    /// The `dreamvm:spawn_native/2,3` host of registered services and native `os_mon` workers.
    _native_children: NativeChildAttachment,
}

#[cfg(feature = "distribution")]
struct CoreVmNodeIdentity {
    dir: Arc<PidSlotDirectory>,
    code_server: Arc<CodeServer>,
}

#[cfg(feature = "distribution")]
impl NodeVmIdentity for CoreVmNodeIdentity {
    fn current(&self) -> VmIdentity {
        self.code_server.local_vm_identity()
    }

    fn adopt(&self, identity: VmIdentity) {
        self.dir.set_local_node_atom(identity.node_atom_id);
        self.code_server.set_local_vm_identity(identity);
    }
}

/// Installs distribution (when enabled) and `dreamvm:spawn_native/2,3` host onto `vm`.
pub(crate) fn install_core_vm_subsystems(
    vm: &CoreVm,
    attachment: CoreDistAttachment,
    tokio_handle: Option<tokio::runtime::Handle>,
) -> CoreVmSubsystems {
    let (node_name, creation) = ("nonode@nohost".to_owned(), 0);
    let nodes = Arc::clone(&vm.code_server().nodes);

    #[cfg(feature = "distribution")]
    let node = {
        let (boot, bringup) = match attachment {
            CoreDistAttachment::Unavailable => (None, None),
            CoreDistAttachment::Boot {
                prepared,
                longnames,
                bringup,
            } => (
                Some(BootNode::Prepared {
                    prepared,
                    longnames,
                }),
                Some(bringup),
            ),
            CoreDistAttachment::OnDemand(bringup) => (None, Some(bringup)),
        };
        let n = Arc::new(NodeVmHooks::new(
            NodeVmParts {
                dir: Arc::clone(vm.dir()),
                atoms: Arc::clone(vm.atoms()),
                nodes: Arc::clone(&nodes),
                identity: Arc::new(CoreVmNodeIdentity {
                    dir: Arc::clone(vm.dir()),
                    code_server: vm.code_server(),
                }),
            },
            boot,
            bringup.map(|b| b as Arc<dyn NodeBringup>),
            tokio_handle,
        ));
        if vm
            .install_external_subsystem_hooks(Arc::clone(&n) as Arc<dyn CoreSubsystemHooks>)
            .is_err()
        {
            unreachable!("a VM's subsystem hooks are installed once, when it boots");
        }
        n
    };
    #[cfg(not(feature = "distribution"))]
    let _ = (attachment, tokio_handle);

    let native_children = NativeChildAttachment::attach(
        AttachedVm {
            node_name,
            creation,
            dir: Arc::clone(vm.dir()),
            atoms: Arc::clone(vm.atoms()),
            nodes,
            resources: vm.code_server().resources.clone(),
            code_server_view: Some(vm.code_server_view()),
        },
        VmNativeChildren {
            types: &dreamvm_host_runtime::core_vm::OS_MON_NATIVE_CHILD_TYPES,
            start: dreamvm_host_runtime::core_vm::os_mon_native_child,
        },
    )
    .expect("a CoreDreamNode name is a valid node name");

    if let Some(hooks) = DEV_MODE_HOOKS.get()
        && (hooks.is_active)()
    {
        (hooks.attach_live_node)(vm, native_children.node().clone());
    }
    let cs_arc = vm.code_server();
    crate::daemon_cmd::register_live_crashdump_vm(vm.dir(), Some(&cs_arc), vm.atoms());
    CoreVmSubsystems {
        #[cfg(feature = "distribution")]
        node,
        _native_children: native_children,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_cmd_on_core_vm(
    run_target: &RunTarget,
    resolved: &Path,
    module: &str,
    function: &str,
    arity: u32,
    args: &[erly_etf::Term],
    code_path: CodePath,
    bundle: &RuntimeBundle,
    boot_args: Option<Vec<String>>,
    mode: CoreEngineMode,
    slice_policy: dreamvm_host_runtime::core_vm::CoreSlicePolicy,
) -> ExitCode {
    std::thread::scope(|s| {
        match std::thread::Builder::new()
            .name("dreamvm-core-run".into())
            .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                dreamvm_alloc::use_thread_caches();
                run_cmd_on_core_vm_inner(
                    run_target,
                    resolved,
                    module,
                    function,
                    arity,
                    args,
                    code_path,
                    bundle,
                    boot_args,
                    mode,
                    slice_policy,
                )
            }) {
            Ok(h) => match h.join() {
                Ok(code) => code,
                Err(payload) => std::panic::resume_unwind(payload),
            },
            Err(err) => {
                eprintln!("error: failed to spawn scheduler thread: {err}");
                ExitCode::from(EXIT_INTERNAL)
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn run_cmd_on_core_vm_inner(
    run_target: &RunTarget,
    resolved: &Path,
    module: &str,
    function: &str,
    arity: u32,
    args: &[erly_etf::Term],
    mut code_path: CodePath,
    bundle: &RuntimeBundle,
    boot_args: Option<Vec<String>>,
    mode: CoreEngineMode,
    slice_policy: dreamvm_host_runtime::core_vm::CoreSlicePolicy,
) -> ExitCode {
    let Ok(arity_u8) = u8::try_from(arity) else {
        eprintln!("error: MFA arity {arity} exceeds maximum BEAM arity (255)");
        return ExitCode::from(EXIT_LOAD_ERROR);
    };

    let has_kernel_ebin = code_path.get_path().iter().any(|p| {
        p.parent()
            .and_then(|parent| parent.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "kernel" || n.starts_with("kernel-"))
    });
    if !has_kernel_ebin {
        let (otp_ebins, embedded_otp, _) = daemon_cmd::discover_otp_ebins_for_core_vm(None, bundle);
        if !otp_ebins.is_empty() {
            code_path.add_paths(otp_ebins);
        }
        if let Some(arch) = embedded_otp {
            code_path.add_embedded_archive(arch);
        }
    }

    let (sched_total, sched_online) = parse_schedulers_from_tokens_and_env(&[], true);
    let mut vm = match build_core_vm_configured(
        mode,
        sched_total,
        sched_online,
        CoreVmLimits {
            slice_policy,
            ..CoreVmLimits::default()
        },
        std::sync::Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
    ) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(EXIT_INTERNAL);
        }
    };
    let _hooks = install_core_vm_subsystems(&vm, CoreDistAttachment::Unavailable, None);
    vm.configure_code_path(code_path.clone());

    let load_res = match run_target {
        RunTarget::File => vm.load_file(resolved),
        RunTarget::Module(target_mod) => {
            let mod_name = target_mod.as_str();
            if vm
                .atoms()
                .lookup(mod_name)
                .and_then(|a| vm.code_server().active_id_of(a))
                .is_some()
            {
                Ok(mod_name.to_owned())
            } else {
                match code_path.resolve_module(target_mod) {
                    Ok(Some(res_mod)) => vm.load_bytes(&res_mod.bytes, mod_name),
                    Ok(None) => {
                        eprintln!("error: bundled module {mod_name:?} disappeared during load");
                        return ExitCode::from(EXIT_LOAD_ERROR);
                    }
                    Err(err) => {
                        eprintln!("error: could not read bundled module {mod_name:?}: {err}");
                        return ExitCode::from(EXIT_LOAD_ERROR);
                    }
                }
            }
        }
    };
    if let Err(err) = load_res {
        eprintln!("error: load failed for {}: {err}", resolved.display());
        return ExitCode::from(EXIT_LOAD_ERROR);
    }

    #[cfg(feature = "aot")]
    bind_preloaded_aot_modules(&vm.code_server());

    match vm.check_module_export(module, function, arity_u8) {
        Ok(()) => {}
        Err(false) => {
            eprintln!("error: no module named {module:?} was loaded");
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
        Err(true) => {
            eprintln!("error: {module}:{function}/{arity} is not exported");
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    }

    let outcome = match boot_args {
        Some(boot_args) => match vm.boot_through_init(&boot_args) {
            Ok(_) => {
                let atom = |name: &str| {
                    erly_symbols::Atom::from_utf8(name.as_bytes()).map(erly_etf::Term::Atom)
                };
                let (Ok(module_atom), Ok(function_atom)) = (atom(module), atom(function)) else {
                    eprintln!("error: {module}:{function} is not a valid atom pair");
                    return ExitCode::from(EXIT_USAGE);
                };
                let entry_args = erly_etf::Term::List {
                    elements: args.to_vec(),
                    tail: Box::new(erly_etf::Term::Nil),
                };
                vm.run_scheduled_etf(
                    "dreamvm_boot",
                    "call_entry",
                    &[module_atom, function_atom, entry_args],
                )
            }
            Err(err) => Err(err),
        },
        None => match vm.ensure_kernel_io() {
            Ok(()) => vm.run_scheduled_etf(module, function, args),
            Err(err) => {
                eprintln!("error: kernel I/O initialization failed: {err}");
                return ExitCode::from(EXIT_INTERNAL);
            }
        },
    };
    match outcome {
        Ok(CoreExecOutcome::Value(result)) => {
            if let Some(rendered) =
                crate::result_format::pretty_format_result(&mut vm, &result, bundle.otp_archive())
            {
                print!("{rendered}");
            } else {
                println!("{}", erly_syntax::dialect::Dialect::Erlang.term(&result));
            }
            ExitCode::from(EXIT_SUCCESS)
        }
        Ok(CoreExecOutcome::Halted(code)) => {
            ExitCode::from(daemon_cmd::halt_code_for_exit(&vm, code))
        }
        Ok(CoreExecOutcome::Exception { class, reason }) => {
            eprintln!(
                "error: runtime exception: {class}:{}\n[]",
                erly_syntax::dialect::Dialect::Erlang.term(&reason),
            );
            ExitCode::from(EXIT_EXCEPTION)
        }
        Err(CoreVmError::BeamLoad { label, detail }) => {
            eprintln!("error: load error ({label}): {detail}");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
        Err(other) => {
            eprintln!("error: runtime fault: {other}");
            ExitCode::from(EXIT_INTERNAL)
        }
    }
}
