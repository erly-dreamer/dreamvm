#![forbid(unsafe_code)]

//! Safe Rust `extern "C"` runtime helper table and turn context (`#![forbid(unsafe_code)]`)
//! invoked by Cranelift-compiled native code after the 6-instruction Zero-Stackmap
//! Pre-Callout Sync (`08-cranelift-full-coverage-jit-spec.md` §2.5).

use dreamvm_core_actor::{
    ActorColdExec, ActorHot, DetachedTerm, ExecutionHome, INLINE_X_REGS, LocalTimerWheel,
    OutboundMsg, PidSlotDirectory, TurnKind, TurnOutcome, XRegFile,
};
use dreamvm_core_code::{
    CALL_FRAME_BEAM_MARKER, CallFrame, CatchFrame, CatchKind, CodeModule, CodeServer, ExportIC,
    ExportLookup, FAULT_BAD_ARITH, FAULT_BAD_BS_MATCH, FAULT_BAD_CALL_FRAME, FAULT_BAD_INSN,
    FAULT_BAD_JUMP_TABLE, FAULT_BAD_MAP_GET, FAULT_BAD_TUPLE_ELEM, FAULT_MAX_HEAP_KILLED,
    FAULT_UNIMPLEMENTED_BEAM_OP, Insn, NO_FAIL_PC, NUM_F_REGS, Opcode, Reg16, TypeTestKind,
    pack_on_load_trap_payload,
};
use dreamvm_core_exec::beam_ops::{
    BifSiteOutcome, CoreBifFailure, alloc_float_gc, alloc_tuple_gc, build_stacktrace, cmp_terms,
    dispatch_mfa_dynamic_with_kernel, dispatch_mfa_with_ic_kernel, eq_arith, eq_exact,
    eval_bif_site_with_kernel, eval_body_binop, eval_body_unop, eval_is_function2, eval_type_test,
    exec_beam_bs_create_bin, exec_beam_bs_general, exec_beam_bs_get_binary,
    exec_beam_bs_get_fast_int, exec_beam_bs_get_pos, exec_beam_bs_init_writable,
    exec_beam_bs_set_pos, exec_beam_bs_start_match, exec_beam_bs_test_tail,
    exec_call_fun_tail_aware, exec_catch_end, exec_get_map_elements, exec_has_map_fields,
    exec_make_fun3, exec_native_record, exec_put_map, exec_recv_marker, extract_trace_class,
    raise_arith_op_error, raise_beam_error, raise_func_info_clause, raise_or_unwind,
    read_exact_f64, read_local_ref_parts, read_num_as_f64, read_op16, tail_dealloc_after_call_fun,
    tuple_arity_of, write_reg16,
};
use dreamvm_core_exec::cluster::{
    ERR_PORT_BUSY_PARK, KernelTurnCtx, KernelTurnEvent, emit_beam_send, flush_self_turn_signals,
    has_self_turn_events, park_on_busy_port,
};
use dreamvm_core_exec::interp::{InterpTurnEnv, exceeds_max_heap_kill, gc_turn_roots};
use dreamvm_core_heap::bs_match::{
    bs_get_binary_bytes_raw, bs_get_u8_raw, bs_get_u16_be_raw, bs_get_u32_be_raw,
    bs_start_match_raw, bs_test_tail_raw,
};
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_BADARITH, ATOM_BADMATCH, ATOM_BADRECORD, ATOM_CASE_CLAUSE, ATOM_ERROR,
    ATOM_EXIT, ATOM_IF_CLAUSE, ATOM_INFINITY, ATOM_THROW, ATOM_TRY_CLAUSE, AtomTable,
    ERR_SENTINEL_TAG, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord,
};

/// 16-byte register-returned turn outcome pair (`(rax, rdx)` on x86-64 System V).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawOutcomePair {
    pub kind: u64,
    pub payload: u64,
}

pub const RAW_KIND_COMPLETED: u64 = TurnKind::Completed as u64;
pub const RAW_KIND_YIELD: u64 = TurnKind::Yield as u64;
pub const RAW_KIND_WAITING_RECV: u64 = TurnKind::WaitingRecv as u64;
pub const RAW_KIND_WAITING_TIMER: u64 = TurnKind::WaitingTimer as u64;
pub const RAW_KIND_TRAP: u64 = TurnKind::Trap as u64;
pub const RAW_KIND_FAULT: u64 = TurnKind::Fault as u64;
/// Internal JIT turn outcome indicating `active_mod_id` switched to another module at `payload = pc`.
pub const RAW_KIND_MODULE_SWITCH: u64 = 6;
/// Internal JIT turn outcome: `payload = pc` lies in the compiled range but is not one of
/// its native entry points, so the caller runs the rest of the turn in the interpreter
/// from there. A turn can end at any instruction: the interpreter stops wherever its
/// reductions run out, and native code stops after an out-of-line instruction.
pub const RAW_KIND_INTERPRET: u64 = 7;
pub const RAW_KIND_ENTER_NATIVE: u64 = TurnKind::EnterNative as u64;
pub const RAW_KIND_WAITING_NATIVE: u64 = TurnKind::WaitingNative as u64;

impl RawOutcomePair {
    #[inline(always)]
    pub const fn from_turn_outcome(out: TurnOutcome) -> Self {
        Self {
            kind: out.kind as u64,
            payload: out.payload,
        }
    }

    #[inline(always)]
    pub const fn into_turn_outcome(self) -> Option<TurnOutcome> {
        let kind = match self.kind {
            0 => TurnKind::Completed,
            1 => TurnKind::Yield,
            2 => TurnKind::WaitingRecv,
            3 => TurnKind::WaitingTimer,
            4 => TurnKind::Trap,
            5 => TurnKind::Fault,
            8 => TurnKind::EnterNative,
            9 => TurnKind::WaitingNative,
            _ => return None,
        };
        Some(TurnOutcome {
            kind,
            payload: self.payload,
        })
    }
}

/// Sentinel returned in `rax` when a guard BIF or conditional helper fails (`branch to fail_pc`).
pub const SENTINEL_GUARD_FAIL: u64 = (1 << 8) | ERR_SENTINEL_TAG;
/// Sentinel mask (`bits 0..16`) indicating an intra-module jump to `pc = (rax >> 32) as u32`.
pub const SENTINEL_JUMP_LOCAL_TAG: u64 = (2 << 8) | ERR_SENTINEL_TAG;
/// Sentinel returned in `rax` when the helper populated `ctx.exit_kind` / `ctx.exit_payload`.
pub const SENTINEL_EXIT_TURN: u64 = (3 << 8) | ERR_SENTINEL_TAG;

/// Low-bit ABI tag stored on 16-byte-aligned `ExportIC::target_rx_ptr` addresses by `rt_call_ext`.
pub const EXPORT_IC_RX_TAG_MASK: u64 = 0b11;
/// `ExportIC::target_rx_ptr` points (`& !3`) to a `CallConv::Tail` fast native function entry.
pub const EXPORT_IC_RX_FAST_TAG: u64 = 0b01;
/// `ExportIC::target_rx_ptr` points (`& !3`) to a `CallConv::SystemV` full-coverage `entry_fn`.
pub const EXPORT_IC_RX_SYSV_TAG: u64 = 0b10;

#[inline]
pub fn tagged_export_rx_for_pc(
    m: &CodeModule,
    entry_pc: u32,
    expected_arity: u8,
    active_surface: dreamvm_core_code::SandboxSurface,
) -> u64 {
    let Some(entry) = m.native_entry_for_call(entry_pc, expected_arity) else {
        return 0;
    };
    let surface_ok = entry
        .owner
        .downcast_ref::<crate::runtime::CompiledModule>()
        .is_some_and(|code| code.runs_on(active_surface));
    if !surface_ok {
        return 0;
    }
    if entry.fast_rx != 0 {
        (entry.fast_rx & !EXPORT_IC_RX_TAG_MASK) | EXPORT_IC_RX_FAST_TAG
    } else {
        (entry.rx & !EXPORT_IC_RX_TAG_MASK) | EXPORT_IC_RX_SYSV_TAG
    }
}

#[inline(always)]
pub const fn sentinel_jump_local(target_pc: u32) -> u64 {
    SENTINEL_JUMP_LOCAL_TAG | ((target_pc as u64) << 32)
}

/// Unified 4-argument `extern "C"` helper signature `(actor, ctx, a, b) -> u64`.
#[allow(improper_ctypes_definitions)]
pub type JitHelperFn =
    for<'turn, 'code> extern "C" fn(&mut ActorHot, &mut JitTurnCtx<'turn, 'code>, u64, u64) -> u64;

/// Static function-pointer table referenced via `JitTurnCtx::helpers_ptr`.
#[repr(C)]
pub struct JitHelperTable {
    pub gc_alloc: JitHelperFn,
    pub allocate_stack_heap: JitHelperFn,
    pub push_beam_frame: JitHelperFn,
    pub pop_beam_frame: JitHelperFn,
    pub call_ext: JitHelperFn,
    pub call_bif_site: JitHelperFn,
    pub body_binop: JitHelperFn,
    pub body_unop: JitHelperFn,
    pub cmp_or_test: JitHelperFn,
    pub select_jump: JitHelperFn,
    pub raise_clause: JitHelperFn,
    pub exec_complex: JitHelperFn,
    pub cache_refc_bin: JitHelperFn,
    pub put_map_exact_1: JitHelperFn,
    pub map_get: JitHelperFn,
    pub recv_marker: JitHelperFn,
    pub loop_rec: JitHelperFn,
    pub remove_message: JitHelperFn,
    pub fast_ext_bif: JitHelperFn,
    pub phash2_fast: JitHelperFn,
}

/// Public ABI alias for [`JitHelperTable`] exposed under `aot-runtime`.
pub type BifHelperTable = JitHelperTable;

pub static JIT_HELPERS: JitHelperTable = JitHelperTable {
    gc_alloc: rt_gc_alloc,
    allocate_stack_heap: rt_allocate_stack_heap,
    push_beam_frame: rt_push_beam_frame,
    pop_beam_frame: rt_pop_beam_frame,
    call_ext: rt_call_ext,
    call_bif_site: rt_call_bif_site,
    body_binop: rt_body_binop,
    body_unop: rt_body_unop,
    cmp_or_test: rt_cmp_or_test,
    select_jump: rt_select_jump,
    raise_clause: rt_raise_clause,
    exec_complex: rt_exec_complex,
    cache_refc_bin: rt_cache_refc_bin,
    put_map_exact_1: rt_put_map_exact_1,
    map_get: rt_map_get,
    recv_marker: rt_recv_marker,
    loop_rec: rt_loop_rec,
    remove_message: rt_remove_message,
    fast_ext_bif: rt_fast_ext_bif,
    phash2_fast: rt_phash2_fast,
};

/// Per-module view enabling zero-callout `JitTurnCtx` switching across direct
/// native-to-native `ExportIC` calls (`mod_views_ptr + target_mod_id * 64`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct JitModView {
    pub root_lits_ptr: *const RawWord,
    pub export_ics_ptr: *const ExportIC,
    /// The module's `CodeModule::x_regs_needed`: entering it widens `JitTurnCtx::x_window`.
    pub x_regs_needed: u64,
    /// The generation a call of a fun of this fun entry runs
    /// (`CodeServer::fun_generation`), or `u64::MAX` when none is loaded.
    pub fun_generation: u64,
    /// Per-function JIT slot array (`CodeModule::func_jit_slots`) for intra-module native calls.
    pub func_jit_slots_ptr: *const dreamvm_core_code::FuncJitSlot,
    /// Per-function fast `CallConv::Tail` RX pointer array (`CodeModule::func_fast_rx_ptrs`).
    pub fast_func_slots_ptr: *const core::sync::atomic::AtomicU64,
    /// Dynamic `CodeModule::fun_entry_id` so AOT code never bakes a compile-time `fun_entry_id`.
    pub fun_entry_id: u64,
    pub _reserved: u64,
}

pub const SIZE_JIT_MOD_VIEW: usize = core::mem::size_of::<JitModView>();
const _: () = assert!(SIZE_JIT_MOD_VIEW == 64);

const CALL_FRAME_SLACK: usize = 128;
const CATCH_FRAME_SLACK: usize = 16;

const DUMMY_CALL_FRAME: CallFrame = CallFrame {
    caller_mod_id: 0,
    ret_pc: 0,
    saved_base: 0,
    ret_dst: CALL_FRAME_BEAM_MARKER,
    saved_count: 0,
};

const DUMMY_CATCH_FRAME: CatchFrame = CatchFrame {
    kind: CatchKind::LegacyCatch,
    mod_id: 0,
    handler_pc: 0,
    call_depth: 0,
    y_stack_depth: 0,
};

pub(crate) struct JitKernelHooks<'turn> {
    pub dir: &'turn PidSlotDirectory,
    pub events: &'turn mut Vec<KernelTurnEvent>,
    pub terminate_self: &'turn mut Option<DetachedTerm>,
    pub default_young_cap: usize,
    pub default_old_cap: usize,
    pub turn_budget: u32,
}

pub(crate) struct JitRustEnv<'turn, 'code> {
    pub exec: &'turn mut ActorColdExec,
    pub module: &'code CodeModule,
    pub active_mod_id: u32,
    pub code_server: Option<&'code CodeServer>,
    pub atoms: Option<&'code AtomTable>,
    pub timer_wheel: &'turn mut LocalTimerWheel,
    pub outbox: &'turn mut Vec<OutboundMsg>,
    /// The scheduler's X register file. Native code addresses `X6..` in it directly;
    /// `X0..X5` stay in `ActorHot::x`.
    pub xregs: &'turn mut XRegFile,
    pub fregs: &'turn mut [f64; NUM_F_REGS],
    pub kernel: Option<JitKernelHooks<'turn>>,
    pub callout_count: u64,
}

/// Turn-local context passed in `rsi` (`arg1`) to Cranelift-compiled native functions.
/// All machine-code-visible fields sit in the `#[repr(C)]` prefix.
#[repr(C)]
pub struct JitTurnCtx<'turn, 'code> {
    /// `[0] = young_base`, `[1] = old_base`, `[2] = lit_base`, `[3] = young_base`.
    /// Indexed branchlessly in native code via `space_byte_off = raw_word & 0x18`!
    pub(crate) space_ptrs: [*const RawWord; 4],
    pub(crate) y_stack_ptr: *mut RawWord,
    pub(crate) y_stack_len: usize,
    pub(crate) y_stack_watermark: u32,
    /// `X6` of the scheduler's [`XRegFile`].
    pub(crate) x_ext_ptr: *mut RawWord,
    /// Live register window (`InterpTurnEnv::x_window`), widened on every module entry.
    pub(crate) x_window: u64,
    pub(crate) fregs_ptr: *mut f64,
    pub(crate) ic_table_ptr: *mut u32,
    pub(crate) root_lits_ptr: *const RawWord,
    pub(crate) export_ics_ptr: *const ExportIC,
    pub(crate) func_jit_slots_ptr: *const dreamvm_core_code::FuncJitSlot,
    pub(crate) fast_func_slots_ptr: *const core::sync::atomic::AtomicU64,
    pub(crate) mod_epochs_ptr: *const core::sync::atomic::AtomicU64,
    pub(crate) mod_epochs_len: usize,
    pub(crate) mod_views_ptr: *const JitModView,
    pub(crate) mod_views_len: usize,
    pub(crate) call_frames_ptr: *mut CallFrame,
    pub(crate) catch_frames_ptr: *mut CatchFrame,
    helpers_ptr: *const JitHelperTable,
    pub(crate) exit_kind: u64,
    pub(crate) exit_payload: u64,
    pub(crate) call_depth: u32,
    pub(crate) call_frames_cap: u32,
    pub(crate) catch_depth: u32,
    pub(crate) catch_frames_cap: u32,
    pub(crate) active_mod_id: u32,
    pub(crate) fun_entry_id: u32,
    pub(crate) native_floor_depth: u32,
    pub(crate) native_call_depth: u32,
    pub(crate) has_code_server: u32,
    /// Non-zero when inline canonical BIF fast paths (`erlang:++/2`, `lists:reverse/2`) may execute
    /// without `save_calls` or every-process breakpoint side effects.
    pub(crate) fast_bif_enabled: u32,
    pub(crate) cached_refc_bin_id: u64,
    pub(crate) cached_refc_ptr: *const u8,
    pub(crate) cached_refc_len: usize,
    /// Last verified `TAG_BOXED` root binary word (`HDR_HEAP_BIN` or `HDR_REFC_BIN`), or `u64::MAX`
    /// when empty/invalidated by GC or slice movement; enables 1-compare `data_base` lookup in `BsMatch`.
    pub(crate) cached_bin_word: u64,
    pub(crate) cached_bin_ptr: *const u8,
    pub(crate) native_ext_calls: u64,
    /// Cached `RawWord::atom(local_node)` for zero-callout `erlang:node/0`, or `NON_VALUE_RAW` if unknown.
    pub(crate) local_node_atom: RawWord,
    cache_view_stamp: u64,
    max_ic_count: usize,
    mod_views_storage: Vec<JitModView>,
    pub(crate) rust_env: JitRustEnv<'turn, 'code>,
}

/// Per-scheduler-thread reusable cache of `JitModView` pointers across quantum turns,
/// avoiding heap `Vec<JitModView>` allocation and `0..module_count` scans every time slice.
#[derive(Default)]
struct JitModViewCache {
    view_stamp: u64,
    max_ic_count: usize,
    views: Vec<JitModView>,
}

std::thread_local! {
    static THREAD_JIT_VIEW_CACHE: core::cell::Cell<JitModViewCache> =
        const { core::cell::Cell::new(JitModViewCache {
            view_stamp: 0,
            max_ic_count: 1,
            views: Vec::new(),
        }) };
}

impl Drop for JitTurnCtx<'_, '_> {
    #[inline]
    fn drop(&mut self) {
        if let ExecutionHome::Beam(beam) = &mut self.rust_env.exec.home {
            beam.call_frames.truncate(self.call_depth as usize);
            beam.catch_frames.truncate(self.catch_depth as usize);
            let frame_base = beam
                .call_frames
                .last()
                .map_or(0, |f| f.saved_base as usize)
                .min(beam.saved_words.len());
            let clamped_wm = (self.y_stack_watermark as usize).min(frame_base);
            beam.young_stack_watermark = clamped_wm;
            self.y_stack_watermark = clamped_wm as u32;
        }
        // Saves `X6..` and leaves the scheduler's file `nil` above `X5` for the next process.
        self.rust_env
            .xregs
            .save_ext(self.x_window as usize, &mut self.rust_env.exec.x_ext);
        if self.mod_views_storage.capacity() > 0 {
            let views = core::mem::take(&mut self.mod_views_storage);
            let view_stamp = self.cache_view_stamp;
            let max_ic_count = self.max_ic_count;
            THREAD_JIT_VIEW_CACHE.with(|slot| {
                slot.set(JitModViewCache {
                    view_stamp,
                    max_ic_count,
                    views,
                });
            });
        }
    }
}

impl<'turn, 'code> JitTurnCtx<'turn, 'code> {
    #[cfg(any(feature = "jit", feature = "aot-emit"))]
    pub(crate) const HELPERS_PTR_OFFSET: usize = core::mem::offset_of!(Self, helpers_ptr);

    pub(crate) fn new(rust_env: JitRustEnv<'turn, 'code>) -> Self {
        let mut cached = THREAD_JIT_VIEW_CACHE.with(core::cell::Cell::take);
        let mut mod_views_storage = core::mem::take(&mut cached.views);
        let mut max_ic_count = rust_env.module.ic_count.max(1);
        let mut cache_view_stamp = 0u64;
        if let Some(cs) = rust_env.code_server {
            let stamp = cs.view_stamp();
            let count = cs.module_count_by_id();
            cache_view_stamp = stamp;
            if stamp != 0 && stamp == cached.view_stamp && mod_views_storage.len() == count {
                max_ic_count = max_ic_count.max(cached.max_ic_count);
            } else {
                mod_views_storage.clear();
                mod_views_storage.reserve(count);
                let mut scanned_max = 1usize;
                for id in 0..count {
                    let fun_generation = cs
                        .fun_generation(id as u32)
                        .map_or(u64::MAX, |(generation, _)| u64::from(generation));
                    if let Some(m) = cs.get_by_id(id as u32) {
                        scanned_max = scanned_max.max(m.ic_count);
                        mod_views_storage.push(JitModView {
                            root_lits_ptr: if m.root_literals.is_empty() {
                                core::ptr::null()
                            } else {
                                m.root_literals.as_ptr()
                            },
                            export_ics_ptr: if m.export_ics.is_empty() {
                                core::ptr::null()
                            } else {
                                m.export_ics.as_ptr()
                            },
                            x_regs_needed: u64::from(m.x_regs_needed),
                            fun_generation,
                            func_jit_slots_ptr: if m.func_jit_slots().is_empty() {
                                core::ptr::null()
                            } else {
                                m.func_jit_slots().as_ptr()
                            },
                            fast_func_slots_ptr: m.fast_jit_slots_ptr(),
                            fun_entry_id: u64::from(m.fun_entry_id),
                            _reserved: 0,
                        });
                    } else {
                        mod_views_storage.push(JitModView {
                            root_lits_ptr: core::ptr::null(),
                            export_ics_ptr: core::ptr::null(),
                            x_regs_needed: 0,
                            fun_generation,
                            func_jit_slots_ptr: core::ptr::null(),
                            fast_func_slots_ptr: core::ptr::null(),
                            fun_entry_id: u64::from(u32::MAX),
                            _reserved: 0,
                        });
                    }
                }
                max_ic_count = max_ic_count.max(scanned_max);
            }
        } else {
            mod_views_storage.clear();
        }
        let init_mod_id = rust_env.active_mod_id;
        let init_fun_entry_id = rust_env.module.fun_entry_id;
        let has_cs = u32::from(rust_env.code_server.is_some());
        let local_node_id = rust_env
            .kernel
            .as_ref()
            .map(|k| k.dir.local_node_atom())
            .filter(|&a| a != 0)
            .or_else(|| rust_env.atoms.map(|a| a.intern("nonode@nohost")))
            .unwrap_or(0);
        let node_allowed = rust_env
            .code_server
            .is_none_or(|cs| cs.sandbox_surface().allows_node());
        let local_node_atom = if local_node_id != 0 && node_allowed {
            RawWord::atom(local_node_id)
        } else {
            RawWord::NON_VALUE
        };
        let x_window = rust_env.xregs.load_ext(&rust_env.exec.x_ext) as u64;
        let mut ctx = Self {
            space_ptrs: [core::ptr::null(); 4],
            y_stack_ptr: core::ptr::null_mut(),
            y_stack_len: 0,
            y_stack_watermark: 0,
            x_ext_ptr: core::ptr::null_mut(),
            x_window,
            fregs_ptr: core::ptr::null_mut(),
            ic_table_ptr: core::ptr::null_mut(),
            root_lits_ptr: core::ptr::null(),
            export_ics_ptr: core::ptr::null(),
            func_jit_slots_ptr: core::ptr::null(),
            fast_func_slots_ptr: core::ptr::null(),
            mod_epochs_ptr: core::ptr::null(),
            mod_epochs_len: 0,
            mod_views_ptr: core::ptr::null(),
            mod_views_len: 0,
            call_frames_ptr: core::ptr::null_mut(),
            catch_frames_ptr: core::ptr::null_mut(),
            helpers_ptr: &raw const JIT_HELPERS,
            exit_kind: 0,
            exit_payload: 0,
            call_depth: 0,
            call_frames_cap: 0,
            catch_depth: 0,
            catch_frames_cap: 0,
            active_mod_id: init_mod_id,
            fun_entry_id: init_fun_entry_id,
            native_floor_depth: 0,
            native_call_depth: 0,
            has_code_server: has_cs,
            fast_bif_enabled: 0,
            cached_refc_bin_id: u64::MAX,
            cached_refc_ptr: core::ptr::null(),
            cached_refc_len: 0,
            cached_bin_word: u64::MAX,
            cached_bin_ptr: core::ptr::null(),
            native_ext_calls: 0,
            local_node_atom,
            cache_view_stamp,
            max_ic_count,
            mod_views_storage,
            rust_env,
        };
        if let ExecutionHome::Beam(beam) = &ctx.rust_env.exec.home {
            ctx.call_depth = beam.call_frames.len() as u32;
            ctx.catch_depth = beam.catch_frames.len() as u32;
            ctx.y_stack_watermark = beam.young_stack_watermark as u32;
        }
        ctx.refresh_raw_views();
        ctx
    }

    /// Widens the live register window to cover the running module.
    #[inline(always)]
    fn reserve_module_x_regs(&mut self) {
        self.x_window = self
            .x_window
            .max(u64::from(self.rust_env.module.x_regs_needed));
    }

    /// Commits native-side `active_mod_id`, `call_depth`, `catch_depth`, `y_top`, and `young_top`
    /// back into safe `BeamHome` `Vec` lengths before running any Rust helper or exiting the turn.
    #[inline]
    pub(crate) fn sync_native_depths_into_exec(&mut self, actor: &ActorHot) {
        self.rust_env.active_mod_id = self.active_mod_id;
        if let Some(cs) = self.rust_env.code_server
            && let Some(m) = cs.get_by_id(self.active_mod_id)
        {
            self.rust_env.module = m;
        }
        self.reserve_module_x_regs();
        self.rust_env.exec.heap.young_top = actor.young_top as usize;
        if let ExecutionHome::Beam(beam) = &mut self.rust_env.exec.home {
            beam.active_mod_id = self.active_mod_id;
            beam.call_frames.truncate(self.call_depth as usize);
            beam.catch_frames.truncate(self.catch_depth as usize);
            beam.saved_words
                .resize(actor.y_top as usize, RawWord::nil());
            let frame_base = beam
                .call_frames
                .last()
                .map_or(0, |f| f.saved_base as usize)
                .min(beam.saved_words.len());
            let clamped_wm = (self.y_stack_watermark as usize).min(frame_base);
            beam.young_stack_watermark = clamped_wm;
            self.y_stack_watermark = clamped_wm as u32;
        }
    }

    /// Points native term reads at the heap's current young, old, and literal spaces. A
    /// BIF can move any of them: a collection moves young and old, and a `persistent_term`
    /// lookup can hand the heap a newer literal snapshot.
    #[inline]
    pub(crate) fn refresh_space_ptrs(&mut self) {
        let young_ptr = self.rust_env.exec.heap.young.as_mut_ptr().cast_const();
        let old_ptr = self.rust_env.exec.heap.old.as_ptr();
        let lit_ptr = self.rust_env.exec.heap.lit.as_ptr();
        self.space_ptrs = [young_ptr, old_ptr, lit_ptr, young_ptr];
    }

    /// Re-derives all raw base pointers from `self.rust_env.exec` (pre-extending initialized
    /// `call_frames` and `catch_frames` slack) so Stacked/Tree Borrows always keep fresh
    /// `SharedRW` tags above `self.rust_env.exec` across helper returns!
    #[inline]
    pub(crate) fn refresh_raw_views(&mut self) {
        if let Some(cs) = self.rust_env.code_server {
            if let Some(m) = cs.get_by_id(self.active_mod_id) {
                self.rust_env.module = m;
            }
            let epochs = cs.mod_gen_epochs_slice();
            self.mod_epochs_ptr = epochs.as_ptr();
            self.mod_epochs_len = epochs.len();
        } else {
            self.mod_epochs_ptr = core::ptr::null();
            self.mod_epochs_len = 0;
        }
        self.mod_views_ptr = self.mod_views_storage.as_ptr();
        self.mod_views_len = self.mod_views_storage.len();

        self.refresh_space_ptrs();
        self.reserve_module_x_regs();
        self.x_ext_ptr = self.rust_env.xregs.regs()[INLINE_X_REGS..].as_mut_ptr();
        self.fregs_ptr = self.rust_env.fregs.as_mut_ptr();
        self.root_lits_ptr = if self.rust_env.module.root_literals.is_empty() {
            core::ptr::null()
        } else {
            self.rust_env.module.root_literals.as_ptr()
        };
        self.export_ics_ptr = if self.rust_env.module.export_ics.is_empty() {
            core::ptr::null()
        } else {
            self.rust_env.module.export_ics.as_ptr()
        };
        self.func_jit_slots_ptr = if self.rust_env.module.func_jit_slots().is_empty() {
            core::ptr::null()
        } else {
            self.rust_env.module.func_jit_slots().as_ptr()
        };
        self.fast_func_slots_ptr = self.rust_env.module.fast_jit_slots_ptr();
        self.fun_entry_id = self.rust_env.module.fun_entry_id;
        let has_bp = self
            .rust_env
            .code_server
            .is_some_and(|cs| cs.has_every_process_breakpoints());
        let has_save_calls_or_max_heap = self
            .rust_env
            .exec
            .cold_suspended
            .as_ref()
            .is_some_and(|c| c.save_calls > 0 || c.max_heap.size > 0);
        let fast_bif_sandbox_ok = self
            .rust_env
            .code_server
            .is_none_or(|cs| cs.allows_fast_list_bifs());
        self.fast_bif_enabled = u32::from(
            !has_bp
                && !has_save_calls_or_max_heap
                && !self.rust_env.exec.heap.needs_gc
                && fast_bif_sandbox_ok,
        );
        if self
            .rust_env
            .code_server
            .is_some_and(|cs| !cs.sandbox_surface().allows_node())
        {
            self.local_node_atom = RawWord::NON_VALUE;
        } else if let Some(k) = self.rust_env.kernel.as_ref() {
            let node_id = k.dir.local_node_atom();
            if node_id != 0 {
                self.local_node_atom = RawWord::atom(node_id);
            }
        }

        // Invalidate `cached_bin_word` across GC / slow helpers (`Young`/`Old` may relocate)
        // and refresh cached `RefcBin` slice pointer in case `bins` compacted during Minor GC!
        self.cached_bin_word = u64::MAX;
        self.cached_bin_ptr = core::ptr::null();
        if self.cached_refc_bin_id != u64::MAX {
            if let Some(slice) = self
                .rust_env
                .exec
                .heap
                .bins
                .get_slice(self.cached_refc_bin_id as u32, self.cached_refc_len)
            {
                self.cached_refc_ptr = slice.as_ptr();
            } else {
                self.cached_refc_bin_id = u64::MAX;
                self.cached_refc_ptr = core::ptr::null();
                self.cached_refc_len = 0;
            }
        }

        if let ExecutionHome::Beam(beam) = &mut self.rust_env.exec.home {
            let cd = (self.call_depth as usize).min(beam.call_frames.len());
            let min_cf = cd + CALL_FRAME_SLACK;
            if beam.call_frames.len() < min_cf {
                beam.call_frames.resize(min_cf, DUMMY_CALL_FRAME);
            }
            self.call_depth = cd as u32;
            self.call_frames_cap = beam.call_frames.len() as u32;
            self.call_frames_ptr = beam.call_frames.as_mut_ptr();

            let khd = (self.catch_depth as usize).min(beam.catch_frames.len());
            let min_kf = khd + CATCH_FRAME_SLACK;
            if beam.catch_frames.len() < min_kf {
                beam.catch_frames.resize(min_kf, DUMMY_CATCH_FRAME);
            }
            self.catch_depth = khd as u32;
            self.catch_frames_cap = beam.catch_frames.len() as u32;
            self.catch_frames_ptr = beam.catch_frames.as_mut_ptr();

            let force_slow = self.rust_env.exec.heap.needs_gc
                || self
                    .rust_env
                    .exec
                    .cold_suspended
                    .as_ref()
                    .is_some_and(|c| c.max_heap.size > 0);
            self.y_stack_len = if force_slow {
                0
            } else {
                beam.saved_words.len()
            };
            self.y_stack_ptr = beam.saved_words.as_mut_ptr();
            let frame_base = if cd == 0 {
                0
            } else {
                beam.call_frames[cd - 1].saved_base as usize
            }
            .min(beam.saved_words.len());
            let clamped_wm = (self.y_stack_watermark as usize).min(frame_base);
            self.y_stack_watermark = clamped_wm as u32;
            beam.young_stack_watermark = clamped_wm;
            let needed_ics = self.max_ic_count.max(self.rust_env.module.ic_count).max(1);
            if beam.ic_table.len() < needed_ics {
                beam.ic_table.resize(needed_ics, 0);
            }
            self.ic_table_ptr = beam.ic_table.as_mut_ptr();
        }
    }

    /// Switches an already-live `JitTurnCtx` to `(mod_id, module)` in place across an
    /// intra-turn `RAW_KIND_MODULE_SWITCH` transition without dropping/rebuilding
    /// `JitTurnCtx`, reloading `xregs`, or touching `THREAD_JIT_VIEW_CACHE`.
    #[inline]
    pub(crate) fn switch_to_module_in_place(&mut self, mod_id: u32, module: &'code CodeModule) {
        self.active_mod_id = mod_id;
        self.native_floor_depth = 0;
        self.native_call_depth = 0;
        self.rust_env.active_mod_id = mod_id;
        self.rust_env.module = module;
        self.root_lits_ptr = if module.root_literals.is_empty() {
            core::ptr::null()
        } else {
            module.root_literals.as_ptr()
        };
        self.export_ics_ptr = if module.export_ics.is_empty() {
            core::ptr::null()
        } else {
            module.export_ics.as_ptr()
        };
        self.func_jit_slots_ptr = if module.func_jit_slots().is_empty() {
            core::ptr::null()
        } else {
            module.func_jit_slots().as_ptr()
        };
        self.fast_func_slots_ptr = module.fast_jit_slots_ptr();
        self.fun_entry_id = module.fun_entry_id;
        self.reserve_module_x_regs();
        if let ExecutionHome::Beam(beam) = &mut self.rust_env.exec.home {
            beam.active_mod_id = mod_id;
            let needed_ics = module.ic_count.max(1);
            if beam.ic_table.len() < needed_ics {
                beam.ic_table.resize(needed_ics, 0);
            }
            self.ic_table_ptr = beam.ic_table.as_mut_ptr();
            let cd = self.call_depth as usize;
            if cd >= self.call_frames_cap as usize
                || beam.call_frames.len() < self.call_frames_cap as usize
            {
                let min_cf = cd + CALL_FRAME_SLACK;
                if beam.call_frames.len() < min_cf {
                    beam.call_frames.resize(min_cf, DUMMY_CALL_FRAME);
                }
                self.call_frames_cap = beam.call_frames.len() as u32;
                self.call_frames_ptr = beam.call_frames.as_mut_ptr();
            }
            let khd = self.catch_depth as usize;
            if khd >= self.catch_frames_cap as usize
                || beam.catch_frames.len() < self.catch_frames_cap as usize
            {
                let min_kf = khd + CATCH_FRAME_SLACK;
                if beam.catch_frames.len() < min_kf {
                    beam.catch_frames.resize(min_kf, DUMMY_CATCH_FRAME);
                }
                self.catch_frames_cap = beam.catch_frames.len() as u32;
                self.catch_frames_ptr = beam.catch_frames.as_mut_ptr();
            }
        }
    }

    #[inline(always)]
    pub(crate) fn has_parked_bif(&self) -> bool {
        self.rust_env
            .exec
            .cold_suspended
            .as_ref()
            .is_some_and(|c| c.parked_bif.is_some())
    }

    #[inline(always)]
    fn set_exit(&mut self, kind: u64, payload: u64) -> u64 {
        self.exit_kind = kind;
        self.exit_payload = payload;
        SENTINEL_EXIT_TURN
    }

    #[inline(always)]
    fn set_exit_outcome(&mut self, out: TurnOutcome) -> u64 {
        self.set_exit(out.kind as u64, out.payload)
    }
}

/// Opens a synchronized `InterpTurnEnv` over `(actor, ctx)`, runs `f`, writes back
/// `actor.x`, `ctx.x_window`, `actor.young_top`, `actor.young_limit`, `actor.y_top`, and
/// refreshes `ctx`'s raw pointers before returning to native JIT code.
fn with_synced_env<R>(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    f: impl FnOnce(&mut InterpTurnEnv<'_, '_>, Option<&mut KernelTurnCtx<'_>>) -> R,
) -> R {
    ctx.rust_env.callout_count = ctx.rust_env.callout_count.wrapping_add(1);
    ctx.sync_native_depths_into_exec(actor);
    let out = {
        let ExecutionHome::Beam(beam) = &mut ctx.rust_env.exec.home else {
            unreachable!("JIT requires Beam execution home");
        };

        let regs = ctx.rust_env.xregs.regs();
        regs[..INLINE_X_REGS].copy_from_slice(&actor.x);
        let mut active_id = ctx.active_mod_id;
        let mut env = InterpTurnEnv {
            raising_bif: None,
            self_pid: actor.pid,
            regs,
            x_window: ctx.x_window as usize,
            fregs: ctx.rust_env.fregs,
            pc: &mut actor.pc,
            reductions_left: &mut actor.reds,
            msg_head: &mut actor.msg_head,
            save_cursor: &mut actor.save_cursor,
            heap: &mut ctx.rust_env.exec.heap,
            gc_reductions: &mut ctx.rust_env.exec.gc_reductions,
            mailbox: &mut ctx.rust_env.exec.mailbox,
            cold_suspended: &mut ctx.rust_env.exec.cold_suspended,
            call_frames: &mut beam.call_frames,
            catch_frames: &mut beam.catch_frames,
            saved_words: &mut beam.saved_words,
            young_stack_watermark: &mut beam.young_stack_watermark,
            ic_table: &mut beam.ic_table,
            module: ctx.rust_env.module,
            active_mod_id: &mut active_id,
            code_server: ctx.rust_env.code_server,
            atoms: ctx.rust_env.atoms,
            timer_wheel: ctx.rust_env.timer_wheel,
            outbox: ctx.rust_env.outbox,
        };
        let res = if let Some(kh) = ctx.rust_env.kernel.as_mut() {
            let mut kctx = KernelTurnCtx {
                dir: kh.dir,
                gates: &mut actor.gates,
                trap_exit: &mut actor.trap_exit,
                links: &mut ctx.rust_env.exec.links,
                monitored_by: &ctx.rust_env.exec.monitors,
                events: kh.events,
                terminate_self: None,
                default_young_cap: kh.default_young_cap,
                default_old_cap: kh.default_old_cap,
                total_reds_base: actor.total_reds,
                turn_budget: kh.turn_budget,
                answering_for_rust_home: false,
            };
            let r = f(&mut env, Some(&mut kctx));
            if let Some(ts) = kctx.terminate_self {
                *kh.terminate_self = Some(ts);
            }
            r
        } else {
            f(&mut env, None)
        };
        ctx.rust_env.module = env.module;
        ctx.x_window = env.x_window as u64;
        actor.x.copy_from_slice(&env.regs[..INLINE_X_REGS]);
        ctx.rust_env.active_mod_id = active_id;
        ctx.active_mod_id = active_id;
        ctx.call_depth = beam.call_frames.len() as u32;
        ctx.catch_depth = beam.catch_frames.len() as u32;
        ctx.y_stack_watermark = beam.young_stack_watermark as u32;
        actor.young_top = ctx.rust_env.exec.heap.young_top as u32;
        // The native code reloads `reds` after the callout, so a collection's
        // cost reaches its next reduction check.
        if ctx.rust_env.exec.gc_reductions != 0 {
            dreamvm_core_exec::interp::bill_collections(
                &mut ctx.rust_env.exec.gc_reductions,
                &mut actor.reds,
                &mut ctx.rust_env.exec.cold_suspended,
            );
        }
        let force_slow = ctx.rust_env.exec.heap.needs_gc
            || ctx
                .rust_env
                .exec
                .cold_suspended
                .as_ref()
                .is_some_and(|c| c.max_heap.size > 0);
        actor.young_limit = if force_slow {
            0
        } else {
            ctx.rust_env.exec.heap.young_alloc_limit() as u32
        };
        actor.y_top = beam.saved_words.len() as u32;
        beam.active_mod_id = active_id;
        res
    };
    ctx.refresh_raw_views();
    out
}

fn finish_unwind_result(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    entry_mod_id: u32,
    unwind_res: Result<usize, TurnOutcome>,
) -> u64 {
    match unwind_res {
        Ok(handler_pc) => {
            if ctx.active_mod_id == entry_mod_id && ctx.call_depth >= ctx.native_floor_depth {
                sentinel_jump_local(handler_pc as u32)
            } else {
                actor.pc = handler_pc as u32;
                ctx.set_exit(RAW_KIND_MODULE_SWITCH, handler_pc as u64)
            }
        }
        Err(out) => ctx.set_exit_outcome(out),
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_gc_alloc(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    need_words: u64,
    live_plus_one: u64,
) -> u64 {
    let pc = actor.pc as usize;
    let outcome = with_synced_env(actor, ctx, |env, _| {
        if live_plus_one > 0 {
            env.clear_x_regs_from((live_plus_one - 1) as usize);
        }
        let hn = need_words as usize;
        if env.heap_lacks(hn) {
            gc_turn_roots(env, None, hn);
        }
        if dreamvm_core_exec::interp::has_isolate_quota_refusal(env) {
            let reds = *env.reductions_left;
            return Some(Err(
                dreamvm_core_exec::interp::handle_isolate_quota_refusal(env, pc, reds),
            ));
        }
        if exceeds_max_heap_kill(env) {
            return Some(Ok(()));
        }
        None
    });
    match outcome {
        Some(Ok(())) => ctx.set_exit_outcome(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED)),
        Some(Err(Ok(handler_pc))) => {
            actor.pc = handler_pc as u32;
            ctx.set_exit(RAW_KIND_MODULE_SWITCH, handler_pc as u64)
        }
        Some(Err(Err(out))) => ctx.set_exit_outcome(out),
        None => 0,
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_allocate_stack_heap(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    stack_need: u64,
    packed_live_and_heap: u64,
) -> u64 {
    let pc = actor.pc as usize;
    let outcome = with_synced_env(actor, ctx, |env, _| {
        let sn = stack_need as usize;
        let hn = (packed_live_and_heap & 0xFFFF_FFFF) as usize;
        let live_plus_one = packed_live_and_heap >> 32;
        let stack_exceeds_max = sn > 0
            && env.cold_suspended.as_ref().is_some_and(|c| {
                c.max_heap.size > 0
                    && (env.heap.young_top + env.heap.old_top + env.stack_words() + sn) as u64
                        > c.max_heap.size
            });
        if env.heap_lacks(hn) || stack_exceeds_max {
            if live_plus_one > 0 {
                env.clear_x_regs_from((live_plus_one - 1) as usize);
            }
            gc_turn_roots(env, None, hn);
        }
        if sn > 0 && !dreamvm_core_exec::interp::has_isolate_quota_refusal(env) {
            dreamvm_core_exec::interp::reserve_stack_words(env, sn);
        }
        if dreamvm_core_exec::interp::has_isolate_quota_refusal(env) {
            let reds = *env.reductions_left;
            return Some(Err(
                dreamvm_core_exec::interp::handle_isolate_quota_refusal(env, pc, reds),
            ));
        }
        if sn > 0 {
            env.saved_words
                .resize(env.saved_words.len() + sn, RawWord::nil());
        }
        if exceeds_max_heap_kill(env) {
            return Some(Ok(()));
        }
        None
    });
    match outcome {
        Some(Ok(())) => ctx.set_exit_outcome(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED)),
        Some(Err(Ok(handler_pc))) => {
            actor.pc = handler_pc as u32;
            ctx.set_exit(RAW_KIND_MODULE_SWITCH, handler_pc as u64)
        }
        Some(Err(Err(out))) => ctx.set_exit_outcome(out),
        None => 0,
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_push_beam_frame(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    ret_pc: u64,
    saved_base_y: u64,
) -> u64 {
    ctx.rust_env.callout_count = ctx.rust_env.callout_count.wrapping_add(1);
    ctx.sync_native_depths_into_exec(actor);
    let mod_id = ctx.active_mod_id;
    if let ExecutionHome::Beam(beam) = &mut ctx.rust_env.exec.home {
        beam.call_frames.push(CallFrame {
            caller_mod_id: mod_id,
            ret_pc: ret_pc as u32,
            saved_base: saved_base_y as u32,
            ret_dst: CALL_FRAME_BEAM_MARKER,
            saved_count: 0,
        });
        ctx.call_depth = beam.call_frames.len() as u32;
    }
    ctx.refresh_raw_views();
    0
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_pop_beam_frame(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    ret_val_raw: u64,
    current_pc: u64,
) -> u64 {
    ctx.rust_env.callout_count = ctx.rust_env.callout_count.wrapping_add(1);
    ctx.sync_native_depths_into_exec(actor);
    let ret_val = RawWord(ret_val_raw);
    let entry_mod_id = ctx.active_mod_id;
    let popped = if let ExecutionHome::Beam(beam) = &mut ctx.rust_env.exec.home {
        let f = beam.call_frames.pop();
        ctx.call_depth = beam.call_frames.len() as u32;
        let frame_base = beam
            .call_frames
            .last()
            .map_or(0, |cf| cf.saved_base as usize)
            .min(beam.saved_words.len());
        beam.young_stack_watermark = beam.young_stack_watermark.min(frame_base);
        ctx.y_stack_watermark = beam.young_stack_watermark as u32;
        f
    } else {
        None
    };

    let Some(frame) = popped else {
        return ctx.set_exit_outcome(TurnOutcome::completed(ret_val));
    };

    if frame.ret_dst != CALL_FRAME_BEAM_MARKER {
        // Synthetic `CallLocal` frame: restore `saved_count` X registers from `saved_words`.
        let ok = with_synced_env(actor, ctx, |env, _| {
            let base = frame.saved_base as usize;
            let count = frame.saved_count as usize;
            let Some(saved) = env.saved_words.get(base..base + count) else {
                return false;
            };
            env.regs[..count].copy_from_slice(saved);
            env.saved_words.truncate(base);
            env.regs[(frame.ret_dst as usize) & 0xF] = ret_val;
            true
        });
        if !ok {
            return ctx.set_exit_outcome(TurnOutcome::fault(FAULT_BAD_CALL_FRAME));
        }
    } else {
        actor.x[0] = ret_val;
    }

    if frame.caller_mod_id == entry_mod_id && ctx.call_depth >= ctx.native_floor_depth {
        ctx.refresh_raw_views();
        sentinel_jump_local(frame.ret_pc)
    } else {
        // The caller's image is resolved before any of its identity is published, so a
        // return address into an image this process no longer has faults in place beside
        // the callee's image instead of pairing the caller's id and pc with it.
        let Some(caller_mod) = ctx
            .rust_env
            .code_server
            .and_then(|cs| cs.get_by_id(frame.caller_mod_id))
        else {
            actor.pc = current_pc as u32;
            return ctx.set_exit_outcome(TurnOutcome::fault(FAULT_BAD_CALL_FRAME));
        };
        ctx.rust_env.module = caller_mod;
        ctx.rust_env.active_mod_id = frame.caller_mod_id;
        ctx.active_mod_id = frame.caller_mod_id;
        if let ExecutionHome::Beam(beam) = &mut ctx.rust_env.exec.home {
            beam.active_mod_id = frame.caller_mod_id;
        }
        ctx.refresh_raw_views();
        actor.pc = frame.ret_pc;
        ctx.set_exit(RAW_KIND_MODULE_SWITCH, frame.ret_pc as u64)
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_call_ext(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    packed_ext_and_tail: u64,
    current_pc: u64,
) -> u64 {
    let ext_idx = (packed_ext_and_tail & 0xFFFF_FFFF) as usize;
    let is_tail = (packed_ext_and_tail >> 32) != 0;
    let pc = current_pc as usize;
    let entry_mod_id = ctx.active_mod_id;

    if entry_mod_id != ctx.rust_env.active_mod_id {
        ctx.rust_env.active_mod_id = entry_mod_id;
        if let Some(cs) = ctx.rust_env.code_server
            && let Some(m) = cs.get_by_id(entry_mod_id)
        {
            ctx.rust_env.module = m;
        }
    }

    // Fast path for `BCallExt` and `BCallExtOnly` hitting a cached `CoreBifRegistry` slot
    // (`arity <= 6`, no trace/max-heap gates): executes directly over `actor.x[..arity]` without
    // syncing the register file or resizing `call_frames`/`catch_frames`/`saved_words`!
    if actor.gates == 0
        && ctx
            .rust_env
            .exec
            .cold_suspended
            .as_ref()
            .is_none_or(|c| c.max_heap.size == 0)
        && let Some(&ext) = ctx.rust_env.module.ext_calls.get(ext_idx)
        && ext.arity <= 6
        && let Some(bic) = ctx.rust_env.module.bif_ics.get(ext.bif_ic_idx as usize)
    {
        let raw_ic = bic.raw_state();
        if raw_ic < dreamvm_core_exec::beam_ops::BIF_SLOT_ERL_SPECIAL_MIN
            && !dreamvm_core_exec::beam_ops::bif_slot_parks_caller(raw_ic as usize)
            && let Some(atoms) = ctx.rust_env.atoms
            && ctx.rust_env.code_server.is_none_or(|cs| {
                cs.is_bif_slot_allowed(raw_ic as usize)
                    && cs.is_mfa_surface_allowed(atoms, ext.mod_atom, ext.fun_atom, ext.arity)
            })
        {
            let heap_start = actor.young_top as usize;
            ctx.rust_env.exec.heap.young_top = heap_start;
            let arity_u = ext.arity as usize;
            let mut dirty_slot = ctx
                .rust_env
                .exec
                .cold_suspended
                .as_mut()
                .and_then(|cold| cold.dirty_slot.take());
            let outcome = dreamvm_core_exec::beam_ops::try_eval_jit_core_bif_non_parking(
                &mut ctx.rust_env.exec.heap,
                actor.pid,
                atoms,
                ctx.rust_env.code_server,
                raw_ic as usize,
                &mut dirty_slot,
                actor.reds,
                &actor.x[..arity_u],
            );
            if dirty_slot.is_some() {
                dreamvm_core_exec::beam_ops::ensure_cold_state(
                    &mut ctx.rust_env.exec.cold_suspended,
                )
                .dirty_slot = dirty_slot;
            }
            dreamvm_core_exec::beam_ops::take_turn_signals(
                ctx.rust_env
                    .kernel
                    .as_mut()
                    .map(|kernel| &mut *kernel.events),
            );
            match outcome {
                dreamvm_core_exec::beam_ops::FastJitBifOutcome::Ok(val) => {
                    actor.x[0] = val;
                    actor.young_top = ctx.rust_env.exec.heap.young_top as u32;
                    actor.young_limit = if ctx.rust_env.exec.heap.needs_gc {
                        0
                    } else {
                        ctx.rust_env.exec.heap.young_alloc_limit() as u32
                    };
                    ctx.refresh_space_ptrs();
                    // Fast BIFs such as `ets:insert/2` or `persistent_term:put/2` can call
                    // `BinStore::freeze_to_shared` (`Writable` -> `Shared`), freeing the previous
                    // `TrackedBinVec` backing buffer without moving `young_ptr` or `old_ptr`.
                    ctx.cached_refc_bin_id = u64::MAX;
                    ctx.cached_refc_ptr = core::ptr::null();
                    ctx.cached_refc_len = 0;
                    ctx.cached_bin_word = u64::MAX;
                    ctx.cached_bin_ptr = core::ptr::null();
                    if let Some(cold) = ctx.rust_env.exec.cold_suspended.as_mut()
                        && cold.save_calls > 0
                    {
                        if cold.last_calls.len() >= usize::from(cold.save_calls) {
                            cold.last_calls.pop_front();
                        }
                        cold.last_calls
                            .push_back(dreamvm_core_actor::SavedCall::Export {
                                module: ext.mod_atom,
                                function: ext.fun_atom,
                                arity: ext.arity,
                            });
                    }
                    dreamvm_core_exec::beam_ops::charge_bif_call(
                        &mut actor.reds,
                        &mut ctx.rust_env.exec.cold_suspended,
                    );
                    if is_tail {
                        return finish_fast_tail_bif_return(
                            actor,
                            ctx,
                            entry_mod_id,
                            val,
                            current_pc,
                        );
                    }
                    if actor.reds == 0 {
                        actor.pc = (pc + 1) as u32;
                        return ctx.set_exit_outcome(TurnOutcome::YIELD);
                    }
                    return 0;
                }
                dreamvm_core_exec::beam_ops::FastJitBifOutcome::Collect(val, heap_start, ov) => {
                    actor.young_top = ctx.rust_env.exec.heap.young_top as u32;
                    let relocated = with_synced_env(actor, ctx, |env, _| {
                        let mut w = val;
                        let gc_delayed = env
                            .cold_suspended
                            .as_ref()
                            .is_some_and(|cold| cold.gc_delayed);
                        if let Some(ov) = ov {
                            if gc_delayed {
                                env.heap.absorb_overflow(
                                    ov,
                                    heap_start,
                                    core::slice::from_mut(&mut w),
                                );
                            } else {
                                env.saved_words.push(w);
                                dreamvm_core_exec::interp::gc_turn_roots(env, Some(&ov), 0);
                                w = env.saved_words.pop().unwrap_or(w);
                            }
                        } else if !gc_delayed {
                            env.saved_words.push(w);
                            dreamvm_core_exec::interp::gc_turn_roots(env, None, 0);
                            w = env.saved_words.pop().unwrap_or(w);
                        }
                        dreamvm_core_exec::beam_ops::save_call(
                            env,
                            dreamvm_core_actor::SavedCall::Export {
                                module: ext.mod_atom,
                                function: ext.fun_atom,
                                arity: ext.arity,
                            },
                        );
                        dreamvm_core_exec::beam_ops::charge_bif_call(
                            env.reductions_left,
                            env.cold_suspended,
                        );
                        (w, exceeds_max_heap_kill(env))
                    });
                    if relocated.1 {
                        return ctx.set_exit_outcome(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED));
                    }
                    let relocated = relocated.0;
                    actor.x[0] = relocated;
                    if is_tail {
                        return finish_fast_tail_bif_return(
                            actor,
                            ctx,
                            entry_mod_id,
                            relocated,
                            current_pc,
                        );
                    }
                    if actor.reds == 0 {
                        actor.pc = (pc + 1) as u32;
                        return ctx.set_exit_outcome(TurnOutcome::YIELD);
                    }
                    return 0;
                }
                dreamvm_core_exec::beam_ops::FastJitBifOutcome::Failed(fail, ov) => {
                    actor.young_top = ctx.rust_env.exec.heap.young_top as u32;
                    let res = with_synced_env(actor, ctx, |env, kctx| {
                        dreamvm_core_exec::beam_ops::finish_jit_core_bif_failure(
                            env,
                            kctx,
                            pc,
                            (ext.mod_atom, ext.fun_atom, ext.arity),
                            is_tail,
                            heap_start,
                            fail,
                            ov,
                        )
                    });
                    return finish_ext_call(actor, ctx, entry_mod_id, pc, is_tail, res);
                }
                dreamvm_core_exec::beam_ops::FastJitBifOutcome::Skip => {}
            }
        }
    }

    let res = with_synced_env(
        actor,
        ctx,
        |env, kctx| -> Result<Option<usize>, TurnOutcome> {
            let Some(&ext) = env.module.ext_calls.get(ext_idx) else {
                return Err(TurnOutcome::fault(FAULT_BAD_INSN));
            };
            let is_native_bif = dreamvm_core_exec::beam_ops::is_ext_call_native_bif(
                env.module,
                &ext,
                env.atoms,
                env.code_server,
            );
            let sandbox_blocked = env.code_server.is_some_and(|cs| {
                !cs.is_sandbox_trusted()
                    && env.atoms.is_some_and(|a| {
                        !dreamvm_core_exec::beam_ops::sandbox_allows_mfa(
                            Some(cs),
                            a,
                            ext.mod_atom,
                            ext.fun_atom,
                            ext.arity,
                        )
                    })
            });

            let has_parked_dirty = env
                .cold_suspended
                .as_deref()
                .is_some_and(|c| c.parked_dirty_snapshot.is_some());
            let is_patched_stub = !is_native_bif
                && !sandbox_blocked
                && !env.module.nif_stub_entries.is_empty()
                && env.module.nif_stub_entries.iter().any(|e| {
                    e.pc as usize == pc && e.fun_atom == ext.fun_atom && e.arity == ext.arity
                });
            let resolved_target = if is_native_bif
                || sandbox_blocked
                || has_parked_dirty
                || is_patched_stub
            {
                None
            } else if let Some(cs) = env.code_server {
                let mod_ep = cs.module_epoch_of(ext.mod_atom);
                let ic = &env.module.export_ics[ext.export_ic_idx as usize];
                if let Some(hit) = ic.probe(mod_ep) {
                    // A cached entry stays until clearing the module resets the cache.
                    if ic.rx_entry() == 0
                        && let Some(m) = cs.get_by_id(hit.0)
                    {
                        let rx = tagged_export_rx_for_pc(m, hit.1, ext.arity, cs.sandbox_surface());
                        if rx != 0 {
                            crate::safe_aot_entry::populate_export_ic(ic, mod_ep, hit.0, hit.1, rx);
                        }
                    }
                    Some(hit)
                } else if cs.has_pending_on_load(ext.mod_atom) {
                    match cs.resolve_export_for_caller(
                        env.self_pid,
                        ext.mod_atom,
                        ext.fun_atom,
                        ext.arity,
                    ) {
                        ExportLookup::Resolved { mod_id, entry_pc } => Some((mod_id, entry_pc)),
                        ExportLookup::ParkOnLoadPending => {
                            *env.pc = pc as u32;
                            *env.reductions_left = 0;
                            return Err(TurnOutcome {
                                kind: TurnKind::Trap,
                                payload: pack_on_load_trap_payload(ext.mod_atom),
                            });
                        }
                        ExportLookup::Undef => None,
                    }
                } else if let Some((target_id, entry_pc)) =
                    cs.resolve_export(ext.mod_atom, ext.fun_atom, ext.arity)
                {
                    let target = cs.get_by_id(target_id);
                    // The cache is fresh while `ext.mod_atom`'s epoch holds. A redirected
                    // export lives in another module, whose reload that epoch misses.
                    if target.is_some_and(|m| m.name_atom == ext.mod_atom) {
                        let rx_ptr = target.map_or(0, |m| {
                            tagged_export_rx_for_pc(m, entry_pc, ext.arity, cs.sandbox_surface())
                        });
                        crate::safe_aot_entry::populate_export_ic(
                            ic, mod_ep, target_id, entry_pc, rx_ptr,
                        );
                    }
                    Some((target_id, entry_pc))
                } else {
                    None
                }
            } else if ext.mod_atom == env.module.name_atom {
                env.module
                    .find_export(ext.fun_atom, ext.arity)
                    .map(|entry_pc| (*env.active_mod_id, entry_pc))
            } else {
                None
            };

            if let Some((target_mod_id, entry_pc)) = resolved_target {
                // Pick the callee's image before anything records the call, so a module
                // that is gone leaves the caller where it was.
                let next_mod = if target_mod_id != *env.active_mod_id {
                    env.code_server.and_then(|cs| cs.get_by_id(target_mod_id))
                } else {
                    None
                };
                if next_mod.is_none()
                    && target_mod_id != *env.active_mod_id
                    && env.code_server.is_some()
                {
                    *env.pc = pc as u32;
                    return Err(TurnOutcome::fault(FAULT_BAD_CALL_FRAME));
                }
                if !is_tail {
                    env.call_frames.push(CallFrame {
                        caller_mod_id: *env.active_mod_id,
                        ret_pc: (pc + 1) as u32,
                        saved_base: env.saved_words.len() as u32,
                        ret_dst: CALL_FRAME_BEAM_MARKER,
                        saved_count: 0,
                    });
                }
                if let Some(next_mod) = next_mod {
                    env.enter_module(next_mod);
                    *env.active_mod_id = target_mod_id;
                }
                *env.reductions_left = env.reductions_left.saturating_sub(1);
                Ok(Some(entry_pc as usize))
            } else {
                let bif_ic = env.module.bif_ics.get(ext.bif_ic_idx as usize);
                let mut reds = *env.reductions_left;
                let r = dispatch_mfa_with_ic_kernel(
                    env,
                    pc,
                    &mut reds,
                    ext.mod_atom,
                    ext.fun_atom,
                    ext.arity,
                    is_tail,
                    bif_ic,
                    kctx,
                );
                if r.is_ok() {
                    *env.reductions_left = reds;
                }
                r
            }
        },
    );

    finish_ext_call(actor, ctx, entry_mod_id, pc, is_tail, res)
}

/// Turns where a settled external call continues into what native code returns.
fn finish_ext_call(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    entry_mod_id: u32,
    pc: usize,
    is_tail: bool,
    res: Result<Option<usize>, TurnOutcome>,
) -> u64 {
    match res {
        Ok(Some(next_pc)) => {
            if actor.reds == 0
                || (actor.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) != 0
                || ctx
                    .rust_env
                    .code_server
                    .is_some_and(|cs| cs.has_every_process_breakpoints())
            {
                actor.pc = next_pc as u32;
                ctx.set_exit_outcome(TurnOutcome::YIELD)
            } else if ctx.active_mod_id != entry_mod_id || ctx.call_depth < ctx.native_floor_depth {
                actor.pc = next_pc as u32;
                ctx.set_exit(RAW_KIND_MODULE_SWITCH, next_pc as u64)
            } else if next_pc == pc + 1 && !is_tail {
                0
            } else {
                sentinel_jump_local(next_pc as u32)
            }
        }
        Ok(None) => 0,
        Err(out) => ctx.set_exit_outcome(out),
    }
}

#[inline]
fn finish_fast_tail_bif_return(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    entry_mod_id: u32,
    val: RawWord,
    current_pc: u64,
) -> u64 {
    if ctx.call_depth == ctx.native_floor_depth {
        return ctx.set_exit(RAW_KIND_COMPLETED, val.0);
    }
    if ctx.call_depth > ctx.native_floor_depth {
        let frame_opt = if let ExecutionHome::Beam(beam) = &mut ctx.rust_env.exec.home {
            let idx = (ctx.call_depth as usize).saturating_sub(1);
            beam.call_frames.get(idx).copied()
        } else {
            None
        };
        if let Some(frame) = frame_opt
            && frame.ret_dst == CALL_FRAME_BEAM_MARKER
        {
            let caller_mod = if frame.caller_mod_id == entry_mod_id {
                None
            } else {
                let Some(caller_mod) = ctx
                    .rust_env
                    .code_server
                    .and_then(|cs| cs.get_by_id(frame.caller_mod_id))
                else {
                    // Nothing of the caller is published: fault beside the callee's image.
                    actor.pc = current_pc as u32;
                    return ctx.set_exit_outcome(TurnOutcome::fault(FAULT_BAD_CALL_FRAME));
                };
                Some(caller_mod)
            };
            ctx.call_depth -= 1;
            if let ExecutionHome::Beam(beam) = &mut ctx.rust_env.exec.home {
                let frame_base = if ctx.call_depth > 0 {
                    beam.call_frames[(ctx.call_depth as usize) - 1].saved_base
                } else {
                    0
                }
                .min(actor.y_top);
                ctx.y_stack_watermark = ctx.y_stack_watermark.min(frame_base);
                beam.young_stack_watermark = ctx.y_stack_watermark as usize;
                if frame.caller_mod_id != entry_mod_id {
                    beam.active_mod_id = frame.caller_mod_id;
                }
            }
            let Some(caller_mod) = caller_mod else {
                if actor.reds == 0 {
                    actor.pc = frame.ret_pc;
                    return ctx.set_exit_outcome(TurnOutcome::YIELD);
                }
                return sentinel_jump_local(frame.ret_pc);
            };
            ctx.rust_env.module = caller_mod;
            ctx.rust_env.active_mod_id = frame.caller_mod_id;
            ctx.active_mod_id = frame.caller_mod_id;
            ctx.refresh_raw_views();
            actor.pc = frame.ret_pc;
            return ctx.set_exit(RAW_KIND_MODULE_SWITCH, frame.ret_pc as u64);
        }
    }
    rt_pop_beam_frame(actor, ctx, val.0, current_pc)
}

#[inline]
fn read_op16_from_jit(
    actor: &ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    op: dreamvm_core_code::Op16,
) -> RawWord {
    match op.kind() {
        dreamvm_core_code::Op16::KIND_X => {
            let idx = (op.payload_u16() as usize) & (dreamvm_core_code::MAX_X_REGS - 1);
            if idx < INLINE_X_REGS {
                actor.x[idx]
            } else {
                ctx.rust_env.xregs.regs()[idx]
            }
        }
        dreamvm_core_code::Op16::KIND_Y => {
            let y_idx = op.payload_u16() as usize;
            if let ExecutionHome::Beam(beam) = &ctx.rust_env.exec.home {
                let top = actor.y_top as usize;
                if let Some(pos) = top.checked_sub(1 + y_idx) {
                    return beam.saved_words.get(pos).copied().unwrap_or(RawWord::nil());
                }
            }
            RawWord::nil()
        }
        dreamvm_core_code::Op16::KIND_SMALL14 => RawWord::small(op.as_signed_i14()),
        _ => ctx
            .rust_env
            .module
            .root_literals
            .get(op.payload_u16() as usize)
            .copied()
            .unwrap_or(RawWord::nil()),
    }
}

/// Shows native code the nursery again after a guard BIF's allocations were rolled back.
#[inline]
fn refresh_after_guard_rollback(actor: &mut ActorHot, ctx: &mut JitTurnCtx<'_, '_>) {
    let heap = &ctx.rust_env.exec.heap;
    actor.young_top = heap.young_top as u32;
    actor.young_limit = if heap.needs_gc {
        0
    } else {
        heap.young_alloc_limit() as u32
    };
    ctx.refresh_space_ptrs();
    ctx.cached_refc_bin_id = u64::MAX;
    ctx.cached_refc_ptr = core::ptr::null();
    ctx.cached_refc_len = 0;
    ctx.cached_bin_word = u64::MAX;
    ctx.cached_bin_ptr = core::ptr::null();
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_call_bif_site(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    site_idx: u64,
    current_pc: u64,
) -> u64 {
    let pc = current_pc as usize;
    let entry_mod_id = ctx.active_mod_id;

    if entry_mod_id != ctx.rust_env.active_mod_id {
        ctx.rust_env.active_mod_id = entry_mod_id;
        if let Some(cs) = ctx.rust_env.code_server
            && let Some(m) = cs.get_by_id(entry_mod_id)
        {
            ctx.rust_env.module = m;
        }
    }

    // Fast path for `BBifCall` hitting a cached `CoreBifRegistry` slot without `with_synced_env`.
    if ctx
        .rust_env
        .exec
        .cold_suspended
        .as_ref()
        .is_none_or(|c| c.max_heap.size == 0)
        && let Some(&site) = ctx.rust_env.module.bif_sites.get(site_idx as usize)
        && let Some(bic) = ctx.rust_env.module.bif_ics.get(site.bif_ic_idx as usize)
    {
        let raw_ic = bic.raw_state();
        if raw_ic < dreamvm_core_exec::beam_ops::BIF_SLOT_ERL_SPECIAL_MIN
            && !dreamvm_core_exec::beam_ops::bif_slot_parks_caller(raw_ic as usize)
            && let Some(atoms) = ctx.rust_env.atoms
            && ctx.rust_env.code_server.is_none_or(|cs| {
                cs.is_bif_slot_allowed(raw_ic as usize)
                    && cs.is_mfa_surface_allowed(atoms, site.mod_atom, site.fun_atom, site.arity)
            })
        {
            let arity_u = (site.arity as usize).min(3);
            let mut args_buf = [RawWord::nil(); 3];
            for (i, slot) in args_buf.iter_mut().enumerate().take(arity_u) {
                *slot = read_op16_from_jit(actor, ctx, site.args[i]);
            }
            let is_guard = site.fail_pc != NO_FAIL_PC;
            let heap_start = actor.young_top as usize;
            ctx.rust_env.exec.heap.young_top = heap_start;
            let outcome = dreamvm_core_exec::beam_ops::try_eval_jit_core_bif_site_fast(
                &mut ctx.rust_env.exec.heap,
                actor.pid,
                atoms,
                ctx.rust_env.code_server,
                raw_ic as usize,
                is_guard,
                &args_buf[..arity_u],
            );
            dreamvm_core_exec::beam_ops::take_turn_signals(
                ctx.rust_env
                    .kernel
                    .as_mut()
                    .map(|kernel| &mut *kernel.events),
            );
            match outcome {
                dreamvm_core_exec::beam_ops::FastJitBifOutcome::Ok(val) => {
                    dreamvm_core_exec::beam_ops::charge_bif_extra_reductions(
                        &mut actor.reds,
                        &mut ctx.rust_env.exec.cold_suspended,
                    );
                    let _ = dreamvm_core_exec::beam_ops::take_error_cause();
                    actor.young_top = ctx.rust_env.exec.heap.young_top as u32;
                    actor.young_limit = if ctx.rust_env.exec.heap.needs_gc {
                        0
                    } else {
                        ctx.rust_env.exec.heap.young_alloc_limit() as u32
                    };
                    ctx.refresh_space_ptrs();
                    ctx.cached_refc_bin_id = u64::MAX;
                    ctx.cached_refc_ptr = core::ptr::null();
                    ctx.cached_refc_len = 0;
                    ctx.cached_bin_word = u64::MAX;
                    ctx.cached_bin_ptr = core::ptr::null();
                    return val.0;
                }
                dreamvm_core_exec::beam_ops::FastJitBifOutcome::Collect(val, heap_start, ov) => {
                    dreamvm_core_exec::beam_ops::charge_bif_extra_reductions(
                        &mut actor.reds,
                        &mut ctx.rust_env.exec.cold_suspended,
                    );
                    let _ = dreamvm_core_exec::beam_ops::take_error_cause();
                    actor.young_top = ctx.rust_env.exec.heap.young_top as u32;
                    let relocated = with_synced_env(actor, ctx, |env, _| {
                        let mut w = val;
                        let gc_delayed = env
                            .cold_suspended
                            .as_ref()
                            .is_some_and(|cold| cold.gc_delayed);
                        if let Some(ov) = ov {
                            if gc_delayed {
                                env.heap.absorb_overflow(
                                    ov,
                                    heap_start,
                                    core::slice::from_mut(&mut w),
                                );
                            } else {
                                env.saved_words.push(w);
                                dreamvm_core_exec::interp::gc_turn_roots(env, Some(&ov), 0);
                                w = env.saved_words.pop().unwrap_or(w);
                            }
                        } else if !gc_delayed {
                            env.saved_words.push(w);
                            dreamvm_core_exec::interp::gc_turn_roots(env, None, 0);
                            w = env.saved_words.pop().unwrap_or(w);
                        }
                        w
                    });
                    return relocated.0;
                }
                // An ordinary guard failure needs no interpreter frame: nothing the BIF
                // allocated is left.
                dreamvm_core_exec::beam_ops::FastJitBifOutcome::Failed(
                    CoreBifFailure::Fast(..) | CoreBifFailure::Cold { .. },
                    _,
                ) if is_guard && !dreamvm_core_heap::quota::is_current_isolate_terminated() => {
                    refresh_after_guard_rollback(actor, ctx);
                    return SENTINEL_GUARD_FAIL;
                }
                dreamvm_core_exec::beam_ops::FastJitBifOutcome::Failed(fail, ov) => {
                    actor.young_top = ctx.rust_env.exec.heap.young_top as u32;
                    let settled = with_synced_env(actor, ctx, |env, _| {
                        dreamvm_core_exec::beam_ops::finish_jit_core_bif_site_failure(
                            env, pc, &site, heap_start, fail, ov,
                        )
                    });
                    return finish_bif_site(actor, ctx, entry_mod_id, settled);
                }
                dreamvm_core_exec::beam_ops::FastJitBifOutcome::Skip => {}
            }
        }
    }

    let outcome = with_synced_env(actor, ctx, |env, kctx| {
        let Some(&site) = env.module.bif_sites.get(site_idx as usize) else {
            return BifSiteOutcome::Unwound(Err(TurnOutcome::fault(FAULT_BAD_INSN)));
        };
        eval_bif_site_with_kernel(env, pc, &site, kctx)
    });
    finish_bif_site(actor, ctx, entry_mod_id, outcome)
}

/// Turns how a `bif` instruction ended into what native code returns.
fn finish_bif_site(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    entry_mod_id: u32,
    outcome: BifSiteOutcome,
) -> u64 {
    match outcome {
        BifSiteOutcome::Value(val) => val.0,
        BifSiteOutcome::GuardFailed => SENTINEL_GUARD_FAIL,
        BifSiteOutcome::Unwound(unwound) => finish_unwind_result(actor, ctx, entry_mod_id, unwound),
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_body_binop(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    packed_op_and_pc: u64,
    insn_raw: u64,
) -> u64 {
    let op_byte = (packed_op_and_pc & 0xFF) as u8;
    let pc = (packed_op_and_pc >> 32) as usize;
    let insn = Insn(insn_raw);
    let code = match op_byte {
        v if v == Opcode::BAdd as u8 => Opcode::BAdd,
        v if v == Opcode::BSub as u8 => Opcode::BSub,
        v if v == Opcode::BMul as u8 => Opcode::BMul,
        v if v == Opcode::BDiv as u8 => Opcode::BDiv,
        v if v == Opcode::BRem as u8 => Opcode::BRem,
        v if v == Opcode::BBand as u8 => Opcode::BBand,
        v if v == Opcode::BBor as u8 => Opcode::BBor,
        v if v == Opcode::BBxor as u8 => Opcode::BBxor,
        v if v == Opcode::BBsl as u8 => Opcode::BBsl,
        _ => Opcode::BBsr,
    };
    let entry_mod_id = ctx.active_mod_id;
    let res = with_synced_env(actor, ctx, |env, _| {
        let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
        let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_c16());
        match eval_body_binop(env, code, lhs, rhs) {
            Ok(val) => Ok(val),
            Err(reason_atom) => {
                if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                    *env.pc = pc as u32;
                    *env.reductions_left = 0;
                    return Err(Err(TurnOutcome::YIELD));
                }
                let reds = *env.reductions_left;
                // Read again: evaluating may have collected, which moved the operands.
                let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_c16());
                Err(raise_arith_op_error(
                    env,
                    pc,
                    reds,
                    code,
                    &[lhs, rhs],
                    reason_atom,
                ))
            }
        }
    });
    match res {
        Ok(val) => val.0,
        Err(unwind_res) => finish_unwind_result(actor, ctx, entry_mod_id, unwind_res),
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_body_unop(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    packed_op_and_pc: u64,
    insn_raw: u64,
) -> u64 {
    let op_byte = (packed_op_and_pc & 0xFF) as u8;
    let pc = (packed_op_and_pc >> 32) as usize;
    let insn = Insn(insn_raw);
    let code = if op_byte == Opcode::BNeg as u8 {
        Opcode::BNeg
    } else {
        Opcode::BBnot
    };
    let entry_mod_id = ctx.active_mod_id;
    let res = with_synced_env(actor, ctx, |env, _| {
        let arg = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
        match eval_body_unop(env, code, arg) {
            Ok(val) => Ok(val),
            Err(reason_atom) => {
                if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                    *env.pc = pc as u32;
                    *env.reductions_left = 0;
                    return Err(Err(TurnOutcome::YIELD));
                }
                let reds = *env.reductions_left;
                // Read again: evaluating may have collected, which moved the operand.
                let arg = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                Err(raise_arith_op_error(
                    env,
                    pc,
                    reds,
                    code,
                    &[arg],
                    reason_atom,
                ))
            }
        }
    });
    match res {
        Ok(val) => val.0,
        Err(unwind_res) => finish_unwind_result(actor, ctx, entry_mod_id, unwind_res),
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_cmp_or_test(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    op_byte_u64: u64,
    insn_raw: u64,
) -> u64 {
    let op_byte = op_byte_u64 as u8;
    let insn = Insn(insn_raw);
    let pass = with_synced_env(actor, ctx, |env, _| match op_byte {
        x if x == Opcode::BIsType as u8 => {
            let Some(kind) = TypeTestKind::from_u8(insn.flags_u8()) else {
                return false;
            };
            let val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            eval_type_test(env.heap, kind, val)
        }
        x if x == Opcode::BIsFunction2 as u8 => {
            let val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let arity_w = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            eval_is_function2(env.heap, val, arity_w, env.module, env.code_server)
        }
        x if x == Opcode::BIsEqExact as u8 => {
            let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            eq_exact(env.heap, env.atoms, lhs, rhs)
        }
        x if x == Opcode::BIsNeExact as u8 => {
            let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            !eq_exact(env.heap, env.atoms, lhs, rhs)
        }
        x if x == Opcode::BIsEq as u8 => {
            let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            eq_arith(env.heap, env.atoms, lhs, rhs)
        }
        x if x == Opcode::BIsNe as u8 => {
            let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            !eq_arith(env.heap, env.atoms, lhs, rhs)
        }
        x if x == Opcode::BIsLt as u8 => {
            let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            cmp_terms(env.heap, env.atoms, lhs, rhs) == core::cmp::Ordering::Less
        }
        x if x == Opcode::BIsGe as u8 => {
            let lhs = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let rhs = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            cmp_terms(env.heap, env.atoms, lhs, rhs) != core::cmp::Ordering::Less
        }
        x if x == Opcode::BHasMapFields as u8 => {
            let Some(desc) = env.module.map_ops.get(insn.imm_u32() as usize) else {
                return false;
            };
            exec_has_map_fields(env, insn.op_a16(), desc)
        }
        _ => false,
    });
    u64::from(pass)
}

/// Packs the `rt_select_jump` selector: jump-table index in bits `0..30`, the
/// preemption-enabled flag in bit `30`, the tuple-arity flag in bit `31`, and
/// the selecting instruction's pc in bits `32..64`.
pub const fn select_jump_arg(jt_idx: usize, pc: usize, tuple_arity: bool, preemptive: bool) -> u64 {
    (jt_idx as u64 & 0x3FFF_FFFF)
        | ((preemptive as u64) << 30)
        | ((tuple_arity as u64) << 31)
        | ((pc as u64) << 32)
}

/// Shared callout for `BSelectVal` / `BSelectTupleArity` / `SelectValJump` forms the
/// compiler does not inline. In preemptive mode, a selected backward edge pays one
/// reduction like the interpreter and yields at the target once the budget is spent.
#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_select_jump(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    packed_selector: u64,
    val_raw: u64,
) -> u64 {
    let jt_idx = (packed_selector & 0x3FFF_FFFF) as usize;
    let preemptive = (packed_selector >> 30) & 1 != 0;
    let is_tuple_arity = (packed_selector >> 31) & 1 != 0;
    let pc = (packed_selector >> 32) as u32;
    let val = RawWord(val_raw);
    let target_opt = with_synced_env(actor, ctx, |env, _| {
        let jt = env.module.jump_tables.get(jt_idx)?;
        if is_tuple_arity {
            Some(match tuple_arity_of(env.heap, val) {
                Some(arity) => jt.resolve_tuple_arity(arity),
                None => jt.resolve(RawWord::NON_VALUE),
            })
        } else {
            Some(dreamvm_core_exec::beam_ops::resolve_select_val_jump(
                env, jt, val,
            ))
        }
    });
    match target_opt {
        Some(target_pc) => {
            if preemptive && target_pc <= pc {
                actor.reds = actor.reds.saturating_sub(1);
                if actor.reds == 0 {
                    actor.pc = target_pc;
                    return ctx.set_exit_outcome(TurnOutcome::YIELD);
                }
            }
            sentinel_jump_local(target_pc)
        }
        None => ctx.set_exit_outcome(TurnOutcome::fault(FAULT_BAD_JUMP_TABLE)),
    }
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_raise_clause(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    packed_op_and_pc: u64,
    insn_raw: u64,
) -> u64 {
    let op_byte = (packed_op_and_pc & 0xFF) as u8;
    let pc = (packed_op_and_pc >> 32) as usize;
    let insn = Insn(insn_raw);
    let entry_mod_id = ctx.active_mod_id;
    let unwind_res = with_synced_env(actor, ctx, |env, _| {
        let reds = *env.reductions_left;
        let reason = match op_byte {
            x if x == Opcode::BFuncInfo as u8 => {
                return raise_func_info_clause(env, pc, reds);
            }
            x if x == Opcode::BIfEnd as u8 => RawWord::atom(ATOM_IF_CLAUSE),
            x if x == Opcode::BBadmatch as u8
                || x == Opcode::BCaseEnd as u8
                || x == Opcode::BBadrecord as u8
                || x == Opcode::BTryCaseEnd as u8 =>
            {
                let tag = if op_byte == Opcode::BBadmatch as u8 {
                    ATOM_BADMATCH
                } else if op_byte == Opcode::BCaseEnd as u8 {
                    ATOM_CASE_CLAUSE
                } else if op_byte == Opcode::BBadrecord as u8 {
                    ATOM_BADRECORD
                } else {
                    ATOM_TRY_CLAUSE
                };
                let val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                alloc_tuple_gc(env, &[RawWord::atom(tag), val])
            }
            x if x == Opcode::BFconv as u8
                || x == Opcode::BFload as u8
                || x == Opcode::BFdiv as u8 =>
            {
                RawWord::atom(ATOM_BADARITH)
            }
            x if x == Opcode::AddSmall as u8 || x == Opcode::SubSmall as u8 => {
                return Err(TurnOutcome::fault(FAULT_BAD_ARITH));
            }
            _ => RawWord::atom(ATOM_BADARG),
        };
        raise_beam_error(env, pc, reds, ATOM_ERROR, reason)
    });
    finish_unwind_result(actor, ctx, entry_mod_id, unwind_res)
}

#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_exec_complex(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    current_pc: u64,
    insn_raw: u64,
) -> u64 {
    let pc = current_pc as usize;
    let insn = Insn(insn_raw);
    let entry_mod_id = ctx.active_mod_id;

    let step = with_synced_env(actor, ctx, |env, kctx| -> Result<usize, TurnOutcome> {
        let mut reds = *env.reductions_left;
        match insn.op_byte() {
            x if x == Opcode::BPutTuple as u8 => {
                let dst = insn.reg_a16();
                let Some(desc) = env.module.tuple_builds.get(insn.imm_u32() as usize) else {
                    return Err(TurnOutcome::fault(FAULT_BAD_INSN));
                };
                let mut elems = Vec::with_capacity(desc.elems.len());
                for &op in &*desc.elems {
                    elems.push(read_op16(env.regs, env.saved_words, env.module, op));
                }
                let tup = alloc_tuple_gc(env, &elems);
                if dreamvm_core_exec::interp::has_isolate_quota_refusal(env) {
                    return dreamvm_core_exec::interp::handle_isolate_quota_refusal(env, pc, reds);
                }
                write_reg16(env.regs, env.saved_words, dst, tup);
                Ok(pc + 1)
            }
            x if x == Opcode::BUpdateRecord as u8 => {
                let dst = insn.reg_a16();
                let Some(desc) = env.module.update_records.get(insn.imm_u32() as usize) else {
                    return Err(TurnOutcome::fault(FAULT_BAD_INSN));
                };
                let src = read_op16(env.regs, env.saved_words, env.module, desc.src);
                let orig_elems = env
                    .heap
                    .with_turn_read(src, |read, _| {
                        let s = read.space_slice(src.0);
                        let idx = src.ptr_index();
                        let hdr = s.get(idx)?.0;
                        if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                            return None;
                        }
                        let arity = RawWord::header_payload(hdr);
                        Some(s.get(idx + 1..idx + 1 + arity)?.to_vec())
                    })
                    .flatten();
                let Some(mut elems) = orig_elems else {
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG));
                };
                if !dreamvm_core_exec::interp::apply_record_updates(env, desc, &mut elems) {
                    *env.pc = pc as u32;
                    return Err(TurnOutcome::fault(FAULT_BAD_TUPLE_ELEM));
                }
                let updated = alloc_tuple_gc(env, &elems);
                if dreamvm_core_exec::interp::has_isolate_quota_refusal(env) {
                    return dreamvm_core_exec::interp::handle_isolate_quota_refusal(env, pc, reds);
                }
                write_reg16(env.regs, env.saved_words, dst, updated);
                Ok(pc + 1)
            }
            x if x == Opcode::BMakeFun3 as u8 => {
                if !exec_make_fun3(env, insn.reg_a16(), insn.imm_u32() as usize) {
                    return Err(TurnOutcome::fault(FAULT_BAD_INSN));
                }
                if dreamvm_core_exec::interp::has_isolate_quota_refusal(env) {
                    return dreamvm_core_exec::interp::handle_isolate_quota_refusal(env, pc, reds);
                }
                Ok(pc + 1)
            }
            x if x == Opcode::BCallFun as u8 => {
                let call_arity = insn.flags_u8();
                let fun_w = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let tail_dealloc = tail_dealloc_after_call_fun(env.module, pc);
                let r = exec_call_fun_tail_aware(
                    env,
                    pc,
                    &mut reds,
                    call_arity,
                    fun_w,
                    tail_dealloc,
                    kctx,
                )?;
                *env.reductions_left = reds;
                Ok(r.unwrap_or(pc + 1))
            }
            x if x == Opcode::BApply as u8 => {
                let arity = insn.flags_u8() as usize;
                let is_tail = insn.a16() != 0;
                let mod_w = env.regs.get(arity).copied().unwrap_or(RawWord::nil());
                let fun_w = env.regs.get(arity + 1).copied().unwrap_or(RawWord::nil());
                let (Some(m_atom), Some(f_atom)) = (mod_w.as_atom(), fun_w.as_atom()) else {
                    return dreamvm_core_exec::beam_ops::raise_apply_opcode_badarg(
                        env, pc, reds, arity,
                    );
                };
                let r = dispatch_mfa_dynamic_with_kernel(
                    env,
                    pc,
                    &mut reds,
                    m_atom,
                    f_atom,
                    arity as u8,
                    is_tail,
                    kctx,
                )?;
                *env.reductions_left = reds;
                Ok(r.unwrap_or(pc + 1))
            }
            x if x == Opcode::BPutMapAssoc as u8 || x == Opcode::BPutMapExact as u8 => {
                let is_exact = x == Opcode::BPutMapExact as u8;
                exec_put_map(
                    env,
                    pc,
                    reds,
                    is_exact,
                    insn.reg_a16(),
                    insn.imm_u32() as usize,
                )
            }
            x if x == Opcode::MapGetAtomIc as u8 => {
                let map = env.regs[insn.b()];
                let mut scratch_ic = 0u32;
                let ic = env
                    .ic_table
                    .get_mut(insn.c_u8() as usize)
                    .unwrap_or(&mut scratch_ic);
                let found = env
                    .heap
                    .with_turn_read(map, |read, root| {
                        dreamvm_core_heap::flatmap::map_get_atom(read, root, insn.imm_u32(), ic)
                            .map(|val| val.raw())
                    })
                    .flatten();
                let Some(val) = found else {
                    return Err(TurnOutcome::fault(FAULT_BAD_MAP_GET));
                };
                env.regs[insn.a()] = val;
                Ok(pc + 1)
            }
            x if x == Opcode::BGetMapElements as u8 => {
                let Some(desc) = env.module.map_ops.get(insn.imm_u32() as usize) else {
                    return Err(TurnOutcome::fault(FAULT_BAD_INSN));
                };
                match exec_get_map_elements(env, insn.op_a16(), desc) {
                    Some(usize::MAX) => Ok(pc + 1),
                    Some(fail_pc) => Ok(fail_pc),
                    None => Err(TurnOutcome::fault(FAULT_BAD_MAP_GET)),
                }
            }
            x if x == Opcode::BCatch as u8 || x == Opcode::BTry as u8 => {
                let kind = if x == Opcode::BCatch as u8 {
                    CatchKind::LegacyCatch
                } else {
                    CatchKind::StructuredTry
                };
                let y_idx = insn.a16();
                let handler_pc = insn.imm_u32();
                write_reg16(
                    env.regs,
                    env.saved_words,
                    Reg16::y(y_idx),
                    RawWord::CATCH_VAL,
                );
                env.catch_frames.push(CatchFrame {
                    kind,
                    mod_id: *env.active_mod_id,
                    handler_pc,
                    call_depth: env.call_frames.len() as u32,
                    y_stack_depth: env.saved_words.len() as u32,
                });
                Ok(pc + 1)
            }
            x if x == Opcode::BCatchEnd as u8 => {
                exec_catch_end(env, insn.a16());
                Ok(pc + 1)
            }
            x if x == Opcode::BTryEnd as u8 => {
                let _ = env.catch_frames.pop();
                write_reg16(
                    env.regs,
                    env.saved_words,
                    Reg16::y(insn.a16()),
                    RawWord::nil(),
                );
                Ok(pc + 1)
            }
            x if x == Opcode::BTryCase as u8 => {
                let _ = env.catch_frames.pop();
                write_reg16(
                    env.regs,
                    env.saved_words,
                    Reg16::y(insn.a16()),
                    RawWord::nil(),
                );
                env.regs[0] = env.regs[3];
                Ok(pc + 1)
            }
            x if x == Opcode::BRaise as u8 => {
                let trace = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                let reason = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let class_atom = extract_trace_class(env.heap, trace)
                    .or_else(|| {
                        env.regs[0]
                            .as_atom()
                            .filter(|&a| matches!(a, ATOM_ERROR | ATOM_THROW | ATOM_EXIT))
                    })
                    .unwrap_or(ATOM_ERROR);
                raise_or_unwind(env, pc, reds, class_atom, reason, Some(trace))
            }
            x if x == Opcode::BRawRaise as u8 => {
                let class_w = env.regs[0];
                let reason = env.regs[1];
                let stack = env.regs[2];
                let valid_class = class_w
                    .as_atom()
                    .filter(|&a| matches!(a, ATOM_ERROR | ATOM_THROW | ATOM_EXIT));
                if let Some(class_atom) = valid_class
                    && (extract_trace_class(env.heap, stack).is_some()
                        || eval_type_test(env.heap, TypeTestKind::List, stack))
                {
                    raise_or_unwind(env, pc, reds, class_atom, reason, Some(stack))
                } else {
                    env.regs[0] = RawWord::atom(ATOM_BADARG);
                    Ok(pc + 1)
                }
            }
            x if x == Opcode::BBuildStacktrace as u8 => {
                env.regs[0] = build_stacktrace(env, env.regs[0]);
                Ok(pc + 1)
            }
            x if x == Opcode::BFconv as u8 => {
                let dst_fr = (insn.a16() as usize) & (NUM_F_REGS - 1);
                let src = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let Some(f) = read_num_as_f64(env.heap, src) else {
                    return raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARITH),
                    );
                };
                env.fregs[dst_fr] = f;
                Ok(pc + 1)
            }
            x if x == Opcode::BFload as u8 => {
                let dst_fr = (insn.a16() as usize) & (NUM_F_REGS - 1);
                let src = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
                let Some(f) = read_exact_f64(env.heap, src) else {
                    return raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARITH),
                    );
                };
                env.fregs[dst_fr] = f;
                Ok(pc + 1)
            }
            x if x == Opcode::BFstore as u8 => {
                let src_fr = (insn.b16() as usize) & (NUM_F_REGS - 1);
                let val = env.fregs[src_fr];
                let boxed = alloc_float_gc(env, val);
                if dreamvm_core_exec::interp::has_isolate_quota_refusal(env) {
                    return dreamvm_core_exec::interp::handle_isolate_quota_refusal(env, pc, reds);
                }
                write_reg16(env.regs, env.saved_words, insn.reg_a16(), boxed);
                Ok(pc + 1)
            }
            x if x == Opcode::BFdiv as u8 => {
                let dst = (insn.a16() as usize) & (NUM_F_REGS - 1);
                let lhs = env.fregs[(insn.b16() as usize) & (NUM_F_REGS - 1)];
                let rhs = env.fregs[(insn.c16() as usize) & (NUM_F_REGS - 1)];
                if rhs == 0.0 {
                    return raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARITH),
                    );
                }
                let q = lhs / rhs;
                if !q.is_finite() {
                    return raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARITH),
                    );
                }
                env.fregs[dst] = q;
                Ok(pc + 1)
            }
            x if x == Opcode::CallLocal as u8 => {
                let ret_dst = insn.a() as u8;
                let save_count = insn.b_u8() as usize;
                let base = env.saved_words.len() as u32;
                env.saved_words.extend_from_slice(&env.regs[..save_count]);
                env.call_frames.push(CallFrame {
                    caller_mod_id: *env.active_mod_id,
                    ret_pc: (pc + 1) as u32,
                    ret_dst,
                    saved_count: save_count as u8,
                    saved_base: base,
                });
                *env.reductions_left = reds.saturating_sub(1);
                Ok(insn.imm_u32() as usize)
            }
            x if x == Opcode::BBeamSend as u8 => {
                let recording = env
                    .cold_suspended
                    .as_ref()
                    .is_some_and(|cold| cold.save_calls > 0);
                let dst_pid = env.regs[0];
                let msg = env.regs[1];
                if let Some(cs) = env.code_server
                    && !cs.is_sandbox_trusted()
                {
                    let send = env.atoms.map_or(0, |a| a.intern("send"));
                    let send_blocked = !cs.sandbox_surface().allows_send()
                        || env.atoms.is_some_and(|a| {
                            !dreamvm_core_exec::beam_ops::sandbox_allows_mfa(
                                Some(cs),
                                a,
                                dreamvm_core_word::ATOM_ERLANG,
                                send,
                                2,
                            )
                        });
                    if send_blocked {
                        if let Some(atoms) = env.atoms {
                            dreamvm_core_exec::beam_ops::notify_sandbox_mfa_denied(
                                atoms,
                                dreamvm_core_word::ATOM_ERLANG,
                                send,
                                2,
                            );
                        }
                        return dreamvm_core_exec::beam_ops::raise_bif_error_frames(
                            env,
                            pc,
                            reds,
                            RawWord::atom(dreamvm_core_word::ATOM_UNDEF),
                            (dreamvm_core_word::ATOM_ERLANG, send),
                            &[dst_pid, msg],
                            None,
                            None,
                            false,
                        );
                    }
                }
                match emit_beam_send(env, kctx, dst_pid, msg) {
                    Ok(copy_reductions) => {
                        env.regs[0] = msg;
                        if recording {
                            dreamvm_core_exec::beam_ops::save_call(
                                env,
                                dreamvm_core_actor::SavedCall::Send,
                            );
                        }
                        *env.reductions_left =
                            reds.saturating_sub(copy_reductions).saturating_sub(1);
                        Ok(pc + 1)
                    }
                    Err(ERR_PORT_BUSY_PARK) => Err(park_on_busy_port(env, pc, reds)),
                    Err(atom_err) => {
                        if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                            *env.pc = pc as u32;
                            *env.reductions_left = 0;
                            Err(TurnOutcome::YIELD)
                        } else {
                            raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(atom_err))
                        }
                    }
                }
            }
            x if x == Opcode::BLoopRec as u8 => {
                let mut peeked = env.mailbox.peek_at_cursor(*env.msg_head, env.save_cursor);
                let unreceived = peeked.is_none()
                    && dreamvm_core_exec::beam_ops::has_unreceived_signals(
                        kctx.as_deref(),
                        env.self_pid,
                    );
                if peeked.is_none()
                    && let Some(kc) = kctx
                {
                    if let Some(reason) = flush_self_turn_signals(env, kc, true) {
                        kc.terminate_self = Some(reason);
                        *env.pc = pc as u32;
                        *env.reductions_left = reds;
                        return Err(TurnOutcome::fault(
                            dreamvm_core_code::FAULT_UNCAUGHT_EXCEPTION,
                        ));
                    }
                    peeked = env.mailbox.peek_at_cursor(*env.msg_head, env.save_cursor);
                }
                if peeked.is_none() && unreceived {
                    *env.pc = pc as u32;
                    *env.reductions_left = reds;
                    return Err(TurnOutcome::YIELD);
                }
                if let Some(msg) = peeked {
                    write_reg16(env.regs, env.saved_words, insn.reg_a16(), msg);
                    Ok(pc + 1)
                } else {
                    Ok(insn.imm_u32() as usize)
                }
            }
            x if x == Opcode::BLoopRecEnd as u8 => {
                *env.save_cursor = env.save_cursor.saturating_add(1);
                *env.reductions_left = reds.saturating_sub(1);
                Ok(insn.imm_u32() as usize)
            }
            x if x == Opcode::BRemoveMessage as u8 => {
                dreamvm_core_exec::trace_ops::exec_remove_message_traced(env, kctx, &mut reds);
                *env.reductions_left = reds;
                Ok(pc + 1)
            }
            x if x == Opcode::BWait as u8 => {
                *env.pc = insn.imm_u32();
                Err(TurnOutcome::WAITING_RECV)
            }
            x if x == Opcode::BWaitTimeout as u8 => {
                if insn.imm_u32() != pc as u32
                    && env
                        .mailbox
                        .peek_at_cursor(*env.msg_head, env.save_cursor)
                        .is_some()
                {
                    return Ok(insn.imm_u32() as usize);
                }
                let t_val = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
                if t_val == RawWord::atom(ATOM_INFINITY) {
                    *env.pc = insn.imm_u32();
                    return Err(TurnOutcome::WAITING_RECV);
                }
                let tv_err = env.atoms.map_or(ATOM_BADARG, |a| a.intern("timeout_value"));
                let Some(ms) = t_val
                    .as_small()
                    .filter(|&n| (0..=u32::MAX as i64).contains(&n))
                else {
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(tv_err));
                };
                if ms == 0 {
                    Ok(pc + 1)
                } else {
                    *env.pc = pc as u32;
                    let tok = env.timer_wheel.schedule(ms as u64, env.self_pid.0);
                    Err(TurnOutcome::waiting_timer(tok.0))
                }
            }
            x if x == Opcode::BTimeout as u8 => {
                *env.save_cursor = 0;
                dreamvm_core_exec::beam_ops::save_call(env, dreamvm_core_actor::SavedCall::Timeout);
                Ok(pc + 1)
            }
            x if x == Opcode::BNop as u8 => {
                if insn.flags_u8() == 1 {
                    let mut r_left = reds;
                    let res = dreamvm_core_exec::beam_ops::eval_nif_start_with_kernel(
                        env,
                        pc,
                        &mut r_left,
                        insn.a16() as usize,
                        insn.imm_u32() as usize,
                        kctx,
                    );
                    *env.reductions_left = r_left;
                    res.map(|opt| opt.unwrap_or(pc + 1))
                } else {
                    Ok(pc + 1)
                }
            }
            x if x == Opcode::TrapYield as u8 => {
                *env.pc = (pc + 1) as u32;
                Err(TurnOutcome::TRAP)
            }
            // --- Synthetic & OTP 29 `.beam` Bit-Syntax Slow/Fallback Paths ---
            x if x == Opcode::BsStartMatch as u8 => {
                let dst = insn.a();
                let src_raw = env.regs[insn.b()];
                match env.heap.with_heap_mut(|h| bs_start_match_raw(h, src_raw)) {
                    Some((Ok(mc), ov)) => {
                        env.regs[dst] = mc;
                        if ov.is_some() {
                            gc_turn_roots(env, ov.as_ref(), 8);
                        }
                        Ok(pc + 1)
                    }
                    _ => Err(TurnOutcome::fault(FAULT_BAD_BS_MATCH)),
                }
            }
            x if x == Opcode::BsGetU8 as u8
                || x == Opcode::BsGetU16Be as u8
                || x == Opcode::BsGetU32Be as u8 =>
            {
                let dst = insn.a();
                let mctx = env.regs[insn.b()];
                let r = env.heap.with_heap_mut(|h| {
                    if x == Opcode::BsGetU8 as u8 {
                        bs_get_u8_raw(h, mctx)
                    } else if x == Opcode::BsGetU16Be as u8 {
                        bs_get_u16_be_raw(h, mctx)
                    } else {
                        bs_get_u32_be_raw(h, mctx)
                    }
                });
                match r {
                    Some((Ok(val), _)) => {
                        env.regs[dst] = val;
                        Ok(pc + 1)
                    }
                    _ => Err(TurnOutcome::fault(FAULT_BAD_BS_MATCH)),
                }
            }
            x if x == Opcode::BsGetBinaryReg as u8 => {
                let dst = insn.a();
                let mctx = env.regs[insn.b()];
                let Some(len_i64) = env.regs[insn.c()].as_small().filter(|&n| n >= 0) else {
                    return Err(TurnOutcome::fault(FAULT_BAD_BS_MATCH));
                };
                match env
                    .heap
                    .with_heap_mut(|h| bs_get_binary_bytes_raw(h, mctx, len_i64 as usize))
                {
                    Some((Ok(sub), ov)) => {
                        env.regs[dst] = sub;
                        if ov.is_some() {
                            gc_turn_roots(env, ov.as_ref(), 8);
                        }
                        Ok(pc + 1)
                    }
                    Some((Err(dreamvm_core_heap::HeapErr::SystemLimit), _)) => {
                        let reds = *env.reductions_left;
                        dreamvm_core_exec::interp::handle_isolate_quota_refusal(env, pc, reds)
                    }
                    _ => Err(TurnOutcome::fault(FAULT_BAD_BS_MATCH)),
                }
            }
            x if x == Opcode::BsJumpIfTailZero as u8 => {
                let mctx = env.regs[insn.a()];
                match env.heap.with_heap_mut(|h| bs_test_tail_raw(h, mctx, 0)) {
                    Some((Some(true), _)) => Ok(insn.imm_u32() as usize),
                    Some((Some(false), _)) => Ok(pc + 1),
                    _ => Err(TurnOutcome::fault(FAULT_BAD_BS_MATCH)),
                }
            }
            x if x == Opcode::BBsStartMatch4 as u8 => {
                exec_beam_bs_start_match(env, pc, insn.reg_a16(), insn.op_b16(), insn.target_pc24())
            }
            x if x == Opcode::BBsGetPos as u8 => {
                if exec_beam_bs_get_pos(env, insn.reg_a16(), insn.op_b16()) {
                    Ok(pc + 1)
                } else {
                    Err(TurnOutcome::fault(FAULT_BAD_BS_MATCH))
                }
            }
            x if x == Opcode::BBsSetPos as u8 => {
                if exec_beam_bs_set_pos(env, insn.op_b16(), insn.op_c16()) {
                    Ok(pc + 1)
                } else {
                    Err(TurnOutcome::fault(FAULT_BAD_BS_MATCH))
                }
            }
            x if x == Opcode::BBsGetU8 as u8
                || x == Opcode::BBsGetU16Be as u8
                || x == Opcode::BBsGetU32Be as u8 =>
            {
                let width = if x == Opcode::BBsGetU8 as u8 {
                    8
                } else if x == Opcode::BBsGetU16Be as u8 {
                    16
                } else {
                    32
                };
                Ok(exec_beam_bs_get_fast_int(
                    env,
                    pc,
                    insn.reg_a16(),
                    insn.op_b16(),
                    width,
                    insn.target_pc24(),
                ))
            }
            x if x == Opcode::BBsTestTail as u8 => {
                exec_beam_bs_test_tail(env, pc, insn.imm_u32() as usize)
            }
            x if x == Opcode::BBsGetBinary as u8 => {
                exec_beam_bs_get_binary(env, pc, reds, insn.imm_u32() as usize)
            }
            x if x == Opcode::BBsGeneral as u8 => {
                exec_beam_bs_general(env, pc, reds, insn.imm_u32() as usize)
            }
            x if x == Opcode::BBsCreateBin as u8 => {
                let next = exec_beam_bs_create_bin(env, pc, &mut reds, insn.imm_u32() as usize);
                *env.reductions_left = reds;
                next
            }
            x if x == Opcode::BBsInitWritable as u8 => exec_beam_bs_init_writable(env, pc),
            x if x == Opcode::BRecvMarker as u8 => {
                exec_recv_marker(env, insn);
                Ok(pc + 1)
            }
            x if x == Opcode::BNativeRecord as u8 => {
                exec_native_record(env, pc, reds, insn.imm_u32() as usize)
            }
            x if x == Opcode::BUnimplemented as u8 => {
                Err(TurnOutcome::fault(FAULT_UNIMPLEMENTED_BEAM_OP))
            }
            _ => Err(TurnOutcome::fault(FAULT_BAD_INSN)),
        }
    });

    match step {
        Ok(next_pc) => {
            if actor.reds == 0
                || (actor.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) != 0
                || ctx
                    .rust_env
                    .code_server
                    .is_some_and(|cs| cs.has_every_process_breakpoints())
            {
                actor.pc = next_pc as u32;
                ctx.set_exit_outcome(TurnOutcome::YIELD)
            } else if ctx.active_mod_id != entry_mod_id || ctx.call_depth < ctx.native_floor_depth {
                actor.pc = next_pc as u32;
                ctx.set_exit(RAW_KIND_MODULE_SWITCH, next_pc as u64)
            } else if next_pc == pc + 1 {
                0
            } else {
                sentinel_jump_local(next_pc as u32)
            }
        }
        Err(out) => ctx.set_exit_outcome(out),
    }
}

/// Populates `ctx.cached_refc_bin_id` / `cached_refc_ptr` / `cached_refc_len` on the first
/// `RefcBin` packet read in a turn (`1` callout on Frame 1 -> `0` callouts on Frames `2..N`!).
#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_cache_refc_bin(
    _actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    bin_id: u64,
    total_len: u64,
) -> u64 {
    if let Some(slice) = ctx
        .rust_env
        .exec
        .heap
        .bins
        .get_slice(bin_id as u32, total_len as usize)
    {
        ctx.cached_refc_bin_id = bin_id;
        ctx.cached_refc_ptr = slice.as_ptr();
        ctx.cached_refc_len = total_len as usize;
        slice.as_ptr() as usize as u64
    } else {
        0
    }
}

/// Fast-path single-key `BPutMapExact` (`%{map | k := v}`) for `FlatMap`s with immediate keys:
/// avoids `with_synced_env`, `Vec` allocation, and key sorting. Returns the updated `RawWord`
/// on hit, or `RawWord::NON_VALUE.0` so the JIT falls back cleanly to `rt_exec_complex` on
/// HAMT, GC, compound keys, or `badmap`/`badkey` errors.
#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_put_map_exact_1(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    desc_idx: u64,
    _unused: u64,
) -> u64 {
    let entry_mod_id = ctx.active_mod_id;
    if entry_mod_id != ctx.rust_env.active_mod_id {
        ctx.rust_env.active_mod_id = entry_mod_id;
        if let Some(cs) = ctx.rust_env.code_server
            && let Some(m) = cs.get_by_id(entry_mod_id)
        {
            ctx.rust_env.module = m;
        }
    }
    if ctx
        .rust_env
        .exec
        .cold_suspended
        .as_ref()
        .is_some_and(|c| c.max_heap.size > 0)
        || ctx.rust_env.exec.heap.needs_gc
    {
        return RawWord::NON_VALUE.0;
    }
    let Some(desc) = ctx.rust_env.module.map_ops.get(desc_idx as usize) else {
        return RawWord::NON_VALUE.0;
    };
    if desc.entries.len() != 1 {
        return RawWord::NON_VALUE.0;
    }
    let (k_op, v_u16, ic_idx) = desc.entries[0];
    let src_map = read_op16_from_jit(actor, ctx, desc.src);
    let key_w = read_op16_from_jit(actor, ctx, k_op);
    let val_w = read_op16_from_jit(actor, ctx, dreamvm_core_code::Op16(v_u16));
    if (src_map.0 & dreamvm_core_word::TAG_MASK) != dreamvm_core_word::TAG_BOXED
        || key_w.is_direct_ptr()
    {
        return RawWord::NON_VALUE.0;
    }

    let heap = &mut ctx.rust_env.exec.heap;
    heap.young_top = actor.young_top as usize;

    // Locate `FlatMap` header, keys tuple, and matching key position (probing `ic_table` first).
    let found = {
        let Some(map_slice) = (match src_map.ptr_space() {
            dreamvm_core_word::SPACE_YOUNG => Some(&heap.young[..heap.young_top]),
            dreamvm_core_word::SPACE_OLD => Some(&heap.old[..heap.old_top]),
            dreamvm_core_word::SPACE_LITERAL => Some(&heap.lit[..]),
            _ => None,
        }) else {
            return RawWord::NON_VALUE.0;
        };
        let idx = src_map.ptr_index();
        let Some(&hdr_w) = map_slice.get(idx) else {
            return RawWord::NON_VALUE.0;
        };
        if (hdr_w.0 & HDR_SUBTAG_MASK) != dreamvm_core_word::HDR_FLATMAP {
            return RawWord::NON_VALUE.0;
        }
        let arity = RawWord::header_payload(hdr_w.0);
        if idx + 2 + arity > map_slice.len() {
            return RawWord::NON_VALUE.0;
        }
        let kt_word = map_slice[idx + 1];
        let Some(kt_slice) = (match kt_word.ptr_space() {
            dreamvm_core_word::SPACE_YOUNG => Some(&heap.young[..heap.young_top]),
            dreamvm_core_word::SPACE_OLD => Some(&heap.old[..heap.old_top]),
            dreamvm_core_word::SPACE_LITERAL => Some(&heap.lit[..]),
            _ => None,
        }) else {
            return RawWord::NON_VALUE.0;
        };
        let kt_idx = kt_word.ptr_index();
        let Some(keys) = kt_slice.get(kt_idx + 1..kt_idx + 1 + arity) else {
            return RawWord::NON_VALUE.0;
        };

        // Try cached slot hint first; otherwise scan the small FlatMap keys slice (<= 32 entries).
        let mut pos_opt = None;
        if let ExecutionHome::Beam(beam) = &ctx.rust_env.exec.home
            && let Some(&ic_val) = beam.ic_table.get(ic_idx as usize)
            && ic_val != 0
        {
            let hint = (ic_val & 0x1F) as usize;
            if keys.get(hint).copied() == Some(key_w) {
                pos_opt = Some(hint);
            }
        }
        if pos_opt.is_none() {
            pos_opt = keys.iter().position(|&k| k == key_w);
        }
        pos_opt.map(|pos| (hdr_w, kt_word, arity, pos))
    };

    let Some((hdr_w, kt_word, arity, pos)) = found else {
        return RawWord::NON_VALUE.0;
    };
    let need = 2 + arity;
    let top = heap.young_top;
    let alloc_lim = heap.young_alloc_limit();
    if top + need > alloc_lim || top + need > heap.young.len() {
        return RawWord::NON_VALUE.0;
    }

    // Copy `[hdr, kt, vals..]` directly onto `heap.young[top..top + need]` with zero heap `Vec`!
    let src_idx = src_map.ptr_index();
    match src_map.ptr_space() {
        dreamvm_core_word::SPACE_YOUNG => {
            heap.young.copy_within(src_idx..src_idx + need, top);
        }
        dreamvm_core_word::SPACE_OLD => {
            heap.young[top..top + need].copy_from_slice(&heap.old[src_idx..src_idx + need]);
        }
        dreamvm_core_word::SPACE_LITERAL => {
            heap.young[top..top + need].copy_from_slice(&heap.lit[src_idx..src_idx + need]);
        }
        _ => return RawWord::NON_VALUE.0,
    }
    heap.young[top] = hdr_w;
    heap.young[top + 1] = kt_word;
    heap.young[top + 2 + pos] = val_w;
    heap.young_top = top + need;
    actor.young_top = heap.young_top as u32;
    ctx.refresh_space_ptrs();

    RawWord::direct(
        dreamvm_core_word::TAG_BOXED,
        dreamvm_core_word::SPACE_YOUNG,
        top,
    )
    .0
}

/// Fast single-key map lookup (`rt_map_get`) for multi-key `BGetMapElements` without entering
/// `rt_exec_complex` / `with_synced_env`. Returns the found `RawWord`, or `NON_VALUE_RAW` on miss
/// or non-map input.
#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_map_get(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    map_raw: u64,
    key_raw: u64,
) -> u64 {
    let atoms = ctx.rust_env.atoms;
    let heap = &mut ctx.rust_env.exec.heap;
    heap.young_top = actor.young_top as usize;
    let map_w = RawWord(map_raw);
    let key_w = RawWord(key_raw);
    match heap.with_turn_read(map_w, |read, _| {
        dreamvm_core_heap::term_cmp::map_get_general(read, atoms, map_w, key_w, None)
    }) {
        Some(Ok(Some(val))) => val.0,
        _ => RawWord::NON_VALUE.0,
    }
}

/// Register-only (`no-sret`, `0` `BifCtx` setup) scalar helper for `erlang:phash2/1` and
/// `erlang:phash2/2`. `range_raw == NON_VALUE_RAW` selects `phash2/1` (`1 << 27`); otherwise
/// `range_raw` must be a `TAG_SMALL` in `1..=(1 << 32)`. Returns `NON_VALUE_RAW` on `badarg`
/// so the caller branches to `fail_pc` or invokes the slow error path.
#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_phash2_fast(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    term_raw: u64,
    range_raw: u64,
) -> u64 {
    let range_u64 = if range_raw == RawWord::NON_VALUE.0 {
        1_u64 << 27
    } else {
        let Some(r) = RawWord(range_raw).as_small() else {
            return RawWord::NON_VALUE.0;
        };
        if !(1..=(1_i64 << 32)).contains(&r) {
            return RawWord::NON_VALUE.0;
        }
        r as u64
    };

    let heap = &mut ctx.rust_env.exec.heap;
    heap.young_top = actor.young_top as usize;
    let term_w = RawWord(term_raw);
    let Some(atoms) = ctx.rust_env.atoms else {
        return RawWord::NON_VALUE.0;
    };
    let Some(Ok((outcome, fast_bin_bytes))) = heap.with_turn_read(term_w, |read, _| {
        dreamvm_core_heap::portable_hash::make_hash2_turn_read(read, atoms, term_w)
    }) else {
        return RawWord::NON_VALUE.0;
    };

    let extra = (outcome.nodes >> 6).saturating_add(fast_bin_bytes >> 10);
    if extra > 0 {
        actor.reds = actor.reds.saturating_sub(extra);
    }
    let h = (outcome.hash as u64) % range_u64;
    RawWord::small(h as i64).0
}

/// Lightweight `BRecvMarker` helper (`reserve` / `bind` / `use` / `clear`) executing directly
/// on `(actor, ctx)` without `with_synced_env`, `sync_native_depths_into_exec`, or heap GC.
#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_recv_marker(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    kind_and_slot: u64,
    ref_word: u64,
) -> u64 {
    match kind_and_slot & 0xFF {
        0 => {
            let slot = ctx.rust_env.exec.mailbox.reserve_marker();
            RawWord::small(slot as i64).0
        }
        1 => {
            ctx.rust_env.exec.heap.young_top = actor.young_top as usize;
            if let Some(ref_parts) =
                read_local_ref_parts(&ctx.rust_env.exec.heap, RawWord(ref_word))
            {
                ctx.rust_env
                    .exec
                    .mailbox
                    .bind_marker(((kind_and_slot >> 8) & 3) as usize, ref_parts);
            }
            0
        }
        2 => {
            ctx.rust_env.exec.heap.young_top = actor.young_top as usize;
            if let Some(ref_parts) =
                read_local_ref_parts(&ctx.rust_env.exec.heap, RawWord(ref_word))
            {
                ctx.rust_env.exec.mailbox.use_marker_by_ref(
                    ref_parts,
                    actor.msg_head,
                    &mut actor.save_cursor,
                );
            }
            0
        }
        _ => {
            ctx.rust_env.exec.heap.young_top = actor.young_top as usize;
            if let Some(ref_parts) =
                read_local_ref_parts(&ctx.rust_env.exec.heap, RawWord(ref_word))
            {
                ctx.rust_env
                    .exec
                    .mailbox
                    .clear_marker_by_ref(ref_parts, &mut actor.msg_head);
            }
            0
        }
    }
}

/// Lightweight `BLoopRec` helper: peeks directly at `(msg_head, save_cursor)` without
/// `with_synced_env` on cursor hits and empty-mailbox misses without self-turn signals;
/// returns the peeked `RawWord`, `SENTINEL_GUARD_FAIL` to branch to `fail_pc`, or
/// `SENTINEL_EXIT_TURN` on yield / self-exit termination.
#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_loop_rec(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    current_pc: u64,
    _unused: u64,
) -> u64 {
    if let Some(msg) = ctx
        .rust_env
        .exec
        .mailbox
        .peek_at_cursor(actor.msg_head, &mut actor.save_cursor)
    {
        return msg.0;
    }

    let has_self = ctx
        .rust_env
        .kernel
        .as_ref()
        .is_some_and(|k| has_self_turn_events(actor.pid, k.events));
    if !has_self {
        let has_pending = ctx
            .rust_env
            .kernel
            .as_ref()
            .and_then(|k| k.dir.slot_for_pid(actor.pid))
            .is_some_and(|slot| slot.has_pending_signals());
        if has_pending {
            actor.pc = current_pc as u32;
            return ctx.set_exit_outcome(TurnOutcome::YIELD);
        }
        return SENTINEL_GUARD_FAIL;
    }

    let pc = current_pc as usize;
    let step = with_synced_env(
        actor,
        ctx,
        |env, mut kctx| -> Result<Option<RawWord>, TurnOutcome> {
            let reds = *env.reductions_left;
            let mut peeked = env.mailbox.peek_at_cursor(*env.msg_head, env.save_cursor);
            let unreceived = peeked.is_none()
                && dreamvm_core_exec::beam_ops::has_unreceived_signals(
                    kctx.as_deref(),
                    env.self_pid,
                );
            if peeked.is_none()
                && let Some(kc) = kctx.as_deref_mut()
            {
                if let Some(reason) = flush_self_turn_signals(env, kc, true) {
                    kc.terminate_self = Some(reason);
                    *env.pc = pc as u32;
                    *env.reductions_left = reds;
                    return Err(TurnOutcome::fault(
                        dreamvm_core_code::FAULT_UNCAUGHT_EXCEPTION,
                    ));
                }
                peeked = env.mailbox.peek_at_cursor(*env.msg_head, env.save_cursor);
            }
            if peeked.is_none()
                && (unreceived
                    || dreamvm_core_exec::beam_ops::has_unreceived_signals(
                        kctx.as_deref(),
                        env.self_pid,
                    ))
            {
                *env.pc = pc as u32;
                *env.reductions_left = reds;
                return Err(TurnOutcome::YIELD);
            }
            Ok(peeked)
        },
    );
    match step {
        Ok(Some(msg)) => msg.0,
        Ok(None) => SENTINEL_GUARD_FAIL,
        Err(out) => ctx.set_exit_outcome(out),
    }
}

/// Lightweight `BRemoveMessage` helper: unlinks the matched message at
/// `(msg_head, save_cursor)` and records `save_calls` without `with_synced_env`
/// whenever `seq_trace` is inactive.
#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_remove_message(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    _a: u64,
    _b: u64,
) -> u64 {
    let slow_path = ctx
        .rust_env
        .kernel
        .as_ref()
        .is_some_and(|k| k.dir.seq_tokens_used())
        || (actor.gates
            & (dreamvm_core_actor::gate_bits::SEQ_CAUSAL
                | dreamvm_core_actor::gate_bits::STATE_LINEAGE))
            != 0
        || ctx.rust_env.exec.mailbox.has_seq_tokens()
        || ctx.rust_env.exec.mailbox.has_causal_tokens()
        || ctx
            .rust_env
            .exec
            .cold_suspended
            .as_ref()
            .is_some_and(|c| c.seq_token.is_some() || c.causal_token.is_some());
    if !slow_path {
        let flight_active = (actor.gates & dreamvm_core_actor::gate_bits::FLIGHT_RING) != 0;
        let msg_word = if flight_active {
            let abs = (actor.msg_head as usize) + (actor.save_cursor as usize);
            ctx.rust_env
                .exec
                .mailbox
                .entries
                .get(abs)
                .copied()
                .unwrap_or(RawWord::nil())
        } else {
            RawWord::nil()
        };
        let _ = ctx
            .rust_env
            .exec
            .mailbox
            .remove_at_cursor_with_seq(&mut actor.msg_head, &mut actor.save_cursor);
        if flight_active && let Some(kc) = ctx.rust_env.kernel.as_mut() {
            let msg_fp32 = dreamvm_core_exec::provenance::fingerprint_word_32(
                &ctx.rust_env.exec.heap,
                msg_word,
            );
            kc.events
                .push(dreamvm_core_exec::KernelTurnEvent::MessageReceived { msg_fp32 });
        }
        if let Some(cold) = ctx.rust_env.exec.cold_suspended.as_mut()
            && cold.save_calls > 0
        {
            if cold.last_calls.len() >= usize::from(cold.save_calls) {
                cold.last_calls.pop_front();
            }
            cold.last_calls
                .push_back(dreamvm_core_actor::SavedCall::Receive);
        }
        return 0;
    }

    with_synced_env(actor, ctx, |env, kctx| {
        let mut reds = *env.reductions_left;
        dreamvm_core_exec::trace_ops::exec_remove_message_traced(env, kctx, &mut reds);
        *env.reductions_left = reds;
    });
    0
}

/// Fast direct slice-backed helper for canonical `BCallExt` list BIFs
/// (`erlang:'++'/2` and `lists:reverse/2`) when input lists exceed the 0/1-cell
/// inline Cranelift path. Falls back to `rt_call_ext` on improper lists, OOM/GC,
/// `is_tail`, or lists > 256 cells.
#[allow(improper_ctypes_definitions)]
pub extern "C" fn rt_fast_ext_bif(
    actor: &mut ActorHot,
    ctx: &mut JitTurnCtx<'_, '_>,
    packed_pc_and_flags: u64,
    ext_idx: u64,
) -> u64 {
    const FAST_BIF_CELL_CAP: usize = 256;

    let pc = (packed_pc_and_flags & 0xFFFF_FFFF) as usize;
    let is_tail = ((packed_pc_and_flags >> 32) & 1) != 0;
    let kind = ((packed_pc_and_flags >> 33) & 0xFF) as u8;

    if !is_tail && ctx.fast_bif_enabled != 0 && actor.gates == 0 {
        let top = actor.young_top as usize;
        let limit = actor.young_limit as usize;
        let x0 = actor.x[0];
        let x1 = actor.x[1];
        let mut heads = [RawWord::nil(); FAST_BIF_CELL_CAP];
        let mut count = 0usize;
        let mut cur = x0;
        let mut valid_short_proper = false;

        {
            let heap = &ctx.rust_env.exec.heap;
            let read_cons = |w: RawWord| -> Option<(RawWord, RawWord)> {
                if w.tag() != dreamvm_core_word::TAG_CONS {
                    return None;
                }
                let idx = w.ptr_index();
                let s: &[RawWord] = match w.ptr_space() {
                    dreamvm_core_word::SPACE_YOUNG => heap.young.get(..top)?,
                    dreamvm_core_word::SPACE_OLD => &heap.old,
                    dreamvm_core_word::SPACE_LITERAL => &heap.lit,
                    _ => return None,
                };
                let pair = s.get(idx..idx + 2)?;
                Some((pair[0], pair[1]))
            };

            while cur.tag() == dreamvm_core_word::TAG_CONS && count < FAST_BIF_CELL_CAP {
                let Some((h, t)) = read_cons(cur) else {
                    break;
                };
                heads[count] = h;
                count += 1;
                cur = t;
            }
            if cur.is_nil() {
                valid_short_proper = true;
            }
        }

        if valid_short_proper {
            dreamvm_core_exec::beam_ops::clear_bif_call_meta();
            if kind == 1 {
                // `erlang:'++'(X0, X1)`
                if count == 0 {
                    actor.x[0] = x1;
                    dreamvm_core_exec::beam_ops::charge_bif_call(
                        &mut actor.reds,
                        &mut ctx.rust_env.exec.cold_suspended,
                    );
                    if actor.reds == 0 {
                        actor.pc = (pc + 1) as u32;
                        return ctx.set_exit_outcome(TurnOutcome::YIELD);
                    }
                    return 0;
                }
                if x1.is_nil() {
                    // Proper list `X0 ++ []` returns `X0` directly without allocation.
                    actor.x[0] = x0;
                    dreamvm_core_exec::beam_ops::charge_bif_call(
                        &mut actor.reds,
                        &mut ctx.rust_env.exec.cold_suspended,
                    );
                    if actor.reds == 0 {
                        actor.pc = (pc + 1) as u32;
                        return ctx.set_exit_outcome(TurnOutcome::YIELD);
                    }
                    return 0;
                }
                let need = count * 2;
                if top + need <= limit
                    && let Some(dst) = ctx.rust_env.exec.heap.young.get_mut(top..top + need)
                {
                    let mut acc = x1;
                    for i in (0..count).rev() {
                        let cell_idx = top + i * 2;
                        dst[i * 2] = heads[i];
                        dst[i * 2 + 1] = acc;
                        acc = RawWord::direct(
                            dreamvm_core_word::TAG_CONS,
                            dreamvm_core_word::SPACE_YOUNG,
                            cell_idx,
                        );
                    }
                    let new_top = top + need;
                    ctx.rust_env.exec.heap.young_top = new_top;
                    actor.young_top = new_top as u32;
                    actor.x[0] = acc;
                    ctx.refresh_space_ptrs();
                    dreamvm_core_exec::beam_ops::charge_bif_call(
                        &mut actor.reds,
                        &mut ctx.rust_env.exec.cold_suspended,
                    );
                    if actor.reds == 0 {
                        actor.pc = (pc + 1) as u32;
                        return ctx.set_exit_outcome(TurnOutcome::YIELD);
                    }
                    return 0;
                }
            } else if kind == 2 {
                // `lists:reverse(X0, X1)`
                if count == 0 {
                    actor.x[0] = x1;
                    dreamvm_core_exec::beam_ops::charge_bif_call(
                        &mut actor.reds,
                        &mut ctx.rust_env.exec.cold_suspended,
                    );
                    if actor.reds == 0 {
                        actor.pc = (pc + 1) as u32;
                        return ctx.set_exit_outcome(TurnOutcome::YIELD);
                    }
                    return 0;
                }
                let need = count * 2;
                if top + need <= limit
                    && let Some(dst) = ctx.rust_env.exec.heap.young.get_mut(top..top + need)
                {
                    let mut acc = x1;
                    for (i, &h) in heads[..count].iter().enumerate() {
                        let cell_idx = top + i * 2;
                        dst[i * 2] = h;
                        dst[i * 2 + 1] = acc;
                        acc = RawWord::direct(
                            dreamvm_core_word::TAG_CONS,
                            dreamvm_core_word::SPACE_YOUNG,
                            cell_idx,
                        );
                    }
                    let new_top = top + need;
                    ctx.rust_env.exec.heap.young_top = new_top;
                    actor.young_top = new_top as u32;
                    actor.x[0] = acc;
                    ctx.refresh_space_ptrs();
                    let cost = 1u32.saturating_add((count >> 6) as u32);
                    for _ in 0..cost {
                        dreamvm_core_exec::beam_ops::charge_bif_call(
                            &mut actor.reds,
                            &mut ctx.rust_env.exec.cold_suspended,
                        );
                    }
                    if actor.reds == 0 {
                        actor.pc = (pc + 1) as u32;
                        return ctx.set_exit_outcome(TurnOutcome::YIELD);
                    }
                    return 0;
                }
            }
        }
    }

    let packed_ext = (ext_idx & 0xFFFF_FFFF) | (u64::from(is_tail) << 32);
    rt_call_ext(actor, ctx, packed_ext, pc as u64)
}

#[cfg(test)]
mod remove_message_flight_tests {
    use super::*;
    use dreamvm_core_actor::{Actor, LocalTimerWheel, PidSlotDirectory, XRegFile, gate_bits};
    use dreamvm_core_code::{CodeModule, CodeServer};
    use dreamvm_core_exec::KernelTurnEvent;
    use dreamvm_core_word::{AtomTable, RawWord};
    use std::sync::Arc;

    #[test]
    fn rt_remove_message_fast_path_emits_flight_event_when_flight_ring_gate_is_set() {
        let atoms = AtomTable::with_bootstrap();
        let cs = CodeServer::new();
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let module = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let pid = RawWord::local_pid(0, 0, 1);
        let mut actor = Actor::new_beam(pid, Arc::clone(&module), 0, 256);
        actor.hot.gates = gate_bits::FLIGHT_RING;
        let msg = RawWord::small(12_345);
        actor.exec.mailbox.push_back(msg);
        let expected_fp32 =
            dreamvm_core_exec::provenance::fingerprint_word_32(&actor.exec.heap, msg);

        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; dreamvm_core_code::NUM_F_REGS];
        let mut events = Vec::new();
        let mut terminate_self = None;
        let mut ctx = JitTurnCtx::new(JitRustEnv {
            exec: &mut actor.exec,
            module: &module,
            active_mod_id: 0,
            code_server: Some(&cs),
            atoms: Some(&atoms),
            timer_wheel: &mut wheel,
            outbox: &mut outbox,
            xregs: &mut xregs,
            fregs: &mut fregs,
            kernel: Some(JitKernelHooks {
                dir: &dir,
                events: &mut events,
                terminate_self: &mut terminate_self,
                default_young_cap: 256,
                default_old_cap: 0,
                turn_budget: 4000,
            }),
            callout_count: 0,
        });

        let rc = rt_remove_message(&mut actor.hot, &mut ctx, 0, 0);
        drop(ctx);
        assert_eq!(rc, 0);
        assert_eq!(actor.exec.mailbox.unread_len(actor.hot.msg_head), 0);
        assert!(
            matches!(
                events.as_slice(),
                [KernelTurnEvent::MessageReceived { msg_fp32 }] if *msg_fp32 == expected_fp32
            ),
            "expected MessageReceived flight event with matching fingerprint (count={})",
            events.len()
        );
    }

    #[test]
    fn rt_remove_message_adopts_first_causal_token_on_ungated_actor() {
        let atoms = AtomTable::with_bootstrap();
        let cs = CodeServer::new();
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let module = Arc::new(CodeModule::new(1, &[], [], &[], 0));
        let pid = RawWord::local_pid(0, 0, 1);
        let mut actor = Actor::new_beam(pid, Arc::clone(&module), 0, 256);
        assert_eq!(actor.hot.gates, 0);

        let token = dreamvm_core_actor::CausalToken::new_ingress(1, 7, 1, pid, 99);
        actor.exec.mailbox.push_back_with_seq_and_causal(
            RawWord::small(77),
            None,
            Some(Box::new(token)),
        );
        assert!(actor.exec.mailbox.has_causal_tokens());

        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; dreamvm_core_code::NUM_F_REGS];
        let mut events = Vec::new();
        let mut terminate_self = None;
        let mut ctx = JitTurnCtx::new(JitRustEnv {
            exec: &mut actor.exec,
            module: &module,
            active_mod_id: 0,
            code_server: Some(&cs),
            atoms: Some(&atoms),
            timer_wheel: &mut wheel,
            outbox: &mut outbox,
            xregs: &mut xregs,
            fregs: &mut fregs,
            kernel: Some(JitKernelHooks {
                dir: &dir,
                events: &mut events,
                terminate_self: &mut terminate_self,
                default_young_cap: 256,
                default_old_cap: 0,
                turn_budget: 4000,
            }),
            callout_count: 0,
        });

        let rc = rt_remove_message(&mut actor.hot, &mut ctx, 0, 0);
        drop(ctx);
        assert_eq!(rc, 0);
        assert_eq!(actor.exec.mailbox.unread_len(actor.hot.msg_head), 0);
        assert_ne!(
            actor.hot.gates & gate_bits::SEQ_CAUSAL,
            0,
            "dequeuing a causal message must arm SEQ_CAUSAL on an ungated actor"
        );
        assert_eq!(
            actor
                .exec
                .cold_suspended
                .as_ref()
                .and_then(|c| c.causal_token.as_deref()),
            Some(&token),
            "dequeued causal token must be adopted into actor cold state"
        );
    }
}

#[cfg(test)]
mod select_and_return_tests {
    use super::*;
    use dreamvm_core_actor::{Actor, LocalTimerWheel, PidSlotDirectory, XRegFile};
    use dreamvm_core_code::{CodeModule, CodeServer, JumpTableDesc};
    use dreamvm_core_word::{AtomTable, RawWord};
    use std::sync::Arc;

    /// Runs `f` over a one-process JIT turn context whose module has `tables` and whose
    /// call stack holds `frames`. The code server holds no module, so any frame whose caller
    /// is not the entry image names an image the process no longer has.
    fn with_ctx(
        tables: Vec<JumpTableDesc>,
        frames: &[CallFrame],
        f: impl FnOnce(&mut ActorHot, &mut JitTurnCtx<'_, '_>),
    ) {
        let atoms = AtomTable::with_bootstrap();
        let cs = CodeServer::new();
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let module = Arc::new(CodeModule::with_tables(
            1,
            &[],
            [RawWord::nil()],
            &[RawWord::nil()],
            tables,
            &[],
            0,
        ));
        let mut actor = Actor::new_beam(RawWord::local_pid(0, 0, 1), Arc::clone(&module), 0, 256);
        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.call_frames.extend_from_slice(frames);
        }
        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; dreamvm_core_code::NUM_F_REGS];
        let mut events = Vec::new();
        let mut terminate_self = None;
        let mut ctx = JitTurnCtx::new(JitRustEnv {
            exec: &mut actor.exec,
            module: &module,
            active_mod_id: 0,
            code_server: Some(&cs),
            atoms: Some(&atoms),
            timer_wheel: &mut wheel,
            outbox: &mut outbox,
            xregs: &mut xregs,
            fregs: &mut fregs,
            kernel: Some(JitKernelHooks {
                dir: &dir,
                events: &mut events,
                terminate_self: &mut terminate_self,
                default_young_cap: 256,
                default_old_cap: 0,
                turn_budget: 4000,
            }),
            callout_count: 0,
        });
        ctx.call_depth = frames.len() as u32;
        f(&mut actor.hot, &mut ctx);
    }

    fn select_zero_to(target: u32) -> Vec<JumpTableDesc> {
        vec![JumpTableDesc::dense_int(0, &[target], target)]
    }

    #[test]
    fn a_backward_select_edge_pays_a_reduction_and_yields_when_it_is_the_last() {
        with_ctx(select_zero_to(2), &[], |actor, ctx| {
            actor.reds = 3;
            let arg = select_jump_arg(0, 5, false, true);
            assert_eq!(
                rt_select_jump(actor, ctx, arg, RawWord::small(0).0),
                sentinel_jump_local(2)
            );
            assert_eq!(actor.reds, 2, "the backward edge pays one reduction");

            actor.reds = 1;
            let rc = rt_select_jump(actor, ctx, arg, RawWord::small(0).0);
            assert_eq!(rc, SENTINEL_EXIT_TURN);
            let yielded = TurnOutcome::YIELD;
            assert_eq!(
                (ctx.exit_kind, ctx.exit_payload),
                (yielded.kind as u64, yielded.payload)
            );
            assert_eq!(actor.reds, 0);
            assert_eq!(actor.pc, 2, "the turn resumes at the edge's target");
        });
    }

    #[test]
    fn a_cooperative_backward_select_edge_is_not_billed() {
        with_ctx(select_zero_to(2), &[], |actor, ctx| {
            actor.reds = 1;
            let arg = select_jump_arg(0, 5, false, false);
            assert_eq!(
                rt_select_jump(actor, ctx, arg, RawWord::small(0).0),
                sentinel_jump_local(2)
            );
            assert_eq!(actor.reds, 1);
        });
    }

    #[test]
    fn a_backward_tuple_arity_edge_pays_a_reduction_and_yields_when_it_is_the_last() {
        let table = JumpTableDesc::tuple_arity(vec![(0, 2)], 2);
        with_ctx(vec![table], &[], |actor, ctx| {
            actor.reds = 1;
            let arg = select_jump_arg(0, 5, true, true);
            let rc = rt_select_jump(actor, ctx, arg, RawWord::NON_VALUE.0);
            assert_eq!(rc, SENTINEL_EXIT_TURN);
            assert_eq!(actor.reds, 0);
            assert_eq!(actor.pc, 2);
        });
    }

    #[test]
    fn a_forward_select_edge_is_free() {
        with_ctx(select_zero_to(9), &[], |actor, ctx| {
            actor.reds = 1;
            let rc = rt_select_jump(
                actor,
                ctx,
                select_jump_arg(0, 5, false, true),
                RawWord::small(0).0,
            );
            assert_eq!(rc, sentinel_jump_local(9));
            assert_eq!(actor.reds, 1);
        });
    }

    fn vanished_caller_frame() -> CallFrame {
        CallFrame {
            caller_mod_id: 7,
            ret_pc: 3,
            saved_base: 0,
            ret_dst: CALL_FRAME_BEAM_MARKER,
            saved_count: 0,
        }
    }

    fn assert_faulted_in_place(actor: &ActorHot, ctx: &JitTurnCtx<'_, '_>, rc: u64, pc: u32) {
        let fault = TurnOutcome::fault(FAULT_BAD_CALL_FRAME);
        assert_eq!(rc, SENTINEL_EXIT_TURN);
        assert_eq!(
            (ctx.exit_kind, ctx.exit_payload),
            (fault.kind as u64, fault.payload)
        );
        assert_eq!(actor.pc, pc, "the fault stays at the returning instruction");
        assert_eq!(ctx.active_mod_id, 0, "the callee keeps its own id");
        assert_eq!(ctx.rust_env.active_mod_id, 0);
    }

    #[test]
    fn a_native_return_to_a_vanished_caller_image_faults_in_place() {
        with_ctx(vec![], &[vanished_caller_frame()], |actor, ctx| {
            let rc = rt_pop_beam_frame(actor, ctx, RawWord::small(1).0, 5);
            assert_faulted_in_place(actor, ctx, rc, 5);
        });
    }

    #[test]
    fn a_native_tail_bif_return_to_a_vanished_caller_image_faults_in_place() {
        with_ctx(vec![], &[vanished_caller_frame()], |actor, ctx| {
            let rc = finish_fast_tail_bif_return(actor, ctx, 0, RawWord::small(1), 5);
            assert_faulted_in_place(actor, ctx, rc, 5);
            assert_eq!(ctx.call_depth, 1, "the frame is still on the stack");
        });
    }
}
