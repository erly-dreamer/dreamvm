#![forbid(unsafe_code)]

//! Runner runtime execution adapter over [`VmIsolate`] (`ADR 0048` single runtime authority).

#[cfg(feature = "aot")]
use std::collections::HashMap;
#[cfg(feature = "cli")]
use std::path::Path;
#[cfg(feature = "cli")]
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};

#[cfg(feature = "distribution")]
use dreamvm_cluster::{
    BootNode, NodeBringup, NodeVmHooks, NodeVmIdentity, NodeVmParts, PreparedNode,
};
#[cfg(feature = "distribution")]
use dreamvm_core_actor::CoreSubsystemHooks;
#[cfg(feature = "distribution")]
use dreamvm_core_actor::PidSlotDirectory;
#[cfg(any(feature = "aot", feature = "distribution"))]
use dreamvm_core_code::CodeServer;
#[cfg(feature = "cli")]
use dreamvm_core_code::{CodePath, RuntimeBundle};
#[cfg(feature = "distribution")]
use dreamvm_core_heap::etf_wire::VmIdentity;
#[cfg(feature = "aot")]
use dreamvm_host_runtime::core_vm::CoreJitBackend;
#[cfg(feature = "cli")]
use dreamvm_host_runtime::core_vm::{ExecOutcome, IsolateBootError};
use dreamvm_host_runtime::core_vm::{PrevalidatedBootImage, VmIsolate, VmIsolateConfig};
use dreamvm_host_runtime::{AttachedVm, NativeChildAttachment, VmNativeChildren};

use crate::daemon_cmd;
#[cfg(feature = "distribution")]
use crate::daemon_cmd::DistBringup;
#[cfg(feature = "cli")]
use crate::{EXIT_EXCEPTION, EXIT_INTERNAL, EXIT_LOAD_ERROR, EXIT_SUCCESS, EXIT_USAGE, RunTarget};

static ACTIVE_BOOT_SNAPSHOT: OnceLock<&'static PrevalidatedBootImage> = OnceLock::new();

#[cfg(feature = "cli")]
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
    for &(_, blob) in dreamvm_host_runtime::RUNNER_SUPPORT_MODULES {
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
    /// Installs code-reload hooks onto a newly created [`VmIsolate`].
    pub install_on_core_vm: fn(&VmIsolate),
    /// Attaches the live [`dreamvm_host_runtime::Node`] to the active dev session.
    pub attach_live_node: fn(&VmIsolate, dreamvm_host_runtime::Node),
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
    /// The module's `CodeModule::aot_key` when the object was compiled.
    pub aot_key: [u8; 32],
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
        .map(|s| (s.aot_key, s.make_artifact))
        .collect()
}

#[cfg(feature = "aot")]
fn bind_preloaded_aot_modules(cs: &CodeServer) {
    let Some(&specs) = STATIC_AOT_MODULES.get() else {
        return;
    };
    let by_hash: HashMap<[u8; 32], fn() -> dreamvm_core_jit::StaticNativeArtifact> =
        specs.iter().map(|s| (s.aot_key, s.make_artifact)).collect();
    for mod_atom in cs.loaded_module_atoms() {
        if let Some(mod_id) = cs.active_id_of(mod_atom)
            && let Some(module) = cs.get_by_id(mod_id)
            && module.jit_keepalive_ref().is_none()
            && let Some(&make_fn) = by_hash.get(&module.aot_key())
        {
            let _ = dreamvm_core_jit::bind_static_aot_module(module, module.aot_key(), make_fn());
        }
    }
}

/// Execution tier selected for [`VmIsolate`].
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
            dreamvm_host_runtime::core_vm::SliceBudgetHandle::new(
                std::num::NonZeroU32::new(reduction_budget).map_or(
                    dreamvm_host_runtime::core_vm::SlicePolicy::Cooperative,
                    dreamvm_host_runtime::core_vm::SlicePolicy::Preemptive,
                ),
            ),
        )
    }

    fn multi_pool_beam_factory_with_handle(
        &self,
        slice_budget: dreamvm_host_runtime::core_vm::SliceBudgetHandle,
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
#[derive(Clone)]
struct AotOnlyCoreBackend {
    by_hash: Arc<dreamvm_core_jit::StaticAotArtifactMap>,
}

#[cfg(all(feature = "aot", not(feature = "jit")))]
impl AotOnlyCoreBackend {
    fn new() -> Self {
        Self {
            by_hash: Arc::new(static_aot_artifact_map()),
        }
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
        let mut runner = dreamvm_core_jit::AotRuntimeEngine::custom_beam_runner(
            Arc::clone(&self.by_hash),
            reduction_budget,
        );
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
        let mut runner = dreamvm_core_jit::AotRuntimeEngine::custom_beam_runner(
            Arc::clone(&self.by_hash),
            reduction_budget,
        );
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
            dreamvm_core_jit::AotRuntimeEngine::custom_beam_runner(
                Arc::clone(&map),
                reduction_budget,
            )
        }))
    }
}

/// Capacity limits and VM slice policy selected by `erl +P`, `+t`, `max_memory`, and `--slice-reductions`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CoreVmLimits {
    pub process: dreamvm_core_actor::ProcessLimit,
    pub atom: dreamvm_core_word::AtomLimit,
    pub slice_policy: dreamvm_host_runtime::core_vm::SlicePolicy,
    pub max_memory: Option<u64>,
}

pub(crate) const fn core_slice_policy_from_config(
    cfg: dreamvm_host_runtime::config::SlicePolicyConfig,
) -> dreamvm_host_runtime::core_vm::SlicePolicy {
    match cfg {
        dreamvm_host_runtime::config::SlicePolicyConfig::Preemptive(n) => {
            dreamvm_host_runtime::core_vm::SlicePolicy::Preemptive(n)
        }
        dreamvm_host_runtime::config::SlicePolicyConfig::Cooperative => {
            dreamvm_host_runtime::core_vm::SlicePolicy::Cooperative
        }
    }
}

#[cfg(feature = "cli")]
pub(crate) fn build_core_vm_configured(
    mode: CoreEngineMode,
    schedulers_total: usize,
    schedulers_online: usize,
    limits: CoreVmLimits,
    environment: std::sync::Arc<dreamvm_resources::env_store::EnvStore>,
) -> Result<VmIsolate, String> {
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
) -> Result<VmIsolate, String> {
    let total = schedulers_total.clamp(1, 1024);
    let online = schedulers_online.clamp(1, total);
    let cfg = VmIsolateConfig {
        schedulers: total,
        multi_threaded: total > 1,
        max_turns: usize::MAX,
        unicode_stdio: dreamvm_host_runtime::core_vm::host_locale_is_utf8(),
        seed: 0xC0DE_2905_2026,
        process_limit: limits.process.into(),
        atom_limit: limits.atom.into(),
        environment,
        slice_policy: limits.slice_policy,
    };
    let vm = if let Some(&snapshot) = ACTIVE_BOOT_SNAPSHOT.get() {
        VmIsolate::from_snapshot_with_config_and_memory_limit(snapshot, cfg, limits.max_memory)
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
            Some(frozen) => {
                VmIsolate::with_config_frozen_atoms_and_memory_limit(cfg, frozen, limits.max_memory)
            }
            None => VmIsolate::with_config_and_memory_limit(cfg, limits.max_memory),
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
) -> Result<VmIsolate, String> {
    let total = schedulers_total.clamp(1, 1024);
    let online = schedulers_online.clamp(1, total);
    let cfg = VmIsolateConfig {
        schedulers: total,
        multi_threaded: total > 1,
        max_turns: usize::MAX,
        unicode_stdio: dreamvm_host_runtime::core_vm::host_locale_is_utf8(),
        seed: 0xC0DE_2905_2026,
        process_limit: limits.process.into(),
        atom_limit: limits.atom.into(),
        environment,
        slice_policy: limits.slice_policy,
    };
    let vm =
        VmIsolate::from_snapshot_with_config_and_memory_limit(snapshot, cfg, limits.max_memory)
            .map_err(|e| format!("failed to restore cached boot snapshot: {e}"))?;
    finish_core_vm_setup(vm, mode, online, jit_startup_grace)
}

fn finish_core_vm_setup(
    mut vm: VmIsolate,
    mode: CoreEngineMode,
    online: usize,
    jit_startup_grace: Option<Arc<core::sync::atomic::AtomicBool>>,
) -> Result<VmIsolate, String> {
    vm.claim_os_signals(daemon_cmd::route_os_signal)
        .map_err(|e| format!("failed to claim OS signals: {e}"))?;
    // A restored boot snapshot may already hold some of these modules.
    for &(mod_name, bytes) in dreamvm_host_runtime::RUNNER_SUPPORT_MODULES {
        if vm
            .atoms()
            .lookup(mod_name)
            .and_then(|a| vm.code_server().active_id_of(a))
            .is_none()
        {
            vm.load_bytes(bytes, mod_name)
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
    if let Err((used, limit)) = vm.check_memory_limit() {
        return Err(format!(
            "VM memory usage ({used} bytes) exceeds configured max_memory limit ({limit} bytes)"
        ));
    }
    Ok(vm)
}

/// How the installed hooks reach a distribution node.
pub(crate) enum CoreDistAttachment {
    /// Not distributed, and `net_kernel:start/1,2` cannot start a node (`dreamvm run`).
    #[cfg(any(feature = "cli", test, not(feature = "distribution")))]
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
    /// The `dreamvm_native:spawn_link/2,3` host of registered services and native `os_mon` workers.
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

/// Applies `[logging]` to the VM's log backend: the size of its recent-event
/// ring, which crash dumps read back, and its primary threshold, the level
/// OTP's logger starts at.
fn configure_vm_logging(vm: &VmIsolate, logging: &dreamvm_host_runtime::config::LoggingConfig) {
    vm.logging_backend().configure(
        logging.ring_capacity,
        dreamvm_host_runtime::logging::Threshold::from_atom_name(&logging.level)
            .unwrap_or_default(),
    );
}

/// Installs distribution (when enabled) and `dreamvm_native:spawn_link/2,3` host onto `vm`,
/// and applies `[logging]` to its log backend.
pub(crate) fn install_core_vm_subsystems(
    vm: &VmIsolate,
    attachment: CoreDistAttachment,
    tokio_handle: Option<tokio::runtime::Handle>,
    logging: &dreamvm_host_runtime::config::LoggingConfig,
) -> CoreVmSubsystems {
    configure_vm_logging(vm, logging);
    let (node_name, creation) = ("nonode@nohost".to_owned(), 0);
    let nodes = Arc::clone(&vm.code_server().nodes);

    #[cfg(feature = "distribution")]
    let node = {
        let (boot, bringup) = match attachment {
            #[cfg(any(feature = "cli", test))]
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
    crate::daemon_cmd::register_live_crashdump_vm(
        vm.dir(),
        Some(&cs_arc),
        vm.atoms(),
        &vm.logging_backend(),
    );
    CoreVmSubsystems {
        #[cfg(feature = "distribution")]
        node,
        _native_children: native_children,
    }
}

#[cfg(feature = "cli")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_cmd_on_core_vm(
    run_target: &RunTarget,
    resolved: &Path,
    module: &str,
    function: &str,
    arity: u32,
    args: &[erly_etf::Term],
    code_path: CodePath,
    vm_config: &dreamvm_host_runtime::config::VmConfig,
    bundle: &RuntimeBundle,
    boot_args: Option<Vec<String>>,
    mode: CoreEngineMode,
) -> ExitCode {
    std::thread::scope(|s| {
        match std::thread::Builder::new()
            .name("dreamvm-core-run".into())
            .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                dreamvm_alloc::use_thread_caches();
                run_cmd_on_core_vm_inner(
                    run_target, resolved, module, function, arity, args, code_path, vm_config,
                    bundle, boot_args, mode,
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

#[cfg(feature = "cli")]
#[allow(clippy::too_many_arguments)]
fn run_cmd_on_core_vm_inner(
    run_target: &RunTarget,
    resolved: &Path,
    module: &str,
    function: &str,
    arity: u32,
    args: &[erly_etf::Term],
    mut code_path: CodePath,
    vm_config: &dreamvm_host_runtime::config::VmConfig,
    bundle: &RuntimeBundle,
    boot_args: Option<Vec<String>>,
    mode: CoreEngineMode,
) -> ExitCode {
    let Ok(arity_u8) = u8::try_from(arity) else {
        eprintln!("error: MFA arity {arity} exceeds maximum BEAM arity (255)");
        return ExitCode::from(EXIT_LOAD_ERROR);
    };

    let vm_settings = match daemon_cmd::resolve_run_vm_settings(vm_config) {
        Ok(settings) => settings,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(err.exit_code());
        }
    };
    let config_otp_root = vm_config.toolchain_otp_root.as_deref();
    let max_memory = vm_settings.limits.max_memory;

    let has_kernel_ebin = code_path.get_path().iter().any(|p| {
        p.parent()
            .and_then(|parent| parent.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "kernel" || n.starts_with("kernel-"))
    });
    if !has_kernel_ebin {
        let (otp_ebins, embedded_otp, _) =
            daemon_cmd::discover_otp_ebins_for_core_vm(None, config_otp_root, bundle);
        if !otp_ebins.is_empty() {
            code_path.add_paths(otp_ebins);
        }
        if let Some(arch) = embedded_otp {
            code_path.add_embedded_archive(arch);
        }
    }

    let mut boot_args = boot_args;
    let mut elixir_entries: Vec<std::path::PathBuf> = Vec::new();
    let elixir_from_env_or_bundle = match daemon_cmd::append_elixir_paths(
        &mut elixir_entries,
        vm_config.toolchain_elixir_root.as_deref(),
        bundle,
    ) {
        Ok(present) => present,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(err.exit_code());
        }
    };
    if !elixir_entries.is_empty() {
        code_path.add_paths(elixir_entries);
    }
    let elixir_present = elixir_from_env_or_bundle
        || boot_args
            .as_ref()
            .is_some_and(|args| args.iter().any(|a| a == "-elixir_root"))
        || matches!(
            code_path.resolve_module_name_cow("Elixir.Enum"),
            Ok(Some(_))
        );
    if elixir_present
        && let Some(ebin) = dreamvm_host_runtime::add_elixir_support_path(&mut code_path)
        && let Some(args) = boot_args.as_mut()
    {
        args.push("-pz".to_owned());
        args.push(ebin.to_string_lossy().into_owned());
    }

    let mut vm = match build_core_vm_configured(
        mode,
        vm_settings.scheduler_total,
        vm_settings.scheduler_online,
        vm_settings.limits,
        std::sync::Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
    ) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(if max_memory.is_some() {
                EXIT_LOAD_ERROR
            } else {
                EXIT_INTERNAL
            });
        }
    };
    vm.dir()
        .set_dirty_cpu_schedulers(vm_settings.dirty_cpu_total, vm_settings.dirty_cpu_online);
    vm.dir()
        .set_dirty_io_schedulers(vm_settings.dirty_io_schedulers);
    vm.dir().set_async_threads(vm_settings.async_threads);
    if let Some(ets_quota) = vm_settings.ets_quota {
        #[cfg(feature = "ets")]
        vm.ets_registry().set_max_tables(ets_quota);
    }
    if let Some(ets_limit) = vm_settings.ets_limit {
        vm.dir().set_ets_limit(ets_limit as usize);
    }
    if let Some(port_max) = vm_settings.port_limit {
        #[cfg(feature = "ports")]
        vm.port_host().set_max_ports(port_max);
        vm.dir().set_port_limit(port_max);
    }
    let _hooks = install_core_vm_subsystems(
        &vm,
        CoreDistAttachment::Unavailable,
        None,
        &vm_config.logging,
    );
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
            Err(IsolateBootError::Halted { status }) => Ok(ExecOutcome::Halted(status)),
            Err(err) => {
                eprintln!("error: kernel I/O initialization failed: {err}");
                return ExitCode::from(EXIT_INTERNAL);
            }
        },
    };
    match outcome {
        Ok(ExecOutcome::Value(result)) => {
            if let Some(rendered) =
                crate::result_format::pretty_format_result(&mut vm, &result, bundle.otp_archive())
            {
                print!("{rendered}");
            } else {
                println!("{}", erly_syntax::dialect::Dialect::Erlang.term(&result));
            }
            ExitCode::from(EXIT_SUCCESS)
        }
        Ok(ExecOutcome::Halted(code)) => ExitCode::from(daemon_cmd::halt_code_for_exit(&vm, code)),
        Ok(ExecOutcome::Exception { class, reason }) => {
            eprintln!(
                "error: runtime exception: {class}:{}\n[]",
                erly_syntax::dialect::Dialect::Erlang.term(&reason),
            );
            ExitCode::from(EXIT_EXCEPTION)
        }
        Err(IsolateBootError::BeamLoad { label, detail }) => {
            eprintln!("error: load error ({label}): {detail}");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
        Err(other) => {
            eprintln!("error: runtime fault: {other}");
            ExitCode::from(EXIT_INTERNAL)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_host_runtime::logging::{Level, LogEvent, Threshold};

    /// `dreamvm run` and the daemon both attach their VM through
    /// `install_core_vm_subsystems`, which sizes the VM's log ring and sets
    /// its level from `[logging]`.
    #[test]
    fn installing_the_vm_subsystems_applies_the_logging_config() {
        let vm = VmIsolate::new();
        let logging = dreamvm_host_runtime::config::LoggingConfig {
            level: "warning".to_owned(),
            ring_capacity: 2,
            ..dreamvm_host_runtime::config::LoggingConfig::default()
        };
        let _hooks =
            install_core_vm_subsystems(&vm, CoreDistAttachment::Unavailable, None, &logging);
        let backend = vm.logging_backend();
        for message in ["one", "two", "three"] {
            backend.emit(LogEvent::new(Level::Error, message, Vec::new()));
        }
        let kept: Vec<_> = backend
            .recent_events()
            .into_iter()
            .map(|event| event.message)
            .collect();
        assert_eq!(
            kept,
            ["two", "three"],
            "the ring keeps ring_capacity events"
        );
        assert_eq!(backend.primary_level(), Threshold::Level(Level::Warning));
    }
}
