#![forbid(unsafe_code)]

//! Cranelift-free, `memmap2`-free runtime types, error definitions, static AOT binding,
//! and `.text` AOT execution driver (built unconditionally and selected via the `aot-runtime`
//! marker feature).

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use dreamvm_core_actor::{
    Actor, ActorHot, ExecutionHome, LocalTimerWheel, TurnOutcome, TurnOutcomeView, XRegFile,
};
use dreamvm_core_code::{
    CodeModule, CodeServer, FAULT_BAD_PC, FAULT_UNCAUGHT_EXCEPTION, JIT_FUNC_INSN_LIMIT, NUM_F_REGS,
};
use dreamvm_core_exec::beam_ops::BeamExecResult;
use dreamvm_core_exec::interp::{InterpTurnEnv, run_turn_with_kernel_osr_tracked};
use dreamvm_core_word::{AtomTable, RawWord};

use crate::helpers::{
    JitRustEnv, JitTurnCtx, RAW_KIND_INTERPRET, RAW_KIND_MODULE_SWITCH, RawOutcomePair,
};
use crate::safe_aot_entry::StaticNativeArtifact;
#[cfg(feature = "jit")]
use crate::safe_loader::SealedNativeArtifact;

/// Hard ceiling on single-module native code bytes (`16 MiB`, accommodating large OTP generated tables like `unicode_util`).
pub const MAX_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;

/// Linked AOT artifact factories keyed by the loaded BEAM digest.
pub type StaticAotArtifactMap = HashMap<[u8; 32], fn() -> StaticNativeArtifact>;

#[derive(Debug)]
pub enum SafeLoaderError {
    EmptyCode,
    CodeTooLarge { len: usize, max: usize },
    UnexpectedRelocations(usize),
    UnexpectedTraps(usize),
    UnexpectedStackMaps(usize),
    EntryOutOfBounds { offset: usize, len: usize },
    SignatureMismatch { expected: u8, actual: u8 },
    UnalignedStaticEntry(u64),
    MmapFailed(std::io::Error),
}

impl core::fmt::Display for SafeLoaderError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::EmptyCode => f.write_str("empty native code buffer"),
            Self::CodeTooLarge { len, max } => {
                write!(f, "native code buffer ({len} B) exceeds max ({max} B)")
            }
            Self::UnexpectedRelocations(n) => {
                write!(
                    f,
                    "native artifact producer reported {n} unresolved external relocations"
                )
            }
            Self::UnexpectedTraps(n) => {
                write!(
                    f,
                    "native artifact producer reported {n} hardware trap sites"
                )
            }
            Self::UnexpectedStackMaps(n) => {
                write!(f, "native artifact producer reported {n} stackmaps")
            }
            Self::EntryOutOfBounds { offset, len } => {
                write!(
                    f,
                    "JIT entry offset {offset} out of bounds for {len} B RX region"
                )
            }
            Self::SignatureMismatch { expected, actual } => {
                write!(
                    f,
                    "sealed native artifact ABI signature tag {actual} does not match expected {expected}"
                )
            }
            Self::UnalignedStaticEntry(addr) => {
                write!(
                    f,
                    "static .text AOT entry {addr:#x} is null or violates 4-byte tag alignment"
                )
            }
            Self::MmapFailed(e) => write!(f, "W^X mmap/mprotect failed: {e}"),
        }
    }
}

impl std::error::Error for SafeLoaderError {}

#[derive(Debug)]
pub enum JitCompileError {
    HostIsaUnavailable(&'static str),
    CodegenError(String),
    LoaderError(SafeLoaderError),
    /// The compilation unit was not admitted by native compilation (empty, larger than
    /// [`JIT_FUNC_INSN_LIMIT`], or carrying debug-breakpoint or coverage instrumentation
    /// disallowed for that compilation path); it stays interpreted.
    NotAdmitted {
        insns: usize,
    },
    /// The module does not take the native code: it was cleared since the code's
    /// compilation began, retired earlier code of the same unit, or runs code that was
    /// published first and that the caller cannot use.
    NotPublished,
    /// The host MFA driver starts a fresh actor and only accepts immediate words.
    NonImmediateMfaArgument {
        index: usize,
    },
    /// The host MFA driver ran `turns` scheduler turns without the call finishing, which is
    /// not the same as the function being missing: that answers `Ok(None)`.
    MfaTurnLimit {
        turns: usize,
    },
    /// Offline AOT compilation encountered an immediate atom ID above `FrozenAtomBase::len()`.
    UnfrozenAtom {
        atom_id: u32,
        frozen_len: usize,
    },
    /// Pre-linked `.text` AOT artifact's `aot_key` did not match [`CodeModule::aot_key`]
    /// (or was the uninitialized all-zero digest).
    AotKeyMismatch,
    /// Pre-linked `.text` AOT artifact's `fast_rx_addrs` length did not match `CodeModule::func_fast_rx_ptrs`.
    AotFastSlotsMismatch {
        expected: usize,
        got: usize,
    },
}

impl JitCompileError {
    /// Whether the unit simply stays interpreted, with nothing wrong.
    #[must_use]
    pub const fn leaves_interpreted(&self) -> bool {
        matches!(self, Self::NotAdmitted { .. } | Self::NotPublished)
    }
}

impl core::fmt::Display for JitCompileError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::HostIsaUnavailable(msg) => write!(f, "host ISA unavailable: {msg}"),
            Self::CodegenError(msg) => write!(f, "Cranelift codegen failed: {msg}"),
            Self::LoaderError(e) => write!(f, "safe loader error: {e}"),
            Self::NotAdmitted { insns } => {
                if *insns == 0 {
                    f.write_str("unit has 0 instructions and is not admitted by native compilation")
                } else if *insns > JIT_FUNC_INSN_LIMIT {
                    write!(
                        f,
                        "unit of {insns} instructions exceeds the JIT's per-function limit {JIT_FUNC_INSN_LIMIT}"
                    )
                } else {
                    write!(
                        f,
                        "unit of {insns} instructions is not admitted by native compilation (debug breakpoints or coverage instrumentation active)"
                    )
                }
            }
            Self::NotPublished => f.write_str(
                "module was cleared or runs other native code, so the unit's code was not published",
            ),
            Self::NonImmediateMfaArgument { index } => {
                write!(
                    f,
                    "host MFA argument {index} must be an immediate BEAM word"
                )
            }
            Self::MfaTurnLimit { turns } => write!(
                f,
                "host MFA call did not finish within {turns} scheduler turns"
            ),
            Self::UnfrozenAtom {
                atom_id,
                frozen_len,
            } => write!(
                f,
                "module references unfrozen runtime atom id {atom_id} (FrozenAtomBase len = {frozen_len})"
            ),
            Self::AotKeyMismatch => {
                f.write_str("AOT artifact key does not match the loaded module's `aot_key`")
            }
            Self::AotFastSlotsMismatch { expected, got } => write!(
                f,
                "AOT artifact fast-entry slot count ({got}) does not match CodeModule ({expected})"
            ),
        }
    }
}

impl std::error::Error for JitCompileError {}

pub(crate) fn check_mfa_args(args: &[RawWord]) -> Result<(), JitCompileError> {
    use dreamvm_core_word::{TAG_IMM, TAG_SMALL};

    match args
        .iter()
        .position(|word| !matches!(word.tag(), TAG_SMALL | TAG_IMM))
    {
        Some(index) => Err(JitCompileError::NonImmediateMfaArgument { index }),
        None => Ok(()),
    }
}

/// Single-function safety cap in loaded instructions. Modules of any total size
/// are admitted via per-function compilation; modules up to
/// [`JIT_WHOLE_MODULE_LIMIT`] lower as one multi-entry Cranelift unit.
pub use dreamvm_core_code::{
    JIT_FUNC_INSN_LIMIT as JIT_UNIT_INSN_LIMIT,
    JIT_WHOLE_MODULE_INSN_LIMIT as JIT_WHOLE_MODULE_LIMIT,
};

/// Whether the JIT admits `module` (whole-module for `<= 512` insns, or per-function for any
/// larger module with at least one function `<= 8,192` insns and no line-breakpoint sites).
#[must_use]
pub fn admits(module: &CodeModule) -> bool {
    if module.insns.is_empty() || !module.debug_line_sites.is_empty() {
        return false;
    }
    if module.uses_whole_module_jit() {
        return module.insns.len() <= JIT_FUNC_INSN_LIMIT;
    }
    (0..module.functions.len()).any(|idx| admits_function(module, idx))
}

/// Whether the JIT admits function `func_idx` of `module` as a single compilation unit.
#[must_use]
pub fn admits_function(module: &CodeModule, func_idx: usize) -> bool {
    if !module.debug_line_sites.is_empty() {
        return false;
    }
    module
        .function_pc_range(func_idx)
        .is_some_and(|(s, e)| e > s && (e - s) <= JIT_FUNC_INSN_LIMIT)
}

/// Executable native code backing for a [`CompiledModule`]: either a W^X `memmap2` JIT buffer
/// (`SealedNativeArtifact`, when `feature = "jit"` is enabled) or pre-linked Tier-1 `.text`
/// AOT symbols (`StaticNativeArtifact`).
pub(crate) enum CompiledArtifact {
    #[cfg(feature = "jit")]
    Wx(SealedNativeArtifact),
    Static(StaticNativeArtifact),
}

impl CompiledArtifact {
    #[inline]
    pub fn code_len(&self) -> usize {
        match self {
            #[cfg(feature = "jit")]
            Self::Wx(s) => s.code_len(),
            Self::Static(_) => 0,
        }
    }

    #[inline]
    pub fn entry_rx_addr(&self, entry_offset: usize) -> Result<u64, SafeLoaderError> {
        match self {
            #[cfg(feature = "jit")]
            Self::Wx(s) => s.entry_rx_addr(entry_offset),
            Self::Static(st) => {
                if entry_offset != 0 {
                    return Err(SafeLoaderError::EntryOutOfBounds {
                        offset: entry_offset,
                        len: 1,
                    });
                }
                Ok(st.entry_rx_addr())
            }
        }
    }

    #[inline]
    pub(crate) fn enter_jit_module(
        &self,
        actor_hot: &mut ActorHot,
        ctx: &mut JitTurnCtx<'_, '_>,
    ) -> Result<RawOutcomePair, SafeLoaderError> {
        match self {
            #[cfg(feature = "jit")]
            Self::Wx(s) => s.enter_jit_module(actor_hot, ctx),
            Self::Static(st) => Ok(st.enter_static_module(actor_hot, ctx)),
        }
    }
}

/// Compiled native module pairing a W^X-sealed RX or static `.text` AOT artifact with optional disassembly.
pub struct CompiledModule {
    pub(crate) artifact: CompiledArtifact,
    pub disasm: String,
    pub inline_fast_ops: usize,
    pub helper_callouts_emitted: usize,
    /// Per-function byte offsets into `artifact` for `CallConv::Tail` fast entries (`Wx` mode).
    #[cfg(feature = "jit")]
    pub(crate) fast_func_offsets: Vec<Option<usize>>,
    /// Host capability surface under which inline BIF lowering was validated.
    pub(crate) sandbox_surface: dreamvm_core_code::SandboxSurface,
}

impl CompiledModule {
    /// Length of the mapped native code, or zero for a linked AOT module.
    pub fn code_len(&self) -> usize {
        self.artifact.code_len()
    }

    /// Wraps a pre-linked Tier-1 `.text` AOT [`StaticNativeArtifact`] (`0` runtime JIT, `0` `mmap`).
    #[must_use]
    fn from_static_aot(artifact: StaticNativeArtifact) -> Self {
        let sandbox_surface = artifact.sandbox_surface();
        Self {
            artifact: CompiledArtifact::Static(artifact),
            disasm: String::new(),
            inline_fast_ops: 0,
            helper_callouts_emitted: 0,
            #[cfg(feature = "jit")]
            fast_func_offsets: Vec::new(),
            sandbox_surface,
        }
    }

    /// Whether the code was compiled for `surface` or a lower one.
    #[inline]
    pub(crate) fn runs_on(&self, surface: dreamvm_core_code::SandboxSurface) -> bool {
        self.sandbox_surface as u8 <= surface as u8
    }

    pub(crate) fn fast_rx_addrs(&self) -> Result<Vec<u64>, JitCompileError> {
        match &self.artifact {
            CompiledArtifact::Static(st) => Ok(st.fast_rx_addrs().to_vec()),
            #[cfg(feature = "jit")]
            CompiledArtifact::Wx(wx) => self
                .fast_func_offsets
                .iter()
                .map(|offset| {
                    offset.map_or(Ok(0), |offset| {
                        wx.entry_rx_addr(offset)
                            .map_err(JitCompileError::LoaderError)
                    })
                })
                .collect(),
        }
    }

    #[cfg(feature = "jit")]
    pub(crate) fn fast_func_rx_addr(
        &self,
        func_idx: usize,
    ) -> Result<Option<u64>, JitCompileError> {
        if let CompiledArtifact::Static(st) = &self.artifact {
            return Ok(st
                .fast_rx_addrs()
                .get(func_idx)
                .copied()
                .filter(|&addr| addr != 0));
        }
        let Some(Some(off)) = self.fast_func_offsets.get(func_idx).copied() else {
            return Ok(None);
        };
        self.artifact
            .entry_rx_addr(off)
            .map(Some)
            .map_err(JitCompileError::LoaderError)
    }
}

/// Binds a pre-linked Tier-1 `.text` AOT [`StaticNativeArtifact`] to `module` after verifying
/// `module.aot_key() == expected_aot_key`, publishing its entry and fast pointers so native
/// execution enters `.text` immediately with `0` runtime compilation and `0` `mmap` syscalls.
///
/// A module that already runs whole-module native code keeps it, and that code is returned.
/// One that runs native code by function, or whose native code was retired, takes no
/// artifact: [`JitCompileError::NotPublished`].
pub fn bind_static_aot_module(
    module: &CodeModule,
    expected_aot_key: [u8; 32],
    artifact: StaticNativeArtifact,
) -> Result<Arc<CompiledModule>, JitCompileError> {
    let epoch = module.jit_epoch();
    if module.coverage.is_some() {
        return Err(JitCompileError::NotAdmitted {
            insns: module.insns.len(),
        });
    }
    if expected_aot_key == [0u8; 32] || module.aot_key() != expected_aot_key {
        return Err(JitCompileError::AotKeyMismatch);
    }
    if artifact.fast_rx_addrs().len() != module.fast_jit_slots_len() {
        return Err(JitCompileError::AotFastSlotsMismatch {
            expected: module.fast_jit_slots_len(),
            got: artifact.fast_rx_addrs().len(),
        });
    }
    let compiled = Arc::new(CompiledModule::from_static_aot(artifact));
    if compiled.publish_module(module, epoch)? {
        return Ok(compiled);
    }
    published_module(module).ok_or(JitCompileError::NotPublished)
}

/// The whole-module native code `module` runs.
pub(crate) fn published_module(module: &CodeModule) -> Option<Arc<CompiledModule>> {
    if module.module_rx_entry(core::sync::atomic::Ordering::Acquire) == 0 {
        return None;
    }
    Arc::clone(module.jit_keepalive_ref()?).downcast().ok()
}

/// The native code `module` runs at `pc`, if a turn may enter it on `surface`.
#[inline]
pub(crate) fn enterable_code(
    module: &CodeModule,
    pc: u32,
    surface: dreamvm_core_code::SandboxSurface,
) -> Option<&CompiledModule> {
    module
        .jit_keepalive_for_pc(pc)?
        .downcast_ref::<CompiledModule>()
        .filter(|code| code.runs_on(surface))
}

/// [`enterable_code`], after binding the module's linked artifact if it has one for
/// `surface` and no native code yet.
fn bound_aot_code<'m>(
    by_hash: &StaticAotArtifactMap,
    module: &'m CodeModule,
    pc: u32,
    surface: dreamvm_core_code::SandboxSurface,
) -> Option<&'m CompiledModule> {
    if module.jit_keepalive_ref().is_none()
        && let Some(&make_fn) = by_hash.get(&module.aot_key())
    {
        let artifact = make_fn();
        if artifact.sandbox_surface() as u8 <= surface as u8 {
            let _ = bind_static_aot_module(module, module.aot_key(), artifact);
        }
    }
    enterable_code(module, pc, surface)
}

/// Execution telemetry recorded by `JitEngine` and [`AotRuntimeEngine`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TieredExecStats {
    pub interp_turns: u64,
    pub native_turns: u64,
    pub tiered_compilations: u64,
    pub native_ext_calls: u64,
    pub helper_callouts: u64,
}

/// The module instances an engine's code cache has entries for. Artifacts do not tell
/// when an instance is gone: copies of a module share them.
pub(crate) struct CachedInstances {
    modules: HashMap<u64, Weak<CodeModule>>,
    /// The number of instances at which [`Self::sweep`] next drops the dead ones.
    pub(crate) sweep_at: usize,
}

impl CachedInstances {
    const MIN_SWEEP: usize = 256;

    pub(crate) fn new() -> Self {
        Self {
            modules: HashMap::new(),
            sweep_at: Self::MIN_SWEEP,
        }
    }

    pub(crate) fn insert(&mut self, module: &Arc<CodeModule>) {
        self.modules
            .entry(module.instance_id())
            .or_insert_with(|| Arc::downgrade(module));
    }

    pub(crate) fn contains(&self, instance_id: u64) -> bool {
        self.modules.contains_key(&instance_id)
    }

    #[cfg(feature = "jit")]
    pub(crate) fn len(&self) -> usize {
        self.modules.len()
    }

    /// Drops the dead instances once enough of them can have gathered, and returns
    /// whether it did; the cache then drops their code. Every copied code server brings
    /// new instances, so the cache would otherwise grow with each of them.
    pub(crate) fn sweep(&mut self) -> bool {
        if self.modules.len() < self.sweep_at {
            return false;
        }
        self.modules.retain(|_, module| module.strong_count() > 0);
        self.sweep_at = Self::MIN_SWEEP.max(2 * self.modules.len());
        true
    }
}

/// Cranelift-free, `memmap2`-free native `.text` AOT + interpreter execution engine
/// for `aot-runtime` targets (`aarch64-apple-ios`, `musl-pid1`, W^X-locked sandboxes).
pub struct AotRuntimeEngine {
    /// Keyed by [`CodeModule::instance_id`] and the surface the code was compiled for.
    bound_by_id: HashMap<(u64, dreamvm_core_code::SandboxSurface), Arc<CompiledModule>>,
    instances: CachedInstances,
    preemption_enabled: bool,
}

impl Default for AotRuntimeEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AotRuntimeEngine {
    #[must_use]
    pub fn new() -> Self {
        Self::new_with_preemption(true)
    }

    #[must_use]
    pub fn new_with_preemption(preemption_enabled: bool) -> Self {
        Self {
            bound_by_id: HashMap::new(),
            instances: CachedInstances::new(),
            preemption_enabled,
        }
    }

    #[inline]
    #[must_use]
    pub fn preemption_enabled(&self) -> bool {
        self.preemption_enabled
    }

    pub fn register_static_aot(
        &mut self,
        code_server: &CodeServer,
        mod_id: u32,
        expected_aot_key: [u8; 32],
        artifact: StaticNativeArtifact,
    ) -> Result<Arc<CompiledModule>, JitCompileError> {
        let active_surface = code_server.sandbox_surface();
        if (artifact.sandbox_surface() as u8) > (active_surface as u8) {
            return Err(JitCompileError::CodegenError(format!(
                "static AOT artifact surface {:?} exceeds active sandbox surface {active_surface:?}",
                artifact.sandbox_surface()
            )));
        }
        let module = code_server
            .get_arc_by_id(mod_id)
            .ok_or_else(|| JitCompileError::CodegenError(format!("unknown mod_id {mod_id}")))?;
        let compiled = bind_static_aot_module(module, expected_aot_key, artifact)?;
        self.bound_by_id.insert(
            (module.instance_id(), compiled.sandbox_surface),
            Arc::clone(&compiled),
        );
        self.instances.insert(module);
        if self.instances.sweep() {
            let instances = &self.instances;
            self.bound_by_id
                .retain(|&(instance, _), _| instances.contains(instance));
        }
        Ok(compiled)
    }

    #[must_use]
    pub fn bound_module_count(&self) -> usize {
        self.bound_by_id.len()
    }

    /// Builds a scheduler turn runner backed by linked AOT modules and the interpreter.
    #[doc(hidden)]
    pub fn custom_beam_runner(
        by_hash: Arc<StaticAotArtifactMap>,
        reduction_budget: u32,
    ) -> dreamvm_core_exec::cluster::CustomBeamRunner {
        use crate::helpers::JitKernelHooks;
        use dreamvm_core_actor::{OutboundMsg, PidSlotDirectory};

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
                let mut interpret_here = false;
                loop {
                    let active_mod_id = match &actor.exec.home {
                        ExecutionHome::Beam(b) => b.active_mod_id,
                        _ => return TurnOutcome::fault(FAULT_BAD_PC),
                    };
                    let Some(active_mod) = cs.get_by_id(active_mod_id) else {
                        return TurnOutcome::fault(FAULT_BAD_PC);
                    };
                    let compiled_opt = if actor.parked_bif_mfa().is_none()
                        && !interpret_here
                        && (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) == 0
                        && !cs.has_every_process_breakpoints()
                    {
                        bound_aot_code(&by_hash, active_mod, actor.hot.pc, cs.sandbox_surface())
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
                            let p = match cur_compiled
                                .artifact
                                .enter_jit_module(&mut actor.hot, &mut ctx)
                            {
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
                            let Some(next_c) = bound_aot_code(
                                &by_hash,
                                next_mod,
                                actor.hot.pc,
                                cs.sandbox_surface(),
                            ) else {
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

                    if raw_pair.kind == RAW_KIND_INTERPRET {
                        interpret_here = true;
                        continue;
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

    /// Runs an MFA in a fresh actor. Arguments must be immediate BEAM words.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_beam_mfa_with_stats(
        &self,
        code_server: &CodeServer,
        atoms: &AtomTable,
        mod_name: &str,
        fun_name: &str,
        args: &[RawWord],
        young_cap: usize,
        old_cap: usize,
    ) -> Result<(Option<BeamExecResult>, TieredExecStats), JitCompileError> {
        check_mfa_args(args)?;
        let mut stats = TieredExecStats::default();
        atoms.attach_node_table(Arc::clone(&code_server.nodes));
        atoms.attach_fun_table(Arc::clone(&code_server.fun_identities));
        let mod_atom = atoms.intern(mod_name);
        let fun_atom = atoms.intern(fun_name);
        let Ok(arity) = u8::try_from(args.len()) else {
            return Ok((None, stats));
        };
        let Some((start_mod_id, entry_pc)) = code_server.resolve_export(mod_atom, fun_atom, arity)
        else {
            return Ok((None, stats));
        };
        let Some(module_arc) = code_server.get_arc_by_id(start_mod_id).cloned() else {
            return Ok((None, stats));
        };

        let mut actor = Actor::new_beam(RawWord::pid(1, 1), module_arc, young_cap, old_cap);
        actor
            .exec
            .heap
            .adopt_literals(&code_server.global_literals());
        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.active_mod_id = start_mod_id;
        }
        actor.hot.pc = entry_pc;
        actor.reserve_x_regs(args.len());
        for (i, &arg) in args.iter().enumerate() {
            actor.set_reg(i, arg);
        }

        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; NUM_F_REGS];

        for _ in 0..100_000 {
            actor.hot.reds = if self.preemption_enabled {
                128
            } else {
                u32::MAX
            };
            let mut interpret_here = false;
            let outcome = loop {
                let active_mod_id = match &actor.exec.home {
                    ExecutionHome::Beam(beam) => beam.active_mod_id,
                    _ => unreachable!(),
                };
                let Some(active_mod) = code_server.get_by_id(active_mod_id) else {
                    break TurnOutcome::fault(FAULT_BAD_PC);
                };
                let compiled_opt = if actor.parked_bif_mfa().is_none()
                    && !interpret_here
                    && (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) == 0
                    && !code_server.has_every_process_breakpoints()
                {
                    enterable_code(active_mod, actor.hot.pc, code_server.sandbox_surface())
                } else {
                    None
                };

                let Some(compiled) = compiled_opt else {
                    stats.interp_turns += 1;
                    let mut osr_yielded = false;
                    let out = {
                        let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
                            unreachable!()
                        };
                        let x_window = xregs.load(&actor.hot.x, &actor.exec.x_ext);
                        let mut active_id = beam.active_mod_id;
                        let mut env = InterpTurnEnv {
                            raising_bif: None,
                            self_pid: actor.hot.pid,
                            regs: xregs.regs(),
                            x_window,
                            fregs: &mut fregs,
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
                            code_server: Some(code_server),
                            atoms: Some(atoms),
                            timer_wheel: &mut wheel,
                            outbox: &mut outbox,
                        };
                        let o = run_turn_with_kernel_osr_tracked(
                            &mut env,
                            None,
                            false,
                            &mut osr_yielded,
                        );
                        let x_window = env.x_window;
                        beam.active_mod_id = active_id;
                        xregs.save(x_window, &mut actor.hot.x, &mut actor.exec.x_ext);
                        actor.hot.young_top = actor.exec.heap.young_top as u32;
                        actor.hot.y_top = beam.saved_words.len() as u32;
                        o
                    };
                    break out;
                };

                stats.native_turns += 1;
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
                        code_server: Some(code_server),
                        atoms: Some(atoms),
                        timer_wheel: &mut wheel,
                        outbox: &mut outbox,
                        xregs: &mut xregs,
                        fregs: &mut fregs,
                        kernel: None,
                        callout_count: 0,
                    });
                    let mut cur_compiled = compiled;
                    let pair = loop {
                        let p = cur_compiled
                            .artifact
                            .enter_jit_module(&mut actor.hot, &mut ctx)
                            .map_err(JitCompileError::LoaderError)?;
                        if !self.preemption_enabled
                            && p.kind == RAW_KIND_MODULE_SWITCH
                            && actor.hot.reds == 0
                            && !ctx.has_parked_bif()
                        {
                            actor.hot.reds = u32::MAX;
                        }
                        if p.kind != RAW_KIND_MODULE_SWITCH
                            || (self.preemption_enabled && actor.hot.reds == 0)
                            || ctx.has_parked_bif()
                            || (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) != 0
                            || code_server.has_every_process_breakpoints()
                        {
                            break p;
                        }
                        let next_mod_id = ctx.active_mod_id;
                        let Some(next_mod) = code_server.get_by_id(next_mod_id) else {
                            break p;
                        };
                        let Some(next_c) =
                            enterable_code(next_mod, actor.hot.pc, code_server.sandbox_surface())
                        else {
                            break p;
                        };
                        ctx.switch_to_module_in_place(next_mod_id, next_mod);
                        cur_compiled = next_c;
                    };
                    ctx.sync_native_depths_into_exec(&actor.hot);
                    stats.native_ext_calls += ctx.native_ext_calls;
                    stats.helper_callouts += ctx.rust_env.callout_count;
                    pair
                };

                if let ExecutionHome::Beam(beam) = &mut actor.exec.home
                    && let Some(cur_arc) = code_server.get_arc_by_id(beam.active_mod_id)
                    && !Arc::ptr_eq(&beam.module, cur_arc)
                {
                    beam.module = Arc::clone(cur_arc);
                }

                if raw_pair.kind == RAW_KIND_INTERPRET {
                    interpret_here = true;
                    continue;
                }
                if raw_pair.kind == RAW_KIND_MODULE_SWITCH {
                    if !self.preemption_enabled
                        && actor.hot.reds == 0
                        && actor.parked_bif_mfa().is_none()
                    {
                        actor.hot.reds = u32::MAX;
                    }
                    if (self.preemption_enabled && actor.hot.reds == 0)
                        || actor.parked_bif_mfa().is_some()
                        || (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) != 0
                        || code_server.has_every_process_breakpoints()
                    {
                        break TurnOutcome::YIELD;
                    }
                    continue;
                }
                break raw_pair
                    .into_turn_outcome()
                    .unwrap_or(TurnOutcome::fault(FAULT_BAD_PC));
            };

            match outcome.view() {
                TurnOutcomeView::Completed(val) => {
                    return Ok((Some(BeamExecResult::Ok { actor, value: val }), stats));
                }
                TurnOutcomeView::Yield | TurnOutcomeView::Trap => continue,
                TurnOutcomeView::Fault(FAULT_UNCAUGHT_EXCEPTION) => {
                    let class = actor.reg(0);
                    let reason = actor.reg(1);
                    return Ok((
                        Some(BeamExecResult::Exception {
                            actor,
                            class,
                            reason,
                        }),
                        stats,
                    ));
                }
                TurnOutcomeView::Fault(code) => {
                    return Ok((Some(BeamExecResult::Fault { actor, code }), stats));
                }
                TurnOutcomeView::WaitingRecv
                | TurnOutcomeView::WaitingTimer(_)
                | TurnOutcomeView::EnterNative
                | TurnOutcomeView::WaitingNative => {
                    return Ok((Some(BeamExecResult::Fault { actor, code: 999 }), stats));
                }
            }
        }
        Ok((None, stats))
    }
}
