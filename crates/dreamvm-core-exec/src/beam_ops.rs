//! Execution helpers for lowered OTP 29 `.beam` instructions (`0x40..=0x9F`) in `run_turn`,
//! keeping the fast dispatch loop in `interp.rs` compact and readable.

use core::cmp::Ordering;
use std::sync::Arc;

use dreamvm_core_actor::{
    Actor, ColdSuspendedState, LocalTimerWheel, TurnOutcome, TurnOutcomeView, XRegFile,
};
use dreamvm_core_bif::{
    BIF_RAW, BifErr, CoreBifEnv, CoreBifRegistry, CoreBifRowSnapshot, ReentrantBifEntry,
    ReentrantStartErr, RegionOwnerBifExt,
};
use dreamvm_core_code::{
    BIF_IC_HOST_INTERCEPT, BIF_IC_NOT_FOUND, BIF_IC_PURE_BEAM, BIF_IC_UNRESOLVED,
    BS_START_PC24_NO_FAIL, BS_START_PC24_RESUME, BifIC, BifSiteDesc, BsCreateSegOp, BsGeneralOp,
    CALL_FRAME_BEAM_MARKER, CLOSURE_FLAG_HAS_MOD_ID, CallFrame, CodeModule, CodeOpKind,
    CodeOpOutcome, CodeOpReceiptKey, CodeServer, ExportLookup, FAULT_BAD_BS_MATCH,
    FAULT_BAD_CALL_FRAME, FAULT_BAD_INSN, FAULT_MAX_HEAP_KILLED, FAULT_UNCAUGHT_EXCEPTION, Insn,
    JumpTableDesc, LoadOrigin, MAX_ARG, MAX_X_REGS, MapOpDesc, NO_FAIL_PC, NUM_F_REGS,
    NativeRecordOp, Op16, Opcode, PendingCodeOp, PreparedCode, RecordDefDesc, Reg16, TypeTestKind,
};
use dreamvm_core_heap::bigint::{
    BigInt, bigint_abs, bigint_add, bigint_band, bigint_bnot, bigint_bor, bigint_bsl, bigint_bsr,
    bigint_bxor, bigint_div, bigint_mul, bigint_neg, bigint_rem, bigint_sub, bigint_to_f64,
    from_sign_and_limbs,
};
use dreamvm_core_heap::binary::{alloc_init_writable_raw, extract_otp_bitstring_raw};
use dreamvm_core_heap::bs_create::{
    BsCreateErr, BsCreateErrKind, BsCreateSeg, BsFailValue, MAX_BS_CREATE_BYTES, bs_create_bin_raw,
};
use dreamvm_core_heap::bs_match::{
    bs_get_u8_raw, bs_get_u16_be_raw, bs_get_u32_be_raw, bs_start_match_raw,
};
use dreamvm_core_heap::cold_resources::ColdHandleId;
use dreamvm_core_heap::compare::{beam_cmp, beam_eq_arith, beam_eq_exact, beam_eq_exact_in_heap};
use dreamvm_core_heap::etf_wire::{LocalFunEncoder, LocalFunWireMeta};
use dreamvm_core_heap::flatmap::{
    MAX_FLATMAP_ARITY, alloc_flatmap_keys, alloc_flatmap_sharing_keys,
    alloc_flatmap_with_descriptor_raw,
};
use dreamvm_core_heap::hamt::{
    alloc_empty_hamt_raw, alloc_hamt_from_pairs, hamt_get_in_heap, hamt_insert_raw,
};
use dreamvm_core_heap::region::{HeapErr, compute_flatmap_flags};
use dreamvm_core_heap::term_cmp::{collect_map_pairs, map_get_general, map_key_cmp, term_eq_exact};
use dreamvm_core_heap::{MaxHeapSize, OriginAlloc, Processes, RegionOwner};
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_BADARITH, ATOM_BADARITY, ATOM_BADFUN, ATOM_BADKEY, ATOM_BADMAP,
    ATOM_BADRECORD, ATOM_ERLANG, ATOM_ERROR, ATOM_EXIT, ATOM_EXIT_UPPER, ATOM_FALSE, ATOM_THROW,
    ATOM_TRUE, ATOM_UNDEF, ATOM_UNDEFINED, AtomTable, BrandWord, CLOSURE_FLAG_EXT_FUN,
    CLOSURE_FLAG_NATIVE_FUN, CLOSURE_FLAG_WIRE_FUN, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE,
    HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN,
    HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord,
    SMALL_MAX, SMALL_MIN, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_SMALL, TAG_TUPLE,
};

use crate::cluster::{KernelTurnCtx, try_eval_kernel_bif, try_eval_kernel_bif_by_atom};
use crate::interp::{
    InterpTurnEnv, exceeds_max_heap_kill, gc_turn_roots, gc_turn_roots_full, run_turn,
};

pub const BIF_SLOT_ERL_SPECIAL_MIN: u64 = 0x7FFF_0000;
const BIF_SLOT_ERL_T2B: usize = 0x7FFF_0001;
const BIF_SLOT_ERL_B2T: usize = 0x7FFF_0002;
const BIF_SLOT_ERL_BIN2ATOM: usize = 0x7FFF_0003;
const BIF_SLOT_ERL_EXTSIZE: usize = 0x7FFF_0004;
const BIF_SLOT_ERL_T2IOV: usize = 0x7FFF_0005;
const BIF_SLOT_ERL_ID_TO_LIST: usize = 0x7FFF_0006;
const BIF_SLOT_TERM_TO_STRING: usize = 0x7FFF_0007;
const BIF_SLOT_ERL_DISPLAY: usize = 0x7FFF_0008;
const BIF_SLOT_ERL_MAKE_FUN: usize = 0x7FFF_0009;

#[inline(always)]
const fn is_registry_bif_slot(slot: usize) -> bool {
    (slot as u64) < BIF_SLOT_ERL_SPECIAL_MIN
}

/// Whether the sandbox allows a cached BIF slot of a function [`sandbox_allows_mfa`]
/// allows. The visibility mask covers registry slots only.
#[inline]
fn cached_slot_allowed(code_server: Option<&CodeServer>, slot: usize) -> bool {
    !is_registry_bif_slot(slot) || code_server.is_none_or(|cs| cs.is_bif_slot_allowed(slot))
}

/// Returns `true` when `slot` is a `CoreBifRegistry` slot (below [`BIF_SLOT_ERL_SPECIAL_MIN`])
/// whose entry can park the caller, is reentrant, or lies in the dynamic `dreamvm dev` range.
#[inline]
#[must_use]
pub fn bif_slot_parks_caller(slot: usize) -> bool {
    is_registry_bif_slot(slot) && CoreBifRegistry::parks_caller(slot)
}

#[inline]
fn slot_reentrant_allowed(cs: &CodeServer, slot: usize, include_dev: bool) -> bool {
    if !is_registry_bif_slot(slot) || !CoreBifRegistry::parks_caller(slot) {
        return true;
    }
    CoreBifRegistry::snapshot_slot(slot, include_dev).is_none_or(|snap| {
        snap.reentrant
            .is_none_or(|r| reentrant_row_allowed(cs, &snap, r))
    })
}

fn reentrant_row_allowed(
    cs: &CodeServer,
    snap: &CoreBifRowSnapshot,
    reent: ReentrantBifEntry,
) -> bool {
    cs.allows_reentrant_schedule(reent.schedule) || snap.inherits_caller_admission()
}

/// Whether the process can nest another native call, below
/// [`MAX_ACTIVATION_DEPTH`](dreamvm_core_actor::MAX_ACTIVATION_DEPTH).
fn can_nest_native_call(env: &InterpTurnEnv<'_, '_>) -> bool {
    env.cold_suspended
        .as_deref()
        .is_none_or(|cold| cold.caller_frames.len() < dreamvm_core_actor::MAX_ACTIVATION_DEPTH)
}

#[inline(always)]
fn is_erlang_atom(atoms: &AtomTable, atom_id: u32) -> bool {
    atom_id == ATOM_ERLANG || atoms.eq_str(atom_id, "erlang")
}

#[doc(hidden)]
#[inline]
pub fn notify_sandbox_mfa_denied(atoms: &AtomTable, mod_atom: u32, fun_atom: u32, arity: u8) {
    if !dreamvm_core_heap::quota::has_active_isolate_quota() {
        return;
    }
    dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
        if let (Some(m), Some(f)) = (atoms.resolve(mod_atom), atoms.resolve(fun_atom)) {
            acct.notify_mfa_denied(&m, &f, arity);
        }
    });
}

#[doc(hidden)]
#[inline]
pub fn sandbox_allows_mfa(
    code_server: Option<&CodeServer>,
    atoms: &AtomTable,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
) -> bool {
    let Some(cs) = code_server else {
        return true;
    };
    if cs.is_sandbox_trusted() {
        return true;
    }
    if !cs.is_mfa_surface_allowed(atoms, mod_atom, fun_atom, arity) {
        return false;
    }
    let include_dev = cs.is_dev_reload_enabled();
    if let Some(slot) =
        CoreBifRegistry::resolve_atoms_checked(atoms, mod_atom, fun_atom, arity, include_dev)
        && (!cs.is_bif_slot_allowed(slot) || !slot_reentrant_allowed(cs, slot, include_dev))
    {
        return false;
    }
    if let Some(slot) =
        CoreBifRegistry::resolve_nif_stub_atoms(atoms, mod_atom, fun_atom, arity, include_dev)
        && (!cs.is_bif_slot_allowed(slot) || !slot_reentrant_allowed(cs, slot, include_dev))
    {
        return false;
    }
    true
}

/// The `erlang` BIFs the interpreter answers through its own owners instead
/// of a `CoreBifRegistry` row.
fn special_erlang_bif_slot(fname: &str, arity: u8) -> Option<usize> {
    match (fname, arity) {
        ("term_to_binary", 1 | 2) => Some(BIF_SLOT_ERL_T2B),
        ("display", 1) => Some(BIF_SLOT_ERL_DISPLAY),
        ("external_size", 1 | 2) => Some(BIF_SLOT_ERL_EXTSIZE),
        ("term_to_iovec", 1 | 2) => Some(BIF_SLOT_ERL_T2IOV),
        ("binary_to_term", 1 | 2) => Some(BIF_SLOT_ERL_B2T),
        ("binary_to_atom" | "binary_to_existing_atom", 1) => Some(BIF_SLOT_ERL_BIN2ATOM),
        ("pid_to_list" | "port_to_list" | "ref_to_list", 1) => Some(BIF_SLOT_ERL_ID_TO_LIST),
        _ => None,
    }
}

#[inline]
fn resolve_special_bif_slot(
    code_server: Option<&CodeServer>,
    atoms: &AtomTable,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
) -> Option<usize> {
    if !sandbox_allows_mfa(code_server, atoms, mod_atom, fun_atom, arity) {
        return None;
    }
    if is_erlang_atom(atoms, mod_atom) {
        if atoms
            .with_str(fun_atom, |fname| {
                matches!(
                    (fname, arity),
                    ("system_flag", 2) | ("ports", 0) | ("pre_loaded", 0)
                )
            })
            .unwrap_or(false)
        {
            return None;
        }
        if (arity == 1 || arity == 2)
            && let Some(Some(special)) =
                atoms.with_str(fun_atom, |fname| special_erlang_bif_slot(fname, arity))
        {
            return Some(special);
        }
    }
    if atoms
        .with_pair_str(mod_atom, fun_atom, |mname, fname| {
            matches!((mname, fname, arity), ("erts_internal", "get_creation", 0))
                || (code_server.is_some()
                    && mname == "code"
                    && is_code_coverage_bif_name(fname, arity))
        })
        .unwrap_or(false)
    {
        return None;
    }
    if arity == 3 && is_erlang_atom(atoms, mod_atom) && atoms.eq_str(fun_atom, "make_fun") {
        return Some(BIF_SLOT_ERL_MAKE_FUN);
    }
    // `term_to_string/1` is `term_to_string(Term, undefined)` in `erts_internal.erl`. Its
    // local call cannot reach a native stub, so both arities run here.
    if (arity == 1 || arity == 2)
        && atoms
            .with_pair_str(mod_atom, fun_atom, |mname, fname| {
                (mname, fname) == ("erts_internal", "term_to_string")
            })
            .unwrap_or(false)
    {
        return Some(BIF_SLOT_TERM_TO_STRING);
    }
    CoreBifRegistry::resolve_atoms_checked(
        atoms,
        mod_atom,
        fun_atom,
        arity,
        code_server.is_some_and(|cs| cs.is_dev_reload_enabled()),
    )
}

#[inline]
fn classify_host_intercept(
    atoms: &AtomTable,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
) -> Option<bool> {
    if is_erlang_atom(atoms, mod_atom) {
        return Some(true);
    }
    atoms
        .with_pair_str(mod_atom, fun_atom, |mname, fname| match mname {
            "erlang" | "erts_internal" | "records" | "dreamvm_user_io" | "dreamvm_internal" => {
                Some(true)
            }
            "application" => None,
            // Decided per call (`runtime_host_intercept`): only a VM without a running
            // `code_server` answers `code:ensure_loaded/1` itself, and non-trusted VMs
            // filter `code:all_loaded/0` to `AllowedModules`.
            "code"
                if is_code_api_without_code_server(fname, arity)
                    || (fname == "all_loaded" && arity == 0) =>
            {
                None
            }
            "code" => Some(
                matches!((fname, arity), ("is_module_native", 1))
                    || is_host_boot_bif_name("code", fname, arity),
            ),
            "init" => Some(is_host_boot_bif_name("init", fname, arity)),
            "io" => Some(arity == 0 && fname == "printable_range"),
            "erl_tracer" => Some(matches!((fname, arity), ("enabled", 3) | ("trace", 5))),
            "erts_literal_area_collector" => Some(matches!(
                (fname, arity),
                ("release_area_switch", 0) | ("send_copy_request", 3)
            )),
            "erts_trace_cleaner" => Some(matches!(
                (fname, arity),
                ("check", 0) | ("send_trace_clean_signal", 1)
            )),
            "erl_ddll" => Some(matches!(
                (fname, arity),
                ("loaded_drivers", 0)
                    | ("info", 2)
                    | ("try_load", 3)
                    | ("try_unload", 2)
                    | ("monitor", 2)
                    | ("demonitor", 1)
                    | ("format_error_int", 1)
            )),
            "erl_debugger" => Some(matches!(
                (fname, arity),
                ("supported", 0)
                    | ("instrumentations", 0)
                    | ("toggle_instrumentations", 1)
                    | ("register", 1)
                    | ("unregister", 2)
                    | ("whereis", 0)
                    | ("breakpoint", 3)
                    | ("breakpoints", 1 | 3)
                    | ("xregs_count", 1)
                    | ("peek_xreg", 3)
                    | ("stack_frames", 2)
                    | ("peek_stack_frame_slot", 4)
            )),
            "dreamvm_debug" => Some(matches!(
                (fname, arity),
                ("shadow_stack", 1 | 2)
                    | ("arm_break", 2)
                    | ("breakpoint", 3)
                    | ("breakpoints", 1)
                    | ("freeze", 2 | 3)
                    | ("thaw", 1)
                    | ("guardrails", 0)
                    | ("arm_lineage", 2)
                    | ("lineage", 1)
                    | ("arm_context", 2)
            )),
            "dreamvm" => Some(matches!(
                (fname, arity),
                ("context", 1) | ("context_info", 1) | ("incident_info", 1)
            )),
            "dreamvm_sim" => Some(matches!(
                (fname, arity),
                ("is_active", 0)
                    | ("node_names", 0)
                    | ("partition", 2 | 3)
                    | ("heal_network", 0)
                    | ("reset_link", 2)
                    | ("set_link_delay", 3)
                    | ("advance_time", 1)
                    | ("inject_fs_fault", 3)
                    | ("check_fs_fault", 1)
                    | ("clear_fs_faults", 0)
            )),
            "net_kernel" => Some(matches!(
                (fname, arity),
                ("dflag_unicode_io", 1)
                    | ("monitor_nodes", 1 | 2)
                    | ("longnames", 0)
                    | ("get_net_ticktime", 0)
                    | ("set_net_ticktime", 1 | 2)
            )),
            _ => Some(false),
        })
        .unwrap_or(Some(false))
}

#[inline]
pub fn is_ext_call_native_bif(
    module: &CodeModule,
    ext: &dreamvm_core_code::ExtCallDesc,
    atoms: Option<&AtomTable>,
    code_server: Option<&CodeServer>,
) -> bool {
    if let Some(cs) = code_server
        && !cs.is_sandbox_trusted()
        && let Some(a) = atoms
        && !sandbox_allows_mfa(Some(cs), a, ext.mod_atom, ext.fun_atom, ext.arity)
    {
        return false;
    }
    if let Some(bic) = module.bif_ics.get(ext.bif_ic_idx as usize) {
        match bic.raw_state() {
            s if s < BIF_IC_PURE_BEAM => {
                let slot = s as usize;
                if is_registry_bif_slot(slot) && CoreBifRegistry::is_dynamic_dev_slot(slot) {
                    let include_dev = code_server.is_some_and(|cs| cs.is_dev_reload_enabled());
                    if !CoreBifRegistry::snapshot_slot(slot, include_dev)
                        .is_some_and(|r| r.is_public)
                    {
                        return false;
                    }
                }
                return cached_slot_allowed(code_server, slot);
            }
            BIF_IC_HOST_INTERCEPT => return true,
            BIF_IC_PURE_BEAM => {
                if CoreBifRegistry::has_dev_overrides()
                    && code_server.is_some_and(|cs| cs.is_dev_reload_enabled())
                    && let Some(a) = atoms
                    && let Some(slot) = resolve_special_bif_slot(
                        code_server,
                        a,
                        ext.mod_atom,
                        ext.fun_atom,
                        ext.arity,
                    )
                {
                    bic.store_raw_state(slot as u64);
                    return true;
                }
                return false;
            }
            BIF_IC_NOT_FOUND => {
                let Some(a) = atoms else {
                    return false;
                };
                if CoreBifRegistry::has_dev_overrides()
                    && code_server.is_some_and(|cs| cs.is_dev_reload_enabled())
                    && let Some(slot) = resolve_special_bif_slot(
                        code_server,
                        a,
                        ext.mod_atom,
                        ext.fun_atom,
                        ext.arity,
                    )
                {
                    bic.store_raw_state(slot as u64);
                    return true;
                }
                return match classify_host_intercept(a, ext.mod_atom, ext.fun_atom, ext.arity) {
                    Some(true) => {
                        bic.store_raw_state(BIF_IC_HOST_INTERCEPT);
                        true
                    }
                    Some(false) => {
                        bic.store_raw_state(BIF_IC_PURE_BEAM);
                        false
                    }
                    None => runtime_host_intercept(
                        code_server,
                        a,
                        ext.mod_atom,
                        ext.fun_atom,
                        ext.arity,
                    ),
                };
            }
            _ => {
                let _ = BIF_IC_UNRESOLVED;
                let Some(a) = atoms else {
                    return false;
                };
                if let Some(slot) =
                    resolve_special_bif_slot(code_server, a, ext.mod_atom, ext.fun_atom, ext.arity)
                {
                    bic.store_raw_state(slot as u64);
                    return true;
                }
                return match classify_host_intercept(a, ext.mod_atom, ext.fun_atom, ext.arity) {
                    Some(true) => {
                        bic.store_raw_state(BIF_IC_HOST_INTERCEPT);
                        true
                    }
                    Some(false) => {
                        bic.store_raw_state(BIF_IC_PURE_BEAM);
                        false
                    }
                    None => {
                        bic.store_raw_state(BIF_IC_NOT_FOUND);
                        runtime_host_intercept(
                            code_server,
                            a,
                            ext.mod_atom,
                            ext.fun_atom,
                            ext.arity,
                        )
                    }
                };
            }
        }
    }
    let Some(a) = atoms else {
        return false;
    };
    if resolve_special_bif_slot(code_server, a, ext.mod_atom, ext.fun_atom, ext.arity).is_some() {
        return true;
    }
    match classify_host_intercept(a, ext.mod_atom, ext.fun_atom, ext.arity) {
        Some(flag) => flag,
        None => runtime_host_intercept(code_server, a, ext.mod_atom, ext.fun_atom, ext.arity),
    }
}

/// The `code` calls an embedded VM without OTP's `code_server` answers itself: what its boot
/// driver and `on_load` functions such as crypto's need before, or without, kernel.
fn is_code_api_without_code_server(fname: &str, arity: u8) -> bool {
    matches!(
        (fname, arity),
        ("ensure_loaded", 1)
            | ("load_binary", 3)
            | ("priv_dir", 1)
            | ("lib_dir", 0 | 1)
            | ("root_dir", 0)
    )
}

/// The per-call intercepts: `application` without OTP's `application_controller`,
/// [`is_code_api_without_code_server`] calls without OTP's `code_server`, and
/// `code:all_loaded/0` when sandboxed or module-filtered.
fn runtime_host_intercept(
    code_server: Option<&CodeServer>,
    atoms: &AtomTable,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
) -> bool {
    let Some(cs) = code_server else {
        return true;
    };
    if atoms.eq_str(mod_atom, "code") {
        if arity == 0 && atoms.eq_str(fun_atom, "all_loaded") {
            return !cs.is_sandbox_trusted();
        }
        !cs.code_server_started()
    } else {
        !cs.has_real_application_controller()
    }
}

/// Arities [`ArgRegs`] keeps inline; wider calls copy their arguments to the heap.
const ARG_REGS_INLINE: usize = 16;

/// A copy of a call's argument registers `X0..X(n - 1)`: inline for the usual small arities,
/// so a call neither zeroes nor copies a whole register file.
pub(crate) enum ArgRegs {
    Inline([RawWord; ARG_REGS_INLINE], usize),
    Wide(Vec<RawWord>),
}

impl ArgRegs {
    #[inline]
    pub(crate) fn copy_of(src: &[RawWord]) -> Self {
        let mut inline = [RawWord::nil(); ARG_REGS_INLINE];
        match inline.get_mut(..src.len()) {
            Some(dst) => {
                dst.copy_from_slice(src);
                Self::Inline(inline, src.len())
            }
            None => Self::Wide(src.to_vec()),
        }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[RawWord] {
        match self {
            Self::Inline(regs, len) => regs.get(..*len).unwrap_or(&[]),
            Self::Wide(regs) => regs,
        }
    }

    #[inline]
    pub(crate) fn as_mut_slice(&mut self) -> &mut [RawWord] {
        match self {
            Self::Inline(regs, len) => regs.get_mut(..*len).unwrap_or(&mut []),
            Self::Wide(regs) => regs,
        }
    }
}

#[inline(always)]
pub fn read_op16(
    regs: &[RawWord; MAX_X_REGS],
    saved_words: &[RawWord],
    module: &CodeModule,
    op: Op16,
) -> RawWord {
    match op.kind() {
        // The loader admits only `X0..X(MAX_X_REGS - 1)` (`unwrap_reg`, `lower_operand_ref`), so
        // the mask never changes the index; it only lets the access skip a bounds check.
        Op16::KIND_X => regs[(op.payload_u16() as usize) & (MAX_X_REGS - 1)],
        Op16::KIND_Y => {
            let idx = op.payload_u16() as usize;
            let len = saved_words.len();
            saved_words
                .get(len.wrapping_sub(1 + idx))
                .copied()
                .unwrap_or(RawWord::nil())
        }
        Op16::KIND_SMALL14 => RawWord::small(op.as_signed_i14()),
        _ => module
            .root_literals
            .get(op.payload_u16() as usize)
            .copied()
            .unwrap_or(RawWord::nil()),
    }
}

#[inline(always)]
pub fn write_reg16(
    regs: &mut [RawWord; MAX_X_REGS],
    saved_words: &mut [RawWord],
    dst: Reg16,
    val: RawWord,
) {
    if !dst.is_y() {
        // The loader admits only `X0..X(MAX_X_REGS - 1)`, so the mask never changes the
        // index; it only lets the access skip a bounds check.
        regs[dst.index() & (MAX_X_REGS - 1)] = val;
    } else {
        let idx = dst.index();
        let len = saved_words.len();
        if let Some(pos) = len.checked_sub(1 + idx)
            && let Some(slot) = saved_words.get_mut(pos)
        {
            *slot = val;
        }
    }
}

#[inline(always)]
pub fn read_reg16(regs: &[RawWord; MAX_X_REGS], saved_words: &[RawWord], reg: Reg16) -> RawWord {
    if !reg.is_y() {
        // Masked as in `write_reg16`: the loader proves the index is below `MAX_X_REGS`.
        regs[reg.index() & (MAX_X_REGS - 1)]
    } else {
        let len = saved_words.len();
        len.checked_sub(1 + reg.index())
            .and_then(|pos| saved_words.get(pos).copied())
            .unwrap_or(RawWord::nil())
    }
}

/// The kind (pid, port or reference) of a boxed `HDR_EXTERNAL_ID` identity, the
/// representation of every remote pid, port and reference.
fn external_id_kind(heap: &RegionOwner, val: RawWord) -> Option<u8> {
    if val.tag() != TAG_BOXED {
        return None;
    }
    heap.with_turn_read(val, |read, _| {
        let hdr = read.space_slice(val.0).get(val.ptr_index())?.0;
        ((hdr & HDR_SUBTAG_MASK) == dreamvm_core_word::HDR_EXTERNAL_ID)
            .then(|| dreamvm_core_word::HeaderWord(hdr).flags() & 0b11)
    })
    .flatten()
}

pub fn eval_type_test(heap: &RegionOwner, kind: TypeTestKind, val: RawWord) -> bool {
    match kind {
        TypeTestKind::Atom => val.is_atom(),
        TypeTestKind::Boolean => {
            val == RawWord::atom(ATOM_TRUE) || val == RawWord::atom(ATOM_FALSE)
        }
        TypeTestKind::Pid => {
            val.as_pid().is_some()
                || external_id_kind(heap, val)
                    == Some(dreamvm_core_word::erly_bridge::EXT_ID_KIND_PID)
        }
        TypeTestKind::Port => {
            val.as_port().is_some()
                || external_id_kind(heap, val)
                    == Some(dreamvm_core_word::erly_bridge::EXT_ID_KIND_PORT)
        }
        TypeTestKind::Nil => val.is_nil(),
        TypeTestKind::List => val.is_nil() || val.tag() == TAG_CONS,
        TypeTestKind::NonemptyList => val.tag() == TAG_CONS,
        TypeTestKind::Tuple => val.0 == EMPTY_TUPLE_RAW || val.tag() == TAG_TUPLE,
        TypeTestKind::Integer
        | TypeTestKind::Float
        | TypeTestKind::Number
        | TypeTestKind::Reference
        | TypeTestKind::Binary
        | TypeTestKind::Bitstr
        | TypeTestKind::Map
        | TypeTestKind::Function => {
            if matches!(kind, TypeTestKind::Integer | TypeTestKind::Number)
                && val.as_small().is_some()
            {
                return true;
            }
            if val.tag() != TAG_BOXED {
                return false;
            }
            heap.with_turn_read(val, |read, _| {
                let Some(&hdr_w) = read.space_slice(val.0).get(val.ptr_index()) else {
                    return false;
                };
                let sub = hdr_w.0 & HDR_SUBTAG_MASK;
                match kind {
                    TypeTestKind::Integer => sub == HDR_BIG_INT,
                    TypeTestKind::Float => sub == HDR_FLOAT,
                    TypeTestKind::Number => sub == HDR_FLOAT || sub == HDR_BIG_INT,
                    TypeTestKind::Reference => {
                        sub == HDR_LOCAL_REF
                            || sub == dreamvm_core_word::HDR_COLD_HANDLE
                            || (sub == dreamvm_core_word::HDR_EXTERNAL_ID
                                && dreamvm_core_word::HeaderWord(hdr_w.0).flags() & 0b11
                                    == dreamvm_core_word::erly_bridge::EXT_ID_KIND_REF)
                    }
                    TypeTestKind::Map => sub == HDR_FLATMAP || sub == HDR_HAMT_NODE,
                    TypeTestKind::Function => sub == HDR_CLOSURE,
                    TypeTestKind::Bitstr => {
                        matches!(
                            sub,
                            HDR_HEAP_BIN
                                | HDR_REFC_BIN
                                | HDR_SUB_BIN
                                | dreamvm_core_word::HDR_MATCH_CTX
                        )
                    }
                    TypeTestKind::Binary => match sub {
                        HDR_HEAP_BIN | HDR_REFC_BIN => true,
                        HDR_SUB_BIN => {
                            let (rem_len, _) = RawWord::sub_bin_rem_bits(hdr_w.0);
                            rem_len == 0
                        }
                        dreamvm_core_word::HDR_MATCH_CTX => {
                            let s = read.space_slice(val.0);
                            let idx = val.ptr_index();
                            let bit_off = s.get(idx + 2).map(|w| w.0).unwrap_or(0);
                            let bit_lim = s.get(idx + 3).map(|w| w.0).unwrap_or(0);
                            (bit_lim.saturating_sub(bit_off) & 7) == 0
                        }
                        _ => false,
                    },
                    _ => false,
                }
            })
            .unwrap_or(false)
        }
    }
}

pub fn eval_is_function2(
    heap: &RegionOwner,
    val: RawWord,
    arity_word: RawWord,
    module: &CodeModule,
    code_server: Option<&CodeServer>,
) -> bool {
    let Some(expected_arity) = arity_word.as_small() else {
        return false;
    };
    if !(0..=255).contains(&expected_arity) || val.tag() != TAG_BOXED {
        return false;
    }
    heap.with_turn_read(val, |read, _| {
        let s = read.space_slice(val.0);
        let idx = val.ptr_index();
        let Some(&hdr) = s.get(idx) else {
            return false;
        };
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_CLOSURE {
            return false;
        }
        let flags = ((hdr.0 >> 7) & 0xFF) as u8;
        if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
            s.get(idx + 2).and_then(|w| w.as_small()) == Some(expected_arity)
        } else if (flags & CLOSURE_FLAG_NATIVE_FUN) != 0 {
            let ar = (s.get(idx + 1).map(|w| w.0).unwrap_or(0) & 0xFF) as i64;
            ar == expected_arity
        } else if (flags & CLOSURE_FLAG_WIRE_FUN) != 0 {
            s.get(idx + 2)
                .and_then(|w| w.as_small())
                .map(|m0| (m0 >> 32) & 0xFF)
                == Some(expected_arity)
        } else {
            let packed = s.get(idx + 1).map(|w| w.0).unwrap_or(0);
            let lam_idx = (packed >> 32) as usize;
            local_fun_code(code_server, module, flags, packed)
                .and_then(|code| code.lambdas().get(lam_idx).copied())
                .is_some_and(|l| (l.arity as i64) == expected_arity)
        }
    })
    .unwrap_or(false)
}

/// The code that made a local fun: the loaded generation its fun entry runs, else the
/// lambdas a purge retained for the entry, else the current code of its module.
pub(crate) fn local_fun_code<'a>(
    code_server: Option<&'a CodeServer>,
    current: &'a CodeModule,
    flags: u8,
    packed: u64,
) -> Option<dreamvm_core_code::FunCode<'a>> {
    use dreamvm_core_code::FunCode;
    let defining = packed as u32;
    if (flags & CLOSURE_FLAG_HAS_MOD_ID) != 0 {
        let cs = code_server?;
        cs.loaded_fun_code(defining)
            .map(FunCode::Loaded)
            .or_else(|| cs.fun_code(defining))
    } else if defining == current.name_atom {
        Some(FunCode::Loaded(current))
    } else {
        let cs = code_server?;
        cs.get_by_id(cs.active_id_of(defining)?)
            .map(FunCode::Loaded)
    }
}

/// A local fun's `name` item: its lambda's function, or `[]` once a purge has removed the
/// generation that made it, as ERTS no longer has the code to name it.
fn local_fun_name(
    code: &dreamvm_core_code::FunCode<'_>,
    lam: &dreamvm_core_code::LambdaDesc,
) -> RawWord {
    match code {
        dreamvm_core_code::FunCode::Loaded(_) => RawWord::atom(lam.fun_atom),
        dreamvm_core_code::FunCode::Retired(_) => RawWord::nil(),
    }
}

pub fn tuple_arity_of(heap: &RegionOwner, val: RawWord) -> Option<u32> {
    if val.0 == EMPTY_TUPLE_RAW {
        return Some(0);
    }
    if val.tag() != TAG_TUPLE {
        return None;
    }
    heap.with_turn_read(val, |read, _| {
        let hdr = read.space_slice(val.0).get(val.ptr_index())?.0;
        if (hdr & HDR_SUBTAG_MASK) == HDR_TUPLE {
            Some(RawWord::header_payload(hdr) as u32)
        } else {
            None
        }
    })
    .flatten()
}

pub fn check_tagged_tuple(heap: &RegionOwner, val: RawWord, arity: u32, tag_atom: u32) -> bool {
    if arity == 0 || val.tag() != TAG_TUPLE {
        return false;
    }
    heap.with_turn_read(val, |read, _| {
        let s = read.space_slice(val.0);
        let idx = val.ptr_index();
        let Some(&hdr) = s.get(idx) else {
            return false;
        };
        if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE
            || (RawWord::header_payload(hdr.0) as u32) != arity
        {
            return false;
        }
        s.get(idx + 1).copied() == Some(RawWord::atom(tag_atom))
    })
    .unwrap_or(false)
}

/// Allocates the external pid `slot`/`packed_id_serial` names on the young heap.
pub fn alloc_external_pid_gc(
    env: &mut InterpTurnEnv<'_, '_>,
    slot: dreamvm_core_word::NodeSlot,
    packed_id_serial: u64,
) -> RawWord {
    if env.heap.young_top + 2 > env.heap.young.len() {
        gc_turn_roots(env, None, 2);
    }
    let top = env.heap.young_top;
    env.heap.young[top] = RawWord(
        dreamvm_core_word::HeaderWord::new(
            dreamvm_core_word::HeaderSubtag::ExternalId,
            dreamvm_core_heap::etf_wire::EXT_KIND_PID,
            u64::from(slot.0),
        )
        .0,
    );
    env.heap.young[top + 1] = RawWord(packed_id_serial);
    env.heap.young_top = top + 2;
    RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
}

#[inline]
pub fn alloc_float_gc(env: &mut InterpTurnEnv<'_, '_>, val: f64) -> RawWord {
    if env.heap.young_top + 2 > env.heap.young.len() {
        gc_turn_roots(env, None, 2);
    }
    let top = env.heap.young_top;
    env.heap.young[top] = RawWord::float_header();
    env.heap.young[top + 1] = RawWord(val.to_bits());
    env.heap.young_top = top + 2;
    RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
}

#[inline]
pub fn alloc_tuple_gc(env: &mut InterpTurnEnv<'_, '_>, elems: &[RawWord]) -> RawWord {
    if elems.is_empty() {
        return RawWord::EMPTY_TUPLE;
    }
    let need = 1 + elems.len();
    if env.heap.young_top + need <= env.heap.young.len() {
        let top = env.heap.young_top;
        env.heap.young[top] = RawWord::tuple_header(elems.len());
        env.heap.young[top + 1..top + need].copy_from_slice(elems);
        env.heap.young_top = top + need;
        return RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top);
    }
    // Park elements in `saved_words` across Minor GC so any Young pointers inside `elems` relocate!
    let base = env.saved_words.len();
    env.saved_words.extend_from_slice(elems);
    gc_turn_roots(env, None, need);
    let top = env.heap.young_top;
    env.heap.young[top] = RawWord::tuple_header(elems.len());
    env.heap.young[top + 1..top + need].copy_from_slice(&env.saved_words[base..]);
    env.saved_words.truncate(base);
    env.heap.young_top = top + need;
    RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
}

pub fn read_num_as_f64(heap: &RegionOwner, w: RawWord) -> Option<f64> {
    if let Some(i) = w.as_small() {
        return Some(i as f64);
    }
    heap.with_turn_read(w, |read, bw| {
        read.as_float(bw).or_else(|| bigint_to_f64(read, bw))
    })
    .flatten()
}

pub fn read_exact_f64(heap: &RegionOwner, w: RawWord) -> Option<f64> {
    heap.with_turn_read(w, |read, bw| read.as_float(bw))
        .flatten()
}

fn read_as_f64(heap: &RegionOwner, w: RawWord) -> Option<f64> {
    read_num_as_f64(heap, w)
}

#[inline]
fn is_int_word(heap: &RegionOwner, w: RawWord) -> bool {
    eval_type_test(heap, TypeTestKind::Integer, w)
}

#[inline]
pub(crate) fn system_limit_atom(env: &InterpTurnEnv<'_, '_>) -> u32 {
    env.atoms
        .map(|a| a.intern("system_limit"))
        .unwrap_or(ATOM_BADARG)
}

fn eval_heap_bigint_op(
    env: &mut InterpTurnEnv<'_, '_>,
    f: impl FnOnce(&mut dreamvm_core_heap::HeapMut<'_>) -> Result<RawWord, HeapErr>,
    bad_atom: u32,
) -> Result<RawWord, u32> {
    let sys_lim = system_limit_atom(env);
    let Some((res, overflow)) = env.heap.with_heap_mut(f) else {
        return Err(bad_atom);
    };
    match res {
        Ok(mut val) => {
            if let Some(ov) = overflow {
                env.saved_words.push(val);
                gc_turn_roots(env, Some(&ov), 0);
                val = env.saved_words.pop().unwrap_or(val);
                if crate::interp::take_isolate_quota_refusal(env) {
                    let _ = val;
                    gc_turn_roots_full(env, 0, true);
                    let _ = crate::interp::take_isolate_quota_refusal(env);
                    return Err(sys_lim);
                }
            }
            Ok(val)
        }
        Err(HeapErr::SystemLimit) => {
            if let Some(ov) = overflow {
                gc_turn_roots(env, Some(&ov), 0);
                let _ = crate::interp::take_isolate_quota_refusal(env);
            }
            Err(sys_lim)
        }
        Err(_) => {
            if let Some(ov) = overflow {
                gc_turn_roots(env, Some(&ov), 0);
                let _ = crate::interp::take_isolate_quota_refusal(env);
            }
            Err(bad_atom)
        }
    }
}

/// Converts a finite integer-valued IEEE-754 `f64` (`|v| >= 2^60`) into an exact `HDR_BIG_INT`.
fn alloc_f64_int_bigint(env: &mut InterpTurnEnv<'_, '_>, v: f64) -> Result<RawWord, u32> {
    if !v.is_finite() {
        return Err(ATOM_BADARG);
    }
    if v == 0.0 {
        return Ok(RawWord::small(0));
    }
    let bits = v.to_bits();
    let is_neg = (bits >> 63) != 0;
    let exp = (((bits >> 52) & 0x7FF) as i32) - 1023;
    if exp < 0 {
        return Ok(RawWord::small(0));
    }
    let mant = (1u64 << 52) | (bits & ((1u64 << 52) - 1));
    let limbs = if exp <= 52 {
        vec![mant >> (52 - exp)]
    } else {
        let shift = (exp - 52) as usize;
        let word_off = shift / 64;
        let bit_off = shift % 64;
        let mut out = vec![0u64; word_off + 2];
        out[word_off] = mant << bit_off;
        if bit_off > 0 {
            out[word_off + 1] = mant >> (64 - bit_off);
        }
        out
    };
    eval_heap_bigint_op(
        env,
        |h| Ok(from_sign_and_limbs(h, is_neg, &limbs)),
        ATOM_BADARG,
    )
}

/// Evaluates body binary arithmetic (`BAdd`..`BBsr`), returning `Ok(result_word)` or `Err(atom_reason)`.
pub fn eval_body_binop(
    env: &mut InterpTurnEnv<'_, '_>,
    code: Opcode,
    lhs: RawWord,
    rhs: RawWord,
) -> Result<RawWord, u32> {
    if ((lhs.0 | rhs.0) & TAG_MASK) == TAG_SMALL {
        let a = lhs.as_small().unwrap_or(0);
        let b = rhs.as_small().unwrap_or(0);
        match code {
            Opcode::BAdd => {
                if let Some(w) = RawWord::try_from_i64(a.wrapping_add(b)) {
                    return Ok(w);
                }
            }
            Opcode::BSub => {
                if let Some(w) = RawWord::try_from_i64(a.wrapping_sub(b)) {
                    return Ok(w);
                }
            }
            Opcode::BMul => {
                let prod = (a as i128) * (b as i128);
                if prod >= (SMALL_MIN as i128) && prod <= (SMALL_MAX as i128) {
                    return Ok(RawWord::small(prod as i64));
                }
            }
            Opcode::BDiv => {
                if b == 0 {
                    return Err(ATOM_BADARITH);
                }
                if let Some(q) = a.checked_div(b).and_then(RawWord::try_from_i64) {
                    return Ok(q);
                }
            }
            Opcode::BRem => {
                if b == 0 {
                    return Err(ATOM_BADARITH);
                }
                return Ok(RawWord::small(a.wrapping_rem(b)));
            }
            Opcode::BBand => return Ok(RawWord(lhs.0 & rhs.0)),
            Opcode::BBor => return Ok(RawWord(lhs.0 | rhs.0)),
            Opcode::BBxor => return Ok(RawWord(lhs.0 ^ rhs.0)),
            Opcode::BBsl => {
                if let Some(w) = try_eval_small_bsl_fast(a, b) {
                    return Ok(w);
                }
            }
            Opcode::BBsr => {
                if let Some(w) = try_eval_small_bsl_fast(a, -b) {
                    return Ok(w);
                }
            }
            _ => return Err(ATOM_BADARITH),
        }
    }

    match code {
        Opcode::BAdd | Opcode::BSub | Opcode::BMul => {
            if is_int_word(env.heap, lhs) && is_int_word(env.heap, rhs) {
                return eval_heap_bigint_op(
                    env,
                    |h| match code {
                        Opcode::BAdd => bigint_add(h, lhs, rhs),
                        Opcode::BSub => bigint_sub(h, lhs, rhs),
                        _ => bigint_mul(h, lhs, rhs),
                    },
                    ATOM_BADARITH,
                );
            }
            let (Some(fa), Some(fb)) = (read_as_f64(env.heap, lhs), read_as_f64(env.heap, rhs))
            else {
                return Err(ATOM_BADARITH);
            };
            let res = match code {
                Opcode::BAdd => fa + fb,
                Opcode::BSub => fa - fb,
                _ => fa * fb,
            };
            if !res.is_finite() {
                return Err(ATOM_BADARITH);
            }
            Ok(alloc_float_gc(env, res))
        }
        Opcode::BDiv => eval_heap_bigint_op(env, |h| bigint_div(h, lhs, rhs), ATOM_BADARITH),
        Opcode::BRem => eval_heap_bigint_op(env, |h| bigint_rem(h, lhs, rhs), ATOM_BADARITH),
        Opcode::BBand => eval_heap_bigint_op(env, |h| bigint_band(h, lhs, rhs), ATOM_BADARITH),
        Opcode::BBor => eval_heap_bigint_op(env, |h| bigint_bor(h, lhs, rhs), ATOM_BADARITH),
        Opcode::BBxor => eval_heap_bigint_op(env, |h| bigint_bxor(h, lhs, rhs), ATOM_BADARITH),
        Opcode::BBsl => eval_heap_bigint_op(env, |h| bigint_bsl(h, lhs, rhs), ATOM_BADARITH),
        Opcode::BBsr => eval_heap_bigint_op(env, |h| bigint_bsr(h, lhs, rhs), ATOM_BADARITH),
        _ => Err(ATOM_BADARITH),
    }
}

fn try_eval_small_bsl_fast(a: i64, shift: i64) -> Option<RawWord> {
    if a == 0 || shift == 0 {
        return Some(RawWord::small(a));
    }
    if shift < 0 {
        let rsh = shift.checked_neg()?;
        if rsh >= 61 {
            return Some(RawWord::small(if a < 0 { -1 } else { 0 }));
        }
        return Some(RawWord::small(a >> (rsh as u32)));
    }
    if shift >= 61 {
        return None;
    }
    let shifted = (a as i128) << (shift as u32);
    if shifted >= (SMALL_MIN as i128) && shifted <= (SMALL_MAX as i128) {
        Some(RawWord::small(shifted as i64))
    } else {
        None
    }
}

pub fn eval_body_unop(
    env: &mut InterpTurnEnv<'_, '_>,
    code: Opcode,
    arg: RawWord,
) -> Result<RawWord, u32> {
    match code {
        Opcode::BNeg => {
            if let Some(i) = arg.as_small()
                && let Some(w) = RawWord::try_from_i64(i.wrapping_neg())
            {
                return Ok(w);
            }
            if is_int_word(env.heap, arg) {
                return eval_heap_bigint_op(env, |h| bigint_neg(h, arg), ATOM_BADARITH);
            }
            let Some(f) = read_exact_f64(env.heap, arg) else {
                return Err(ATOM_BADARITH);
            };
            Ok(alloc_float_gc(env, -f))
        }
        Opcode::BBnot => {
            if let Some(i) = arg.as_small() {
                return Ok(RawWord::small(!i));
            }
            eval_heap_bigint_op(env, |h| bigint_bnot(h, arg), ATOM_BADARITH)
        }
        _ => Err(ATOM_BADARITH),
    }
}

/// Failure returned when invoking a `CoreBifRegistry` slot.
pub enum CoreBifFailure {
    Fast(BifErr, RawWord),
    Cold {
        class_atom: u32,
        reason: RawWord,
        is_nif_error: bool,
    },
    /// The BIF continues in later slices, across turns where its caller can
    /// park it (OTP's `BIF_TRAP`).
    Yield(Box<YieldingBif>),
    /// A dirty NIF job is running for this call: park, then re-run the call.
    /// Only a NIF stub (`nif_start`) reaches a dirty NIF.
    AwaitDirty,
    /// The BIF continues as a call to an Erlang function that returns to its
    /// caller (OTP's `BIF_TRAP` to an export).
    Trap(Box<BifTrap>),
    /// The BIF ran and declined its arguments to its module's Erlang definition
    /// ([`decline_call`](dreamvm_core_bif::yielding::decline_call)). The call goes on
    /// in that definition without running the BIF again.
    Declined,
}

/// The Erlang call a trapping BIF continues as.
pub struct BifTrap {
    /// `{Module, Function, Arity}` atoms of the export.
    mfa: (u32, u32, u8),
    /// Its arguments.
    args: dreamvm_core_heap::ProcWordVec,
}

/// Marker stored in [`dreamvm_core_actor::ParkedBif::work`] while an export
/// trap waits for its target module to autoload or finish `on_load`.
struct ParkedExportTrap;

impl dreamvm_core_actor::ParkedWork for ParkedExportTrap {}

/// Marker stored in [`dreamvm_core_actor::ParkedBif::work`] while a call its BIF
/// declined waits for the module with its Erlang definition to load or finish
/// `on_load`.
struct ParkedDeclinedCall;

impl dreamvm_core_actor::ParkedWork for ParkedDeclinedCall {}

/// Whether a call that ended the turn with `out` runs again from its instruction, which
/// must then find its registers and stack as they were. A call parked in
/// [`dreamvm_core_actor::ParkedBif`] resumes from there instead.
fn trap_reruns_call(env: &InterpTurnEnv<'_, '_>, out: &TurnOutcome) -> bool {
    out.kind == dreamvm_core_actor::TurnKind::Trap
        && dreamvm_core_code::unpack_halt_trap_payload(out.payload).is_none()
        && !has_parked_bif(env)
}

fn has_parked_bif(env: &InterpTurnEnv<'_, '_>) -> bool {
    env.cold_suspended
        .as_ref()
        .is_some_and(|cold| cold.parked_bif.is_some())
}

/// Parks a call that waits for a module to load, with `work` telling
/// [`resume_parked_bif`] how it goes on.
fn park_waiting_call(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    mfa: (u32, u32, u8),
    is_tail: bool,
    args: dreamvm_core_heap::ProcWordVec,
    work: Box<dyn dreamvm_core_actor::ParkedWork>,
) {
    ensure_cold_state(env.cold_suspended).parked_bif = Some(dreamvm_core_actor::ParkedBif {
        work,
        args,
        roots: dreamvm_core_heap::ProcWordVec::new_in(dreamvm_core_heap::OriginAlloc::new()),
        mfa,
        trap_mfa: mfa,
        call_pc: pc as u32,
        is_tail,
        charges_return: false,
        collect_first: false,
    });
}

/// A yielding BIF's work, as [`dreamvm_core_actor::ParkedBif::work`] stores it.
struct ParkedSlices(Box<dyn dreamvm_core_bif::yielding::CoreYieldingBif>);

impl dreamvm_core_actor::ParkedWork for ParkedSlices {
    fn visit_roots(&mut self, visit: &mut dyn FnMut(&mut RawWord)) {
        self.0.visit_roots(visit);
    }
}

/// Continues a BIF call at `pc` as its trap: a call through the export, so
/// call trace and `save_calls` see it, that returns to the BIF's caller.
fn trap_to_export(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    trap: BifTrap,
    is_tail: bool,
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    let mfa = trap.mfa;
    let (m, f, a) = mfa;
    env.reserve_x_regs(trap.args.len());
    env.regs[..trap.args.len()].copy_from_slice(&trap.args);
    match dispatch_mfa_dynamic_with_kernel(env, pc, reds, m, f, a, is_tail, kctx) {
        // The target can have parked itself, as a BIF that declined does.
        Err(out) if out.kind == dreamvm_core_actor::TurnKind::Trap && !has_parked_bif(env) => {
            park_waiting_call(env, pc, mfa, is_tail, trap.args, Box::new(ParkedExportTrap));
            Err(out)
        }
        other => other,
    }
}

impl core::fmt::Debug for CoreBifFailure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Fast(err, culprit) => f.debug_tuple("Fast").field(err).field(culprit).finish(),
            Self::Cold {
                class_atom,
                reason,
                is_nif_error,
            } => f
                .debug_struct("Cold")
                .field("class_atom", class_atom)
                .field("reason", reason)
                .field("is_nif_error", is_nif_error)
                .finish(),
            Self::Yield(bif) => f
                .debug_struct("Yield")
                .field("roots", &bif.roots.len())
                .finish(),
            Self::AwaitDirty => f.write_str("AwaitDirty"),
            Self::Trap(trap) => f.debug_tuple("Trap").field(&trap.mfa).finish(),
            Self::Declined => f.write_str("Declined"),
        }
    }
}

/// A BIF call whose work continues in bounded slices.
///
/// Its words stay valid across collections: every collection that runs while
/// the call is in flight updates `args`, `roots` and the words `work` holds.
pub struct YieldingBif {
    work: Box<dyn dreamvm_core_bif::yielding::CoreYieldingBif>,
    /// The call's arguments, for its exception's error info.
    args: dreamvm_core_heap::ProcWordVec,
    /// The words `work` keeps between slices outside itself.
    roots: dreamvm_core_heap::ProcWordVec,
}

impl YieldingBif {
    fn visit_roots(&mut self, visit: &mut dyn FnMut(&mut RawWord)) {
        self.args.iter_mut().for_each(&mut *visit);
        self.roots.iter_mut().for_each(&mut *visit);
        self.work.visit_roots(visit);
    }

    /// Collects `ov` into the heap with this call's words and `extra` rooted.
    fn collect_overflow(
        &mut self,
        env: &mut InterpTurnEnv<'_, '_>,
        ov: &dreamvm_core_heap::OverflowScratch,
        extra: Option<&mut RawWord>,
    ) {
        let base = env.saved_words.len();
        self.visit_roots(&mut |word| env.saved_words.push(*word));
        if let Some(w) = extra.as_deref() {
            env.saved_words.push(*w);
        }
        gc_turn_roots(env, Some(ov), 0);
        let mut at = base;
        let mut restore = |word: &mut RawWord| {
            *word = env.saved_words[at];
            at += 1;
        };
        self.visit_roots(&mut restore);
        if let Some(w) = extra {
            restore(w);
        }
        env.saved_words.truncate(base);
    }

    /// A shrinking full sweep after the work is done: of this call's words, only the
    /// arguments and `result` stay alive.
    fn collect_finished(&mut self, env: &mut InterpTurnEnv<'_, '_>, result: &mut RawWord) {
        let base = env.saved_words.len();
        env.saved_words.push(*result);
        env.saved_words.extend_from_slice(&self.args);
        gc_turn_roots_full(env, 0, true);
        *result = env.saved_words[base];
        self.args.copy_from_slice(&env.saved_words[base + 1..]);
        env.saved_words.truncate(base);
    }
}

fn cold_failure(
    class: dreamvm_core_bif::yielding::ExcClass,
    reason: RawWord,
    is_nif_error: bool,
) -> CoreBifFailure {
    use dreamvm_core_bif::yielding::ExcClass;
    let class_atom = match class {
        ExcClass::Error => ATOM_ERROR,
        ExcClass::Exit => ATOM_EXIT,
        ExcClass::Throw => ATOM_THROW,
    };
    CoreBifFailure::Cold {
        class_atom,
        reason,
        is_nif_error,
    }
}

#[derive(Clone, Copy)]
struct RealTurnBifState {
    active: bool,
    suspended_for_guard: bool,
    has_last_slot: bool,
    last_counted_overrun: bool,
    tick: u32,
    last_slot: u32,
    pending_extra_reds: u32,
}

impl RealTurnBifState {
    const INACTIVE: Self = Self {
        active: false,
        suspended_for_guard: false,
        has_last_slot: false,
        last_counted_overrun: false,
        tick: 0,
        last_slot: 0,
        pending_extra_reds: 0,
    };
}

thread_local! {
    /// Combined per-thread BIF turn sampling + pending extra-reduction state in a single
    /// inline `Cell` so hot BIF calls avoid touching separate TLS slots.
    static REAL_TURN_BIF_STATE: core::cell::Cell<RealTurnBifState> =
        const { core::cell::Cell::new(RealTurnBifState::INACTIVE) };
}

/// Safe hardware/monotonic clock for sampled `RealDriver` BIF calibration (`#![forbid(unsafe_code)]`).
///
/// Uses per-thread CPU time (`ClockId::ThreadCPUTime`) on Unix so OS context-switch preemption
/// never inflates BIF cost estimates, and monotonic elapsed nanoseconds off Unix.
#[inline]
#[must_use]
pub fn sample_bif_cpu_clock_ns() -> u64 {
    #[cfg(unix)]
    {
        let ts = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
        (ts.tv_sec.max(0) as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.tv_nsec.max(0) as u64)
    }
    #[cfg(not(unix))]
    {
        dreamvm_core_heap::clock::core_monotonic_epoch()
            .elapsed()
            .as_nanos() as u64
    }
}

/// RAII scope activating `RealDriver` adaptive BIF sampling for a single scheduler turn.
///
/// The scope lives in the entering thread's TLS, so the guard is neither `Send` nor `Sync`.
pub struct RealTurnBifGuard {
    prev: RealTurnBifState,
    finished: bool,
    _thread_bound: core::marker::PhantomData<*const ()>,
}

impl RealTurnBifGuard {
    /// Closes the turn sampling scope, returning `(updated_tick, Option<(last_bif_slot, counted_overrun)>)`.
    #[inline]
    pub fn finish(mut self) -> (u32, Option<(usize, bool)>) {
        let cur = REAL_TURN_BIF_STATE.with(|c| {
            let cur = c.get();
            c.set(self.prev);
            cur
        });
        self.finished = true;
        let last = cur
            .has_last_slot
            .then_some((cur.last_slot as usize, cur.last_counted_overrun));
        (cur.tick, last)
    }
}

impl Drop for RealTurnBifGuard {
    fn drop(&mut self) {
        if !self.finished {
            REAL_TURN_BIF_STATE.with(|c| c.set(self.prev));
        }
    }
}

#[inline]
#[must_use]
pub fn enter_real_turn_bif_sampling(initial_tick: u32) -> RealTurnBifGuard {
    let prev = REAL_TURN_BIF_STATE.with(|c| {
        let prev = c.get();
        c.set(RealTurnBifState {
            active: true,
            suspended_for_guard: false,
            has_last_slot: false,
            last_counted_overrun: false,
            tick: initial_tick,
            last_slot: 0,
            pending_extra_reds: 0,
        });
        prev
    });
    RealTurnBifGuard {
        prev,
        finished: false,
        _thread_bound: core::marker::PhantomData,
    }
}

struct GuardBifScope {
    prev_suspended: bool,
}

impl GuardBifScope {
    #[inline(always)]
    fn enter() -> Self {
        let prev_suspended = REAL_TURN_BIF_STATE.with(|c| {
            let mut st = c.get();
            let prev = st.suspended_for_guard;
            if st.active && !prev {
                st.suspended_for_guard = true;
                c.set(st);
            }
            prev
        });
        Self { prev_suspended }
    }
}

impl Drop for GuardBifScope {
    #[inline(always)]
    fn drop(&mut self) {
        REAL_TURN_BIF_STATE.with(|c| {
            let mut st = c.get();
            if st.active && st.suspended_for_guard != self.prev_suspended {
                st.suspended_for_guard = self.prev_suspended;
                c.set(st);
            }
        });
    }
}

#[inline(always)]
fn poll_real_turn_sample_args(slot: usize) -> Option<(u32, fn() -> u64)> {
    REAL_TURN_BIF_STATE.with(|c| {
        let mut st = c.get();
        if !st.active || st.suspended_for_guard {
            return None;
        }
        let tick = st.tick;
        st.tick = tick.wrapping_sub(1);
        st.last_slot = slot as u32;
        st.has_last_slot = true;
        st.last_counted_overrun = false;
        c.set(st);
        Some((tick, sample_bif_cpu_clock_ns as fn() -> u64))
    })
}

#[cold]
#[inline(never)]
fn note_real_turn_sampled_overrun() {
    REAL_TURN_BIF_STATE.with(|c| {
        let mut st = c.get();
        if st.active {
            st.last_counted_overrun = true;
            c.set(st);
        }
    });
}

#[inline(always)]
fn set_pending_bif_extra_reductions(extra: u32) {
    REAL_TURN_BIF_STATE.with(|c| {
        let mut st = c.get();
        st.pending_extra_reds = extra;
        c.set(st);
    });
}

/// Emits a structured `dreamvm::fairness` warning with tailored actionable offloading guidance.
#[cold]
#[inline(never)]
pub fn emit_fairness_warning(w: &dreamvm_core_bif::registry::FairnessWarningNotice) {
    if w.is_rustler_nif {
        tracing::warn!(
            target: "dreamvm::fairness",
            module = w.module,
            function = w.function,
            arity = w.arity,
            base_cost = w.base_cost,
            per_kb_cost = w.per_kb_cost,
            ewma_cpu_us = w.ewma_cpu_us,
            max_cpu_us = w.max_cpu_us,
            overruns = w.overrun_count,
            "native NIF {}:{}/{} routinely costs over 1 ms of CPU per call (ewma={} us, max={} us, overruns={}); annotate with #[rustler::nif(schedule = \"DirtyCpu\")] (or \"DirtyIo\" for blocking I/O)",
            w.module,
            w.function,
            w.arity,
            w.ewma_cpu_us,
            w.max_cpu_us,
            w.overrun_count,
        );
    } else {
        tracing::warn!(
            target: "dreamvm::fairness",
            module = w.module,
            function = w.function,
            arity = w.arity,
            base_cost = w.base_cost,
            per_kb_cost = w.per_kb_cost,
            ewma_cpu_us = w.ewma_cpu_us,
            max_cpu_us = w.max_cpu_us,
            overruns = w.overrun_count,
            "native BIF {}:{}/{} routinely costs over 1 ms of CPU per call (ewma={} us, max={} us, overruns={}); offload to a supervised Async/Thread Service or chunked CoreYieldingBif",
            w.module,
            w.function,
            w.arity,
            w.ewma_cpu_us,
            w.max_cpu_us,
            w.overrun_count,
        );
    }
}

fn eval_core_bif_slot(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    slot: usize,
    args_raw: &mut [RawWord],
) -> Option<Result<RawWord, CoreBifFailure>> {
    eval_core_bif_inner(env, atoms, slot, None, CoreBifSite::Call, args_raw)
}

fn eval_core_bif_snapshot(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    slot: usize,
    snap: &CoreBifRowSnapshot,
    args_raw: &mut [RawWord],
) -> Option<Result<RawWord, CoreBifFailure>> {
    eval_core_bif_inner(env, atoms, slot, Some(snap), CoreBifSite::Call, args_raw)
}

/// Where the general evaluator's BIF call comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CoreBifSite {
    /// An external call, which can park its caller.
    Call,
    /// A `bif` instruction in a function body.
    Body,
    /// A `bif` instruction in a guard.
    Guard,
}

/// Runs the BIF in `slot`, or the row `snap` of it. `None` when it could not run.
fn eval_core_bif_inner(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    slot: usize,
    snap: Option<&CoreBifRowSnapshot>,
    site: CoreBifSite,
    args_raw: &mut [RawWord],
) -> Option<Result<RawWord, CoreBifFailure>> {
    use dreamvm_core_bif::registry::{fallback_ets_registry, fallback_resource_table};
    use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};

    type CoreBifAttempt = Option<(
        (Option<Result<RawWord, CoreBifFailure>>, u32),
        Option<dreamvm_core_heap::OverflowScratch>,
    )>;

    let run_once = |env: &mut InterpTurnEnv<'_, '_>, call_args: &[RawWord]| -> CoreBifAttempt {
        let (ets_ref, res_ref, pt_ref) = match env.code_server {
            Some(cs) => (&cs.ets, &cs.resources, Some(&cs.persistent_terms)),
            None => (fallback_ets_registry(), fallback_resource_table(), None),
        };
        let self_pid = env.self_pid;
        let reductions_remaining = *env.reductions_left;
        let can_suspend_reentrant = site == CoreBifSite::Call && can_nest_native_call(env);
        let schedulers = env.code_server.map_or(1, |cs| {
            cs.schedulers.load(core::sync::atomic::Ordering::Acquire)
        });
        let non_trusted_mask;
        let (sandbox_surface, bif_visibility) = match env.code_server {
            Some(cs) if !cs.is_sandbox_trusted() => {
                non_trusted_mask = cs.bif_visibility_mask();
                (cs.sandbox_surface(), &non_trusted_mask)
            }
            _ => (
                dreamvm_core_bif::SandboxSurface::TrustedNode,
                &dreamvm_core_bif::TRUSTED_BIF_VISIBILITY_MASK,
            ),
        };
        let mut dirty_slot = env
            .cold_suspended
            .as_mut()
            .and_then(|cold| cold.dirty_slot.take());
        let res = env
            .heap
            .with_bif_ctx(|ctx| -> (Option<Result<RawWord, CoreBifFailure>>, u32) {
                let n = call_args.len().min(MAX_ARG);
                let mut small_args = [dreamvm_core_bif::BifVal::nil(); 6];
                let wide_args: Vec<dreamvm_core_bif::BifVal<'_>>;
                let arg_slice: &[dreamvm_core_bif::BifVal<'_>] = if n <= 6 {
                    for i in 0..n {
                        small_args[i] = ctx.brand_raw(call_args[i]);
                    }
                    &small_args[..n]
                } else {
                    wide_args = call_args[..n].iter().map(|&w| ctx.brand_raw(w)).collect();
                    &wide_args
                };
                ctx.reductions_remaining = reductions_remaining;
                ctx.can_park = site == CoreBifSite::Call;
                ctx.can_suspend_reentrant = can_suspend_reentrant;
                ctx.dirty_slot = dirty_slot.take();
                let mut cenv = CoreBifEnv {
                    ctx,
                    meta: dreamvm_core_bif::CoreBifMeta {
                        raise_term: dreamvm_core_bif::yielding::raise_bif_term,
                        self_pid,
                        atoms,
                        ets: ets_ref,
                        resources: res_ref,
                        persistent_terms: pt_ref,
                        regex_cache: env.code_server.map(|cs| &cs.regex_cache),
                        extensions: env
                            .code_server
                            .filter(|_| !snap.is_some_and(|s| s.dylib_gen != 0))
                            .map(|cs| &*cs.extensions),
                        is_dev_leaf: snap.is_some_and(|s| s.dylib_gen != 0),
                        schedulers,
                        sandbox_surface,
                        bif_visibility,
                    },
                    bad_culprit: RawWord::nil(),
                };
                let _active_pid_guard =
                    dreamvm_resources::core_resource::enter_active_actor_pid(self_pid.0);
                let sample_args = poll_real_turn_sample_args(slot);
                let (ret, total_reds, counted_overrun, warn_opt) = match snap {
                    Some(row) => {
                        CoreBifRegistry::call_snapshot(slot, row, &mut cenv, arg_slice, sample_args)
                    }
                    None => CoreBifRegistry::call_adaptive(slot, &mut cenv, arg_slice, sample_args),
                };
                dirty_slot = cenv.ctx.dirty_slot.take();
                if counted_overrun {
                    note_real_turn_sampled_overrun();
                }
                if let Some(w) = warn_opt {
                    emit_fairness_warning(&w);
                }
                if ret.is_cold_outcome() {
                    let Some(cold) = take_pending_cold_outcome() else {
                        return (
                            Some(Err(CoreBifFailure::Fast(BifErr::BadArg, RawWord::nil()))),
                            total_reds,
                        );
                    };
                    match *cold {
                        BifColdOutcome::NotHandled => return (None, 1),
                        BifColdOutcome::AwaitDirty => {
                            return (Some(Err(CoreBifFailure::AwaitDirty)), total_reds);
                        }
                        BifColdOutcome::Trap {
                            module,
                            function,
                            args,
                        } => {
                            let arity = u8::try_from(args.len()).unwrap_or(u8::MAX);
                            return (
                                Some(Err(CoreBifFailure::Trap(Box::new(BifTrap {
                                    mfa: (atoms.intern(module), atoms.intern(function), arity),
                                    args,
                                })))),
                                total_reds,
                            );
                        }
                        BifColdOutcome::Exception {
                            class,
                            reason_raw,
                            is_nif_error,
                        } => {
                            return (
                                Some(Err(cold_failure(class, reason_raw, is_nif_error))),
                                total_reds,
                            );
                        }
                        BifColdOutcome::Yield { work, roots } => {
                            let mut args = dreamvm_core_heap::ProcWordVec::with_capacity_in(
                                call_args.len(),
                                dreamvm_core_heap::OriginAlloc::new(),
                            );
                            args.extend_from_slice(call_args);
                            return (
                                Some(Err(CoreBifFailure::Yield(Box::new(YieldingBif {
                                    work,
                                    args,
                                    roots,
                                })))),
                                total_reds,
                            );
                        }
                    }
                }
                let mapped = match ret.into_result() {
                    Ok(v) => Some(Ok(v.raw(BIF_RAW))),
                    Err(e) => Some(Err(CoreBifFailure::Fast(e, cenv.bad_culprit))),
                };
                (mapped, total_reds)
            });
        if let Some(slot) = dirty_slot {
            ensure_cold_state(env.cold_suspended).dirty_slot = Some(slot);
        }
        res
    };

    let guard_mark =
        |env: &InterpTurnEnv<'_, '_>| (site == CoreBifSite::Guard).then(|| env.heap.young_mark());
    let mut mark = guard_mark(env);
    let mut heap_start = env.heap.young_top;
    let ((res, total_reds), overflow) = if dreamvm_core_heap::quota::has_active_isolate_quota() {
        let (first, tripped, gc_helpful) =
            dreamvm_core_heap::quota::with_provisional_quota_check(|| run_once(env, args_raw));
        let ((res1, reds1), ov1) = first?;
        match res1 {
            // Only a failure can come from the refused allocation; any other outcome has
            // work that must not start twice.
            Some(Err(mut failure @ (CoreBifFailure::Fast(..) | CoreBifFailure::Cold { .. })))
                if tripped =>
            {
                settle_slow_bif_failure(env, mark, heap_start, ov1, args_raw, &mut failure);
                if gc_helpful {
                    collect_full_with_args(env, args_raw);
                }
                mark = guard_mark(env);
                heap_start = env.heap.young_top;
                run_once(env, args_raw)?
            }
            res1 => ((res1, reds1), ov1),
        }
    } else {
        run_once(env, args_raw)?
    };
    let Some(outcome) = res else {
        clear_bif_call_meta();
        return Some(Err(CoreBifFailure::Declined));
    };
    if total_reds > 1 {
        set_pending_bif_extra_reductions(total_reds - 1);
    }

    match outcome {
        Ok(mut val) => {
            let gc_delayed = env
                .cold_suspended
                .as_ref()
                .is_some_and(|cold| cold.gc_delayed);
            if let Some(ov) = overflow {
                if gc_delayed {
                    env.heap
                        .absorb_overflow(ov, heap_start, core::slice::from_mut(&mut val));
                } else {
                    let base = env.saved_words.len();
                    env.saved_words.extend_from_slice(args_raw);
                    env.saved_words.push(val);
                    gc_turn_roots(env, Some(&ov), 0);
                    val = env.saved_words.pop().unwrap_or(val);
                    args_raw.copy_from_slice(&env.saved_words[base..]);
                    env.saved_words.truncate(base);
                }
            } else if env.heap.needs_gc && !gc_delayed {
                let base = env.saved_words.len();
                env.saved_words.extend_from_slice(args_raw);
                env.saved_words.push(val);
                gc_turn_roots(env, None, 0);
                val = env.saved_words.pop().unwrap_or(val);
                args_raw.copy_from_slice(&env.saved_words[base..]);
                env.saved_words.truncate(base);
            }
            if crate::interp::take_isolate_quota_refusal(env) {
                let _ = val;
                collect_full_with_args(env, args_raw);
                return Some(Err(CoreBifFailure::Fast(
                    BifErr::SystemLimit,
                    RawWord::nil(),
                )));
            }
            if dreamvm_core_heap::quota::has_active_isolate_quota() {
                let over = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                    acct.binary_live_bytes() > acct.quota().max_binary_bytes
                        || acct.total_live_bytes() > acct.quota().max_total_bytes
                })
                .unwrap_or(false);
                if over {
                    let base = env.saved_words.len();
                    env.saved_words.extend_from_slice(args_raw);
                    env.saved_words.push(val);
                    gc_turn_roots_full(env, 0, true);
                    val = env.saved_words.pop().unwrap_or(val);
                    args_raw.copy_from_slice(&env.saved_words[base..]);
                    env.saved_words.truncate(base);
                    let _ = crate::interp::take_isolate_quota_refusal(env);
                    let still_over = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                        if acct.binary_live_bytes() > acct.quota().max_binary_bytes {
                            let _ = acct.enforce_binary_bytes(1);
                            true
                        } else if acct.total_live_bytes() > acct.quota().max_total_bytes {
                            let _ = acct.check_total_bytes(1);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                    if still_over {
                        let _ = val;
                        collect_full_with_args(env, args_raw);
                        return Some(Err(CoreBifFailure::Fast(
                            BifErr::SystemLimit,
                            RawWord::nil(),
                        )));
                    }
                }
            }
            Some(Ok(val))
        }
        Err(mut failure) => {
            let refused =
                settle_slow_bif_failure(env, mark, heap_start, overflow, args_raw, &mut failure);
            if refused && matches!(failure, CoreBifFailure::Yield(_) | CoreBifFailure::Trap(_)) {
                collect_full_with_args(env, args_raw);
                failure = CoreBifFailure::Fast(BifErr::SystemLimit, RawWord::nil());
            } else if refused {
                // The failure itself is not the refusal: keep it on the process for the
                // settlement of the call or instruction, which raises it ahead of the failure.
                ensure_cold_state(env.cold_suspended).isolate_quota_refused = true;
            }
            Some(Err(failure))
        }
    }
}

/// A shrinking full sweep that keeps a call's arguments, for memory a quota refused.
#[cold]
fn collect_full_with_args(env: &mut InterpTurnEnv<'_, '_>, args: &mut [RawWord]) {
    let base = env.saved_words.len();
    env.saved_words.extend_from_slice(args);
    gc_turn_roots_full(env, 0, true);
    args.copy_from_slice(&env.saved_words[base..]);
    env.saved_words.truncate(base);
    let _ = crate::interp::take_isolate_quota_refusal(env);
}

/// Settles the allocations of a BIF the general evaluator ended without a value, and
/// returns whether a memory quota refused the collection. A failed guard BIF, which has a
/// `guard_mark` from before the call, keeps none; yielded work still runs, so it keeps its
/// words.
fn settle_slow_bif_failure(
    env: &mut InterpTurnEnv<'_, '_>,
    guard_mark: Option<dreamvm_core_heap::region::YoungMark>,
    heap_start: usize,
    overflow: Option<dreamvm_core_heap::OverflowScratch>,
    args: &mut [RawWord],
    failure: &mut CoreBifFailure,
) -> bool {
    if let Some(mark) = guard_mark
        && !matches!(failure, CoreBifFailure::Yield(_))
    {
        env.heap.rewind_young(mark);
        return false;
    }
    settle_failed_bif_overflow(env, heap_start, overflow, args, failure)
}

/// Reductions beyond the first billed by the BIF call that just completed (`0` TLS writes when `0`).
#[inline(always)]
pub fn take_bif_extra_reductions() -> u32 {
    REAL_TURN_BIF_STATE.with(|c| {
        let mut st = c.get();
        let extra = st.pending_extra_reds;
        if extra != 0 {
            st.pending_extra_reds = 0;
            c.set(st);
        }
        extra
    })
}

/// Charges only the reductions beyond the call's base one, for call sites whose base
/// reduction is free (a guard BIF). Past the slice the rest is overdraft on `cold`.
#[inline(always)]
pub fn charge_bif_extra_reductions(
    reds: &mut u32,
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
) {
    let extra = take_bif_extra_reductions();
    if extra != 0 {
        bill_reductions(reds, cold, u64::from(extra));
    }
}

/// Takes `amount` reductions from the turn's balance `reds`. Past the end of the
/// slice the rest is overdraft on `cold`, as OTP's `BUMP_REDS` drives `fcalls`
/// negative.
fn bill_reductions(
    reds: &mut u32,
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    amount: u64,
) {
    let from_slice = amount.min(u64::from(*reds));
    *reds -= from_slice as u32;
    if amount > from_slice {
        let cold = ensure_cold_state(cold);
        cold.reductions_overdraft = cold
            .reductions_overdraft
            .saturating_add(amount - from_slice);
    }
}

/// Charges the BIF call that just returned to the turn's `reds`: its base/adaptive
/// reductions plus any `BifCtx.extra_reds`. Past the end of the slice the rest is
/// overdraft on `cold`, as OTP's `BUMP_REDS` drives `fcalls` negative.
#[inline(always)]
pub fn charge_bif_call(
    reds: &mut u32,
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
) {
    let total = 1u32.saturating_add(take_bif_extra_reductions());
    bill_reductions(reds, cold, u64::from(total));
}

/// How a core BIF called without the full interpreter frame ended.
///
/// Every outcome but [`Self::Skip`] means the BIF ran: the caller settles that
/// outcome and never calls the BIF again, since its side effects already happened.
pub enum FastJitBifOutcome {
    Ok(RawWord),
    /// The call spilled into `OverflowScratch` or set `needs_gc`, so the caller
    /// runs a collection (or absorbs when `gc_delayed`) with the result rooted.
    Collect(RawWord, usize, Option<dreamvm_core_heap::OverflowScratch>),
    /// The call ended without a value. The allocations of a failed guard BIF and of
    /// one that declined are already rolled back.
    Failed(CoreBifFailure, Option<dreamvm_core_heap::OverflowScratch>),
    /// The BIF did not run; the general call path takes the call.
    Skip,
}

/// What a fast call may do besides returning a value.
enum FastBifSite<'a> {
    /// An external call, which can park its caller: carries the caller's cached
    /// dirty-job slot in and out, and its remaining reductions.
    Call {
        dirty_slot: &'a mut Option<std::sync::Arc<dyn core::any::Any + Send + Sync>>,
        reductions_left: u32,
    },
    /// A `bif` instruction in a function body, or a tracer callback.
    Inline,
    /// A `bif` instruction in a guard.
    Guard,
}

/// Runs the external call of a core BIF directly on `heap`. The caller has checked
/// `!bif_slot_parks_caller(slot)`.
///
/// The BIF may start a dirty job and trap or park on it, as on the general call
/// path; [`finish_jit_core_bif_failure`] then parks the caller. `dirty_slot` is the
/// process's cached job slot (`ColdSuspendedState::dirty_slot`), which the caller
/// takes out for the call and puts back.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn try_eval_jit_core_bif_non_parking(
    heap: &mut RegionOwner,
    self_pid: RawWord,
    atoms: &AtomTable,
    code_server: Option<&CodeServer>,
    slot: usize,
    dirty_slot: &mut Option<std::sync::Arc<dyn core::any::Any + Send + Sync>>,
    reductions_left: u32,
    args_raw: &[RawWord],
) -> FastJitBifOutcome {
    debug_assert!(!CoreBifRegistry::parks_caller(slot));
    try_eval_core_bif_fast_inner(
        heap,
        self_pid,
        atoms,
        code_server,
        slot,
        None,
        true,
        FastBifSite::Call {
            dirty_slot,
            reductions_left,
        },
        args_raw,
    )
}

/// Runs the core BIF of a `bif` instruction directly on `heap`, whose `young_top` the
/// caller has synchronized. The caller has checked `!bif_slot_parks_caller(slot)`.
///
/// In a guard the BIF runs outside the turn's BIF sampling, and a failure rolls back
/// what it allocated. The BIF cannot park its caller from here.
#[inline]
pub fn try_eval_jit_core_bif_site_fast(
    heap: &mut RegionOwner,
    self_pid: RawWord,
    atoms: &AtomTable,
    code_server: Option<&CodeServer>,
    slot: usize,
    is_guard: bool,
    args_raw: &[RawWord],
) -> FastJitBifOutcome {
    debug_assert!(!CoreBifRegistry::parks_caller(slot));
    if !is_guard {
        return try_eval_core_bif_fast_inner(
            heap,
            self_pid,
            atoms,
            code_server,
            slot,
            None,
            true,
            FastBifSite::Inline,
            args_raw,
        );
    }
    let _guard_scope = GuardBifScope::enter();
    try_eval_core_bif_fast_inner(
        heap,
        self_pid,
        atoms,
        code_server,
        slot,
        None,
        true,
        FastBifSite::Guard,
        args_raw,
    )
}

/// Runs a previously captured non-reentrant [`CoreBifRowSnapshot`] directly on `heap`
/// without re-reading `DEV_BIF_TABLE` (used by synchronous tracer-module callbacks).
#[inline]
pub(crate) fn try_eval_core_bif_snapshot_fast(
    heap: &mut RegionOwner,
    self_pid: RawWord,
    atoms: &AtomTable,
    code_server: Option<&CodeServer>,
    slot: usize,
    snap: &CoreBifRowSnapshot,
    args_raw: &[RawWord],
) -> FastJitBifOutcome {
    if snap.reentrant.is_some() {
        return FastJitBifOutcome::Skip;
    }
    try_eval_core_bif_fast_inner(
        heap,
        self_pid,
        atoms,
        code_server,
        slot,
        Some(snap),
        false,
        FastBifSite::Inline,
        args_raw,
    )
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn try_eval_core_bif_fast_inner(
    heap: &mut RegionOwner,
    self_pid: RawWord,
    atoms: &AtomTable,
    code_server: Option<&CodeServer>,
    slot: usize,
    snap: Option<&CoreBifRowSnapshot>,
    known_non_parking: bool,
    mut site: FastBifSite<'_>,
    args_raw: &[RawWord],
) -> FastJitBifOutcome {
    use dreamvm_core_bif::registry::{fallback_ets_registry, fallback_resource_table};
    use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};

    if dreamvm_core_heap::quota::has_active_isolate_quota() {
        return FastJitBifOutcome::Skip;
    }
    // Parking, reentrant and dynamic dev slots need a row snapshot, which the general
    // call path takes. Snapshot calls allow non-reentrant dynamic dev rows (already
    // snapshotted) while still rejecting static parking slots.
    let skip_for_parking = if known_non_parking {
        false
    } else {
        match snap {
            Some(_) => {
                !CoreBifRegistry::is_dynamic_dev_slot(slot) && CoreBifRegistry::parks_caller(slot)
            }
            None => CoreBifRegistry::parks_caller(slot),
        }
    };
    if args_raw.len() > 6 || skip_for_parking {
        return FastJitBifOutcome::Skip;
    }
    if args_raw.len() == 1 && read_mctx_fields(heap, args_raw[0]).is_some() {
        return FastJitBifOutcome::Skip;
    }
    let (ets_ref, res_ref, pt_ref) = match code_server {
        Some(cs) => (&cs.ets, &cs.resources, Some(&cs.persistent_terms)),
        None => (fallback_ets_registry(), fallback_resource_table(), None),
    };
    if let Some(cs) = code_server
        && !cs.is_bif_slot_allowed(slot)
    {
        return FastJitBifOutcome::Skip;
    }
    let mark = heap.young_mark();
    let heap_start = heap.young_top;
    let non_trusted_mask;
    let (sandbox_surface, bif_visibility) = match code_server {
        Some(cs) if !cs.is_sandbox_trusted() => {
            non_trusted_mask = cs.bif_visibility_mask();
            (cs.sandbox_surface(), &non_trusted_mask)
        }
        _ => (
            dreamvm_core_bif::SandboxSurface::TrustedNode,
            &dreamvm_core_bif::TRUSTED_BIF_VISIBILITY_MASK,
        ),
    };
    let Some(((res, total_reds), overflow)) =
        heap.with_bif_ctx(|ctx| -> (Option<Result<RawWord, CoreBifFailure>>, u32) {
            let n = args_raw.len();
            let mut small_args = [dreamvm_core_bif::BifVal::nil(); 6];
            for i in 0..n {
                small_args[i] = ctx.brand_raw(args_raw[i]);
            }
            match &mut site {
                FastBifSite::Call {
                    dirty_slot,
                    reductions_left,
                } => {
                    ctx.reductions_remaining = *reductions_left;
                    ctx.dirty_slot = dirty_slot.take();
                }
                FastBifSite::Inline | FastBifSite::Guard => ctx.can_park = false,
            }
            let mut cenv = CoreBifEnv {
                ctx,
                meta: dreamvm_core_bif::CoreBifMeta {
                    raise_term: dreamvm_core_bif::yielding::raise_bif_term,
                    self_pid,
                    atoms,
                    ets: ets_ref,
                    resources: res_ref,
                    persistent_terms: pt_ref,
                    regex_cache: code_server.map(|cs| &cs.regex_cache),
                    extensions: code_server
                        .filter(|_| !snap.is_some_and(|s| s.dylib_gen != 0))
                        .map(|cs| &*cs.extensions),
                    is_dev_leaf: snap.is_some_and(|s| s.dylib_gen != 0),
                    schedulers: code_server.map_or(1, |cs| {
                        cs.schedulers.load(core::sync::atomic::Ordering::Acquire)
                    }),
                    sandbox_surface,
                    bif_visibility,
                },
                bad_culprit: RawWord::nil(),
            };
            let _active_pid_guard =
                dreamvm_resources::core_resource::enter_active_actor_pid(self_pid.0);
            let sample_args = poll_real_turn_sample_args(slot);
            let (ret, total_reds, counted_overrun, warn_opt) = match snap {
                Some(row) => CoreBifRegistry::call_snapshot(
                    slot,
                    row,
                    &mut cenv,
                    &small_args[..n],
                    sample_args,
                ),
                None => {
                    CoreBifRegistry::call_adaptive(slot, &mut cenv, &small_args[..n], sample_args)
                }
            };
            if let FastBifSite::Call { dirty_slot, .. } = &mut site {
                **dirty_slot = cenv.ctx.dirty_slot.take();
            }
            if counted_overrun {
                note_real_turn_sampled_overrun();
            }
            if let Some(w) = warn_opt {
                emit_fairness_warning(&w);
            }
            if ret.is_cold_outcome() {
                let Some(cold) = take_pending_cold_outcome() else {
                    return (
                        Some(Err(CoreBifFailure::Fast(BifErr::BadArg, RawWord::nil()))),
                        total_reds,
                    );
                };
                let failure = match *cold {
                    BifColdOutcome::NotHandled => return (None, 1),
                    BifColdOutcome::AwaitDirty => CoreBifFailure::AwaitDirty,
                    BifColdOutcome::Exception {
                        class,
                        reason_raw,
                        is_nif_error,
                    } => cold_failure(class, reason_raw, is_nif_error),
                    BifColdOutcome::Yield { work, roots } => {
                        let mut args = dreamvm_core_heap::ProcWordVec::with_capacity_in(
                            args_raw.len(),
                            dreamvm_core_heap::OriginAlloc::new(),
                        );
                        args.extend_from_slice(args_raw);
                        CoreBifFailure::Yield(Box::new(YieldingBif { work, args, roots }))
                    }
                    BifColdOutcome::Trap {
                        module,
                        function,
                        args,
                    } => {
                        let arity = u8::try_from(args.len()).unwrap_or(u8::MAX);
                        CoreBifFailure::Trap(Box::new(BifTrap {
                            mfa: (atoms.intern(module), atoms.intern(function), arity),
                            args,
                        }))
                    }
                };
                return (Some(Err(failure)), total_reds);
            }
            let mapped = match ret.into_result() {
                Ok(v) => Some(Ok(v.raw(BIF_RAW))),
                Err(e) => Some(Err(CoreBifFailure::Fast(e, cenv.bad_culprit))),
            };
            (mapped, total_reds)
        })
    else {
        return FastJitBifOutcome::Skip;
    };
    let Some(outcome) = res else {
        clear_bif_call_meta();
        heap.rewind_young(mark);
        return FastJitBifOutcome::Failed(CoreBifFailure::Declined, None);
    };
    // A failed guard BIF bills nothing, leaves no `error_info` and keeps no allocation.
    // Yielded work still runs, so it keeps its words.
    let outcome = match outcome {
        Err(failure)
            if matches!(site, FastBifSite::Guard)
                && !matches!(failure, CoreBifFailure::Yield(_)) =>
        {
            clear_bif_call_meta();
            heap.rewind_young(mark);
            return FastJitBifOutcome::Failed(failure, None);
        }
        other => other,
    };
    if total_reds > 1 {
        set_pending_bif_extra_reductions(total_reds - 1);
    }
    match (outcome, overflow) {
        (Ok(val), Some(ov)) => FastJitBifOutcome::Collect(val, heap_start, Some(ov)),
        (Ok(val), None) if heap.needs_gc => FastJitBifOutcome::Collect(val, heap_start, None),
        (Ok(val), None) => FastJitBifOutcome::Ok(val),
        (Err(fail), ov) => FastJitBifOutcome::Failed(fail, ov),
    }
}

/// Moves the words a call that did not return left in overflow scratch into the heap,
/// updating the call's arguments and the words `failure` holds. `heap_start` is
/// `young_top` from before the call. Returns whether a memory quota refused the collection.
fn settle_failed_bif_overflow(
    env: &mut InterpTurnEnv<'_, '_>,
    heap_start: usize,
    overflow: Option<dreamvm_core_heap::OverflowScratch>,
    args: &mut [RawWord],
    failure: &mut CoreBifFailure,
) -> bool {
    fn visit_words(failure: &mut CoreBifFailure, visit: &mut dyn FnMut(&mut RawWord)) {
        match failure {
            CoreBifFailure::Fast(_, word) | CoreBifFailure::Cold { reason: word, .. } => {
                visit(word);
            }
            CoreBifFailure::Yield(bif) => bif.visit_roots(visit),
            CoreBifFailure::Trap(trap) => trap.args.iter_mut().for_each(visit),
            CoreBifFailure::AwaitDirty | CoreBifFailure::Declined => {}
        }
    }
    let Some(ov) = overflow else {
        return false;
    };
    let base = env.saved_words.len();
    env.saved_words.extend_from_slice(args);
    visit_words(failure, &mut |word| env.saved_words.push(*word));
    if env
        .cold_suspended
        .as_ref()
        .is_some_and(|cold| cold.gc_delayed)
    {
        env.heap
            .absorb_overflow(ov, heap_start, &mut env.saved_words[base..]);
    } else {
        gc_turn_roots(env, Some(&ov), 0);
    }
    let words = base + args.len();
    args.copy_from_slice(&env.saved_words[base..words]);
    let mut moved = env.saved_words[words..].iter();
    visit_words(failure, &mut |word| {
        if let Some(&to) = moved.next() {
            *word = to;
        }
    });
    env.saved_words.truncate(base);
    crate::interp::take_isolate_quota_refusal(env)
}

/// Settles an external call the fast evaluator ended without a value: raises its
/// exception, or parks or continues a call that yielded, trapped, declined or waits on
/// a dirty job. `env` must be synchronized with the calling actor, whose argument registers
/// still hold the call's `arity <= 6` arguments; `heap_start` is `young_top` from
/// before the call.
#[allow(clippy::too_many_arguments)]
pub fn finish_jit_core_bif_failure(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    pc: usize,
    mfa: (u32, u32, u8),
    is_tail: bool,
    heap_start: usize,
    mut failure: CoreBifFailure,
    overflow: Option<dreamvm_core_heap::OverflowScratch>,
) -> Result<Option<usize>, TurnOutcome> {
    let (module, function, arity) = mfa;
    debug_assert!(
        arity <= 6,
        "the fast JIT path declines calls wider than six"
    );
    let arity_u = usize::from(arity).min(6);
    let mut args = [RawWord::nil(); 6];
    args[..arity_u].copy_from_slice(&env.regs[..arity_u]);
    let args = &mut args[..arity_u];
    if settle_failed_bif_overflow(env, heap_start, overflow, args, &mut failure) {
        ensure_cold_state(env.cold_suspended).isolate_quota_refused = true;
    }
    save_call(
        env,
        dreamvm_core_actor::SavedCall::Export {
            module,
            function,
            arity,
        },
    );
    let mut reds = *env.reductions_left;
    let res = finish_dispatched_core_bif_result(
        env,
        pc,
        &mut reds,
        mfa,
        is_tail,
        args,
        arity_u,
        Err(failure),
        None,
        kctx,
    );
    if res.is_ok() {
        *env.reductions_left = reds;
    }
    res
}

/// How a `bif` instruction ended, in the interpreter and in native code.
pub enum BifSiteOutcome {
    Value(RawWord),
    /// The guard failed: the process goes on at the site's `fail_pc`.
    GuardFailed,
    /// The exception handler's pc, or how the turn ended.
    Unwound(Result<usize, TurnOutcome>),
}

/// Settles a `bif` instruction whose BIF the fast evaluator ended without a value.
/// `heap_start` is `young_top` from before the call.
pub fn finish_jit_core_bif_site_failure(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    site: &BifSiteDesc,
    heap_start: usize,
    mut failure: CoreBifFailure,
    overflow: Option<dreamvm_core_heap::OverflowScratch>,
) -> BifSiteOutcome {
    if settle_failed_bif_overflow(env, heap_start, overflow, &mut [], &mut failure) {
        ensure_cold_state(env.cold_suspended).isolate_quota_refused = true;
    }
    settle_bif_site(env, pc, site, Err(failure))
}

/// Settles what the BIF of a `bif` instruction returned.
#[inline]
fn settle_bif_site(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    site: &BifSiteDesc,
    result: Result<RawWord, CoreBifFailure>,
) -> BifSiteOutcome {
    // The instruction cannot give up the turn, so it finishes any yielding work here.
    let val = match finish_yielding_inline(env, result) {
        Ok(val) => val,
        Err(failure) => return fail_bif_site(env, pc, site, failure),
    };
    charge_bif_extra_reductions(env.reductions_left, env.cold_suspended);
    let _ = dreamvm_core_bif::registry::take_error_cause();
    match settle_bif_site_collections(env, pc) {
        Some(unwound) => unwound,
        None => BifSiteOutcome::Value(val),
    }
}

/// Settles what the collections of a `bif` instruction's call left: bills their cost, then
/// ends the instruction if one was refused by the isolate's quota or killed the process at
/// its `max_heap_size`. Success and failure settle through here before either branches, so a
/// refusal is neither lost nor deferred past the failure's dispatch.
fn settle_bif_site_collections(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
) -> Option<BifSiteOutcome> {
    if *env.gc_reductions != 0 {
        crate::interp::bill_collections(env.gc_reductions, env.reductions_left, env.cold_suspended);
    }
    if crate::interp::has_isolate_quota_refusal(env) {
        let reds = *env.reductions_left;
        return Some(BifSiteOutcome::Unwound(
            crate::interp::handle_isolate_quota_refusal(env, pc, reds),
        ));
    }
    if exceeds_max_heap_kill(env) {
        *env.pc = pc as u32;
        return Some(BifSiteOutcome::Unwound(Err(TurnOutcome::fault(
            FAULT_MAX_HEAP_KILLED,
        ))));
    }
    None
}

/// Fails the guard, or raises in a function body with the failure's class, reason and
/// `error_info`.
#[cold]
fn fail_bif_site(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    site: &BifSiteDesc,
    failure: CoreBifFailure,
) -> BifSiteOutcome {
    let _ = take_bif_extra_reductions();
    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
        clear_bif_call_meta();
        *env.pc = pc as u32;
        *env.reductions_left = 0;
        return BifSiteOutcome::Unwound(Err(TurnOutcome::YIELD));
    }
    if let Some(unwound) = settle_bif_site_collections(env, pc) {
        clear_bif_call_meta();
        return unwound;
    }
    let is_guard = site.fail_pc != NO_FAIL_PC;
    let failure = match failure {
        CoreBifFailure::Fast(..) | CoreBifFailure::Cold { .. } if is_guard => {
            clear_bif_call_meta();
            return BifSiteOutcome::GuardFailed;
        }
        CoreBifFailure::Fast(..) | CoreBifFailure::Cold { .. } => failure,
        CoreBifFailure::Declined if !is_guard => site_error(ATOM_UNDEF),
        // The instruction keeps the x registers and has no return address, so it can
        // neither continue as a call nor wait. Failing a guard instead would silently
        // pick another clause.
        CoreBifFailure::Declined
        | CoreBifFailure::Trap(_)
        | CoreBifFailure::AwaitDirty
        | CoreBifFailure::Yield(_) => {
            clear_bif_call_meta();
            *env.pc = pc as u32;
            return BifSiteOutcome::Unwound(Err(TurnOutcome::fault(
                dreamvm_core_code::FAULT_BAD_INSN,
            )));
        }
    };
    // Read here, after the collections the call made: those updated the operands.
    let mut args = [RawWord::nil(); 3];
    let args = &mut args[..usize::from(site.arity).min(3)];
    for (arg, &op) in args.iter_mut().zip(&site.args) {
        *arg = read_op16(env.regs, env.saved_words, env.module, op);
    }
    let (reds, arity) = (*env.reductions_left, args.len());
    let raised = raise_core_bif_failure(
        env,
        pc,
        reds,
        failure,
        site.mod_atom,
        site.fun_atom,
        args,
        arity,
    );
    BifSiteOutcome::Unwound(raised)
}

/// `error:Reason` from a `bif` instruction no core BIF ran for.
fn site_error(reason_atom: u32) -> CoreBifFailure {
    dreamvm_core_bif::registry::clear_bif_call_meta();
    CoreBifFailure::Cold {
        class_atom: ATOM_ERROR,
        reason: RawWord::atom(reason_atom),
        is_nif_error: false,
    }
}

fn resolve_public_bif_slot_ic(
    env: &InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
    bif_ic: Option<&BifIC>,
) -> Option<usize> {
    if let Some(ic) = bif_ic {
        match ic.probe_slot() {
            Some(Some(s)) => cached_slot_allowed(env.code_server, s).then_some(s),
            Some(None) => {
                if CoreBifRegistry::has_dev_overrides()
                    && env.code_server.is_some_and(|cs| cs.is_dev_reload_enabled())
                    && let Some(s) =
                        resolve_special_bif_slot(env.code_server, atoms, mod_atom, fun_atom, arity)
                {
                    ic.populate_slot(Some(s));
                    Some(s)
                } else {
                    None
                }
            }
            None => {
                let resolved =
                    resolve_special_bif_slot(env.code_server, atoms, mod_atom, fun_atom, arity);
                ic.populate_slot(resolved);
                resolved
            }
        }
    } else {
        resolve_special_bif_slot(env.code_server, atoms, mod_atom, fun_atom, arity)
    }
}

/// OTP 29 `beam_ssa_bsm` passes live `HDR_MATCH_CTX` (`t_bs_matchable`) directly to
/// `byte_size/1`, `bit_size/1`, `is_binary/1`, and `is_bitstring/1` without `bs_get_tail`.
#[inline]
fn try_eval_mctx_erlang_bif(
    env: &InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
    args_raw: &[RawWord],
) -> Option<RawWord> {
    if arity != 1 {
        return None;
    }
    let &arg0 = args_raw.first()?;
    let (_, bit_off, bit_lim) = read_mctx_fields(env.heap, arg0)?;
    if !is_erlang_atom(atoms, mod_atom) {
        return None;
    }
    let rem_bits = bit_lim.saturating_sub(bit_off);
    atoms
        .with_str(fun_atom, |fname| match fname {
            "byte_size" => Some(RawWord::small(((rem_bits + 7) >> 3) as i64)),
            "bit_size" => Some(RawWord::small(rem_bits as i64)),
            "is_bitstring" => Some(RawWord::atom(ATOM_TRUE)),
            "is_binary" => Some(RawWord::atom(if (rem_bits & 7) == 0 {
                ATOM_TRUE
            } else {
                ATOM_FALSE
            })),
            _ => None,
        })
        .flatten()
}

/// Evaluates an already-resolved public BIF `slot` (including special interpreter-owned
/// `erlang:*` slots `>= BIF_SLOT_ERL_SPECIAL_MIN`), or returns `None` when no BIF ran.
///
/// An external call has ruled out `parks_caller(slot)`.
#[allow(clippy::too_many_arguments)]
fn eval_resolved_public_bif_slot(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
    slot: usize,
    args_raw: &mut [RawWord],
    site: CoreBifSite,
) -> Option<Result<RawWord, CoreBifFailure>> {
    match slot {
        BIF_SLOT_ERL_T2B | BIF_SLOT_ERL_T2IOV => {
            dreamvm_core_bif::registry::clear_bif_call_meta();
            let iovec = slot == BIF_SLOT_ERL_T2IOV;
            Some(eval_term_to_binary_or_iovec(
                env, atoms, arity, args_raw, iovec,
            ))
        }
        BIF_SLOT_ERL_EXTSIZE => {
            dreamvm_core_bif::registry::clear_bif_call_meta();
            Some(
                eval_external_size(env, atoms, arity, args_raw)
                    .map_err(|(e, c)| CoreBifFailure::Fast(e, c)),
            )
        }
        BIF_SLOT_ERL_B2T => {
            dreamvm_core_bif::registry::clear_bif_call_meta();
            Some(eval_binary_to_term_core(env, atoms, arity, args_raw))
        }
        BIF_SLOT_ERL_MAKE_FUN => {
            let include_dev = env.code_server.is_some_and(|cs| cs.is_dev_reload_enabled());
            let raw_slot = CoreBifRegistry::resolve_atoms_checked(
                atoms,
                mod_atom,
                fun_atom,
                arity,
                include_dev,
            )?;
            let made = eval_core_bif_inner(env, atoms, raw_slot, None, site, args_raw)?;
            // `make_fun_3` finds or makes the export entry (`erts_export_get_or_make_stub`).
            if made.is_ok()
                && let (Some(cs), Some(m), Some(f), Some(Ok(a))) = (
                    env.code_server,
                    args_raw[0].as_atom(),
                    args_raw[1].as_atom(),
                    args_raw[2].as_small().map(u8::try_from),
                )
                && CoreBifRegistry::resolve_atoms_checked(atoms, m, f, a, include_dev).is_none()
                && sandbox_allows_mfa(Some(cs), atoms, m, f, a)
            {
                cs.make_export_stub(m, f, a);
            }
            Some(made)
        }
        BIF_SLOT_ERL_DISPLAY => {
            dreamvm_core_bif::registry::clear_bif_call_meta();
            Some(eval_display(env, atoms, args_raw[0]).map_err(|(e, c)| CoreBifFailure::Fast(e, c)))
        }
        BIF_SLOT_TERM_TO_STRING => {
            dreamvm_core_bif::registry::clear_bif_call_meta();
            Some(
                eval_term_to_string(env, atoms, args_raw)
                    .map_err(|(e, c)| CoreBifFailure::Fast(e, c)),
            )
        }
        BIF_SLOT_ERL_ID_TO_LIST => {
            if let Some(text) = format_external_identity(env, atoms, fun_atom, args_raw[0]) {
                dreamvm_core_bif::registry::clear_bif_call_meta();
                return Some(Ok(alloc_ascii_charlist_gc(env, &text)));
            }
            let raw_slot = CoreBifRegistry::resolve_atoms(atoms, mod_atom, fun_atom, arity)?;
            eval_core_bif_inner(env, atoms, raw_slot, None, site, args_raw)
        }
        BIF_SLOT_ERL_BIN2ATOM => {
            if env
                .code_server
                .and_then(|cs| cs.get_active(mod_atom))
                .is_some()
            {
                return None;
            }
            let raw_slot = CoreBifRegistry::resolve_atoms(atoms, mod_atom, fun_atom, arity)?;
            eval_core_bif_inner(env, atoms, raw_slot, None, site, args_raw)
        }
        _ => {
            if site != CoreBifSite::Call
                && is_registry_bif_slot(slot)
                && CoreBifRegistry::parks_caller(slot)
            {
                let include_dev = env.code_server.is_some_and(|cs| cs.is_dev_reload_enabled());
                let snap = CoreBifRegistry::snapshot_slot(slot, include_dev)?;
                if !snap.is_public {
                    return None;
                }
                if snap.reentrant.is_some() {
                    dreamvm_core_bif::registry::clear_bif_call_meta();
                    return Some(Err(CoreBifFailure::Fast(BifErr::BadArg, RawWord::nil())));
                }
                eval_core_bif_inner(env, atoms, slot, Some(&snap), site, args_raw)
            } else {
                eval_core_bif_inner(env, atoms, slot, None, site, args_raw)
            }
        }
    }
}

/// Resolves `(mod_atom, fun_atom, arity)` through `16 B` `BifIC` (`O(1)` atomic load on hit)
/// into `CoreBifRegistry`'s zero-`dyn` static function pointer table (`CORE_BIF_TABLE`), and
/// runs that BIF for a `bif` instruction. `None` when no BIF ran.
fn eval_site_core_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
    args_raw: &mut [RawWord],
    bif_ic: Option<&BifIC>,
    site: CoreBifSite,
) -> Option<Result<RawWord, CoreBifFailure>> {
    // Only clear pending extra reductions here; `CoreBifRegistry::call` clears
    // `BIF_ERROR_CAUSE` and `PENDING_COLD_OUTCOME` directly before dispatch.
    let _ = take_bif_extra_reductions();
    let atoms = env.atoms?;
    if !sandbox_allows_mfa(env.code_server, atoms, mod_atom, fun_atom, arity) {
        return None;
    }
    if let Some(val) = try_eval_mctx_erlang_bif(env, atoms, mod_atom, fun_atom, arity, args_raw) {
        return Some(Ok(val));
    }
    let slot = resolve_public_bif_slot_ic(env, atoms, mod_atom, fun_atom, arity, bif_ic)?;
    eval_resolved_public_bif_slot(env, atoms, mod_atom, fun_atom, arity, slot, args_raw, site)
}

pub fn bif_err_to_reason_word(
    env: &mut InterpTurnEnv<'_, '_>,
    err: BifErr,
    culprit: RawWord,
) -> RawWord {
    match err {
        BifErr::BadMap => alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADMAP), culprit]),
        BifErr::BadKey => alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADKEY), culprit]),
        BifErr::BadArity => RawWord::atom(ATOM_BADARITY),
        BifErr::BadArith => RawWord::atom(ATOM_BADARITH),
        BifErr::SystemLimit => {
            let sys_atom = env
                .atoms
                .map(|a| a.intern("system_limit"))
                .unwrap_or(ATOM_BADARG);
            RawWord::atom(sys_atom)
        }
        BifErr::BadArg => RawWord::atom(ATOM_BADARG),
    }
}

/// Clears any in-flight extra reductions and `error_info` cause in thread-local metadata
/// (`0` writes on the common non-error, `1`-reduction path).
#[inline(always)]
pub fn clear_bif_call_meta() {
    dreamvm_core_bif::registry::clear_bif_call_meta();
    let _ = take_bif_extra_reductions();
}

pub use dreamvm_core_bif::registry::take_error_cause;
pub use dreamvm_core_bif::turn_signals;

/// Takes the native sends a BIF just made for the process
/// ([`dreamvm_core_bif::turn_signals`]) into the turn's events at their place, in
/// order with the process's other signals, or delivers them now when no turn
/// collects events. Every BIF return site calls it; it costs one flag read when the
/// BIF sent nothing.
#[inline(always)]
pub fn take_turn_signals(events: Option<&mut Vec<crate::cluster::KernelTurnEvent>>) {
    if turn_signals::has_pending() {
        queue_turn_signals(events);
    }
}

#[cold]
#[inline(never)]
fn queue_turn_signals(events: Option<&mut Vec<crate::cluster::KernelTurnEvent>>) {
    let signals = turn_signals::take();
    match events {
        Some(events) => events.extend(
            signals
                .into_iter()
                .map(crate::cluster::KernelTurnEvent::Deferred),
        ),
        None => signals.into_iter().for_each(|signal| signal()),
    }
}

/// Evaluates `BBifCall` (`bif0..3` / `gc_bif1..3`) for Erlang guard & core BIFs.
pub fn eval_bif_site_with_kernel(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    site: &BifSiteDesc,
    mut kctx: Option<&mut KernelTurnCtx<'_>>,
) -> BifSiteOutcome {
    let mut args_buf = [RawWord::nil(); 3];
    let arity_u = (site.arity as usize).min(3);
    for (i, slot) in args_buf.iter_mut().enumerate().take(arity_u) {
        *slot = read_op16(env.regs, env.saved_words, env.module, site.args[i]);
    }
    let bif_ic = env.module.bif_ics.get(site.bif_ic_idx as usize);
    let core_res = {
        let _guard_scope = GuardBifScope::enter();
        eval_site_core_bif(
            env,
            site.mod_atom,
            site.fun_atom,
            site.arity,
            &mut args_buf[..arity_u],
            bif_ic,
            if site.fail_pc == NO_FAIL_PC {
                CoreBifSite::Body
            } else {
                CoreBifSite::Guard
            },
        )
    };
    take_turn_signals(kctx.as_deref_mut().map(|k| &mut *k.events));
    let result = core_res
        .unwrap_or_else(|| eval_runtime_bif_site(env, site, args_buf, kctx).map_err(site_error));
    settle_bif_site(env, pc, site, result)
}

/// The runtime's own evaluation of a `bif` instruction without a core BIF. `Err` is the
/// atom of its `error` reason.
fn eval_runtime_bif_site(
    env: &mut InterpTurnEnv<'_, '_>,
    site: &BifSiteDesc,
    args: [RawWord; 3],
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<RawWord, u32> {
    let Some(atoms) = env.atoms else {
        return Err(ATOM_BADARG);
    };
    if !sandbox_allows_mfa(
        env.code_server,
        atoms,
        site.mod_atom,
        site.fun_atom,
        site.arity,
    ) {
        if site.fail_pc == NO_FAIL_PC {
            notify_sandbox_mfa_denied(atoms, site.mod_atom, site.fun_atom, site.arity);
        }
        return Err(ATOM_UNDEF);
    }
    if !is_erlang_atom(atoms, site.mod_atom) {
        let is_unnamed = site.mod_atom == 0 || atoms.with_str(site.mod_atom, |_| ()).is_none();
        return Err(if is_unnamed { ATOM_BADARG } else { ATOM_UNDEF });
    }
    eval_runtime_erlang_bif(env, atoms, site.fun_atom, site.arity, args, kctx)
}

/// The `erlang` functions the runtime evaluates without a core BIF. `Err` is the atom of
/// the `error` reason: `undef` for a function it does not know.
fn eval_runtime_erlang_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    fun_atom: u32,
    arity: u8,
    args: [RawWord; 3],
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<RawWord, u32> {
    let mut inline_fun = [0u8; 64];
    let mut inline_len = 0usize;
    let mut heap_fun: Option<String> = None;
    let found_fun = atoms.with_str(fun_atom, |s| {
        if s.len() <= inline_fun.len() {
            inline_fun[..s.len()].copy_from_slice(s.as_bytes());
            inline_len = s.len();
        } else {
            heap_fun = Some(s.to_owned());
        }
    });
    if found_fun.is_none() {
        return Err(ATOM_BADARG);
    }
    let f_name: &str = match &heap_fun {
        Some(s) => s.as_str(),
        None => core::str::from_utf8(&inline_fun[..inline_len]).unwrap_or(""),
    };

    if f_name == "is_process_alive"
        && arity == 1
        && let Some(kc) = kctx
    {
        return if args[0].as_pid().is_some() {
            Ok(bool_word(kc.dir.is_alive(args[0])))
        } else {
            Err(ATOM_BADARG)
        };
    }

    if f_name == "node" && (arity == 0 || arity == 1) {
        let local_node = kctx
            .map(|kc| kc.dir.local_node_atom())
            .filter(|&a| a != 0)
            .or_else(|| env.atoms.map(|a| a.intern("nonode@nohost")))
            .unwrap_or(0);
        if arity == 0 {
            return Ok(RawWord::atom(local_node));
        }
        let x = args[0];
        if let Some(ext_node_atom) = resolve_external_id_node_atom(env, x) {
            return Ok(RawWord::atom(ext_node_atom));
        }
        if eval_type_test(env.heap, TypeTestKind::Pid, x)
            || eval_type_test(env.heap, TypeTestKind::Port, x)
            || eval_type_test(env.heap, TypeTestKind::Reference, x)
        {
            return Ok(RawWord::atom(local_node));
        }
        return Err(ATOM_BADARG);
    }

    match (f_name, arity) {
        ("is_integer", 3) => eval_is_integer3(env, args[0], args[1], args[2]),
        ("is_record", 1) => Ok(bool_word(read_native_rec_meta(env.heap, args[0]).is_some())),
        ("is_record", 2) => eval_is_record2(env, args[0], args[1]),
        ("is_record", 3) => eval_is_record3(env, args[0], args[1], args[2]),
        ("module_loaded", 1) => eval_module_loaded(env, args[0]),
        ("function_exported", 3) => eval_function_exported(env, args[0], args[1], args[2]),
        _ => eval_erlang_op_bif(env, f_name, arity, args[0], args[1]),
    }
}

fn eval_is_integer3(
    env: &InterpTurnEnv<'_, '_>,
    term: RawWord,
    min_w: RawWord,
    max_w: RawWord,
) -> Result<RawWord, u32> {
    if !is_int_word(env.heap, min_w) || !is_int_word(env.heap, max_w) {
        return Err(ATOM_BADARG);
    }
    if !is_int_word(env.heap, term) {
        return Ok(bool_word(false));
    }
    let ge_min = cmp_terms(env.heap, env.atoms, term, min_w) != Ordering::Less;
    let le_max = ge_min && cmp_terms(env.heap, env.atoms, term, max_w) != Ordering::Greater;
    Ok(bool_word(le_max))
}

fn eval_is_record2(
    env: &InterpTurnEnv<'_, '_>,
    term: RawWord,
    tag_w: RawWord,
) -> Result<RawWord, u32> {
    let Some(tag_atom) = tag_w.as_atom() else {
        return Err(ATOM_BADARG);
    };
    if term.tag() == TAG_TUPLE {
        let matched = env
            .heap
            .with_turn_read(term, |read, bw| {
                read.tuple_element_1based(bw, 1)
                    .is_some_and(|e| e.raw() == RawWord::atom(tag_atom))
            })
            .unwrap_or(false);
        return Ok(bool_word(matched));
    }
    if let Some((_, rec_name, _, _)) = read_native_rec_meta(env.heap, term) {
        return Ok(bool_word(rec_name == tag_atom));
    }
    Ok(bool_word(false))
}

fn eval_is_record3(
    env: &InterpTurnEnv<'_, '_>,
    term: RawWord,
    arg2: RawWord,
    arg3: RawWord,
) -> Result<RawWord, u32> {
    let Some(atom2) = arg2.as_atom() else {
        return Err(ATOM_BADARG);
    };
    if let Some(atom3) = arg3.as_atom() {
        let matched = read_native_rec_meta(env.heap, term)
            .is_some_and(|(m, n, _, _)| m == atom2 && n == atom3);
        return Ok(bool_word(matched));
    }
    // `Size` in `is_record(Term, Tag, Size)` must be a small integer.
    let Some(sz) = arg3.as_small() else {
        return Err(ATOM_BADARG);
    };
    let matched =
        u32::try_from(sz).is_ok_and(|arity| check_tagged_tuple(env.heap, term, arity, atom2));
    Ok(bool_word(matched))
}

fn eval_erlang_op_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    f_name: &str,
    arity: u8,
    a0: RawWord,
    a1: RawWord,
) -> Result<RawWord, u32> {
    match (f_name, arity) {
        ("self", 0) => Ok(env.self_pid),
        ("make_ref", 0) => {
            let ref_id = dreamvm_core_word::alloc_ref_id();
            if env.heap.young_top + 2 > env.heap.young.len() {
                gc_turn_roots(env, None, 2);
            }
            let top = env.heap.young_top;
            env.heap.young[top] = RawWord::local_ref_header();
            env.heap.young[top + 1] = RawWord(ref_id);
            env.heap.young_top = top + 2;
            Ok(RawWord::direct(TAG_BOXED, SPACE_YOUNG, top))
        }
        ("+", 1) => {
            if eval_type_test(env.heap, TypeTestKind::Number, a0) {
                Ok(a0)
            } else {
                Err(ATOM_BADARITH)
            }
        }
        ("-", 1) => eval_body_unop(env, Opcode::BNeg, a0),
        ("bnot", 1) => eval_body_unop(env, Opcode::BBnot, a0),
        ("+", 2) => eval_body_binop(env, Opcode::BAdd, a0, a1),
        ("-", 2) => eval_body_binop(env, Opcode::BSub, a0, a1),
        ("*", 2) => eval_body_binop(env, Opcode::BMul, a0, a1),
        ("div", 2) => eval_body_binop(env, Opcode::BDiv, a0, a1),
        ("rem", 2) => eval_body_binop(env, Opcode::BRem, a0, a1),
        ("band", 2) => eval_body_binop(env, Opcode::BBand, a0, a1),
        ("bor", 2) => eval_body_binop(env, Opcode::BBor, a0, a1),
        ("bxor", 2) => eval_body_binop(env, Opcode::BBxor, a0, a1),
        ("bsl", 2) => eval_body_binop(env, Opcode::BBsl, a0, a1),
        ("bsr", 2) => eval_body_binop(env, Opcode::BBsr, a0, a1),
        ("/", 2) => {
            let (Some(fa), Some(fb)) = (read_as_f64(env.heap, a0), read_as_f64(env.heap, a1))
            else {
                return Err(ATOM_BADARITH);
            };
            if fb == 0.0 {
                return Err(ATOM_BADARITH);
            }
            let q = fa / fb;
            if !q.is_finite() {
                return Err(ATOM_BADARITH);
            }
            Ok(alloc_float_gc(env, q))
        }
        ("abs", 1) => {
            if let Some(i) = a0.as_small()
                && let Some(w) = RawWord::try_from_i64(i.wrapping_abs())
            {
                return Ok(w);
            }
            if is_int_word(env.heap, a0) {
                return eval_heap_bigint_op(env, |h| bigint_abs(h, a0), ATOM_BADARG);
            }
            let Some(f) = read_exact_f64(env.heap, a0) else {
                return Err(ATOM_BADARG);
            };
            Ok(alloc_float_gc(env, f.abs()))
        }
        ("float", 1) => {
            if read_exact_f64(env.heap, a0).is_some() {
                return Ok(a0);
            }
            let Some(f) = read_num_as_f64(env.heap, a0) else {
                return Err(ATOM_BADARG);
            };
            Ok(alloc_float_gc(env, f))
        }
        ("trunc", 1) | ("round", 1) | ("floor", 1) | ("ceil", 1) => {
            if is_int_word(env.heap, a0) {
                return Ok(a0);
            }
            let Some(f) = read_exact_f64(env.heap, a0) else {
                return Err(ATOM_BADARG);
            };
            let v = match f_name {
                "trunc" => f.trunc(),
                "floor" => f.floor(),
                "ceil" => f.ceil(),
                _ => f.round(),
            };
            // `SMALL_MIN` is -2^60, so its negation is the first value past `SMALL_MAX`.
            if v >= (SMALL_MIN as f64) && v < -(SMALL_MIN as f64) {
                Ok(RawWord::small(v as i64))
            } else {
                alloc_f64_int_bigint(env, v)
            }
        }
        ("hd", 1) => env
            .heap
            .with_turn_read(a0, |read, bw| read.as_cons(bw).map(|(h, _)| h.raw()))
            .flatten()
            .ok_or(ATOM_BADARG),
        ("tl", 1) => env
            .heap
            .with_turn_read(a0, |read, bw| read.as_cons(bw).map(|(_, t)| t.raw()))
            .flatten()
            .ok_or(ATOM_BADARG),
        ("tuple_size", 1) => tuple_arity_of(env.heap, a0)
            .map(|n| RawWord::small(n as i64))
            .ok_or(ATOM_BADARG),
        ("element", 2) => {
            let Some(idx_1based) = a0.as_small() else {
                return Err(ATOM_BADARG);
            };
            if idx_1based < 1 {
                return Err(ATOM_BADARG);
            }
            env.heap
                .with_turn_read(a1, |read, bw| {
                    read.tuple_element_1based(bw, idx_1based as usize)
                        .map(|e| e.raw())
                })
                .flatten()
                .ok_or(ATOM_BADARG)
        }
        ("map_size", 1) => {
            if !eval_type_test(env.heap, TypeTestKind::Map, a0) {
                return Err(ATOM_BADARG);
            }
            // A map whose cardinality cannot be read is not an empty map.
            env.heap
                .with_turn_read(a0, |read, _| {
                    dreamvm_core_heap::term_cmp::map_size(read, a0)
                })
                .flatten()
                .map(|count| RawWord::small(count as i64))
                .ok_or(ATOM_BADARG)
        }
        ("byte_size", 1) => {
            if let Some((_, bit_off, bit_lim)) = read_mctx_fields(env.heap, a0) {
                let rem = bit_lim.saturating_sub(bit_off);
                return Ok(RawWord::small(((rem + 7) >> 3) as i64));
            }
            let Some((res, _)) = env
                .heap
                .with_heap_mut(|h| dreamvm_core_heap::binary::binary_byte_size_raw(h, a0))
            else {
                return Err(ATOM_BADARG);
            };
            res.map_err(|_| ATOM_BADARG)
        }
        ("bit_size", 1) => eval_bit_size(env.heap, a0).ok_or(ATOM_BADARG),
        ("size", 1) => {
            if let Some(n) = tuple_arity_of(env.heap, a0) {
                Ok(RawWord::small(n as i64))
            } else if let Some(bits_w) = eval_bit_size(env.heap, a0) {
                Ok(RawWord::small(bits_w.as_small().unwrap_or(0) >> 3))
            } else {
                Err(ATOM_BADARG)
            }
        }
        ("get", 1) => Ok(pdict_get_one(env, a0)),
        ("length", 1) => eval_list_length(env.heap, a0).ok_or(ATOM_BADARG),
        ("not", 1) => {
            if a0 == RawWord::atom(ATOM_TRUE) {
                Ok(RawWord::atom(ATOM_FALSE))
            } else if a0 == RawWord::atom(ATOM_FALSE) {
                Ok(RawWord::atom(ATOM_TRUE))
            } else {
                Err(ATOM_BADARG)
            }
        }
        ("and", 2) | ("or", 2) | ("xor", 2) => {
            let ba = bool_of(a0).ok_or(ATOM_BADARG)?;
            let bb = bool_of(a1).ok_or(ATOM_BADARG)?;
            let out = match f_name {
                "and" => ba && bb,
                "or" => ba || bb,
                _ => ba ^ bb,
            };
            Ok(RawWord::atom(if out { ATOM_TRUE } else { ATOM_FALSE }))
        }
        ("max", 2) | ("min", 2) => {
            // OTP `erlang:max/2` & `erlang:min/2`: on arithmetic tie (`1` vs `1.0`),
            // `max(A, B)` returns `A` when `A >= B` (`1 >= 1.0` -> `A`!), wait: let's verify OTP!
            // In OTP `erts_bif_max`: `if (cmp(A, B) < 0) return B; else return A;`
            // In OTP `erts_bif_min`: `if (cmp(A, B) > 0) return B; else return A;`
            let ord = cmp_terms(env.heap, env.atoms, a0, a1);
            if f_name == "max" {
                Ok(if ord == Ordering::Less { a1 } else { a0 })
            } else {
                Ok(if ord == Ordering::Greater { a1 } else { a0 })
            }
        }
        ("=:=", 2) => Ok(bool_word(eq_exact(env.heap, env.atoms, a0, a1))),
        ("=/=", 2) => Ok(bool_word(!eq_exact(env.heap, env.atoms, a0, a1))),
        ("==", 2) => Ok(bool_word(eq_arith(env.heap, env.atoms, a0, a1))),
        ("/=", 2) => Ok(bool_word(!eq_arith(env.heap, env.atoms, a0, a1))),
        ("<", 2) => Ok(bool_word(
            cmp_terms(env.heap, env.atoms, a0, a1) == Ordering::Less,
        )),
        ("=<", 2) => Ok(bool_word(
            cmp_terms(env.heap, env.atoms, a0, a1) != Ordering::Greater,
        )),
        (">", 2) => Ok(bool_word(
            cmp_terms(env.heap, env.atoms, a0, a1) == Ordering::Greater,
        )),
        (">=", 2) => Ok(bool_word(
            cmp_terms(env.heap, env.atoms, a0, a1) != Ordering::Less,
        )),
        ("is_integer", 1) => Ok(bool_word(eval_type_test(
            env.heap,
            TypeTestKind::Integer,
            a0,
        ))),
        ("is_float", 1) => Ok(bool_word(eval_type_test(env.heap, TypeTestKind::Float, a0))),
        ("is_number", 1) => Ok(bool_word(eval_type_test(
            env.heap,
            TypeTestKind::Number,
            a0,
        ))),
        ("is_atom", 1) => Ok(bool_word(eval_type_test(env.heap, TypeTestKind::Atom, a0))),
        ("is_boolean", 1) => Ok(bool_word(eval_type_test(
            env.heap,
            TypeTestKind::Boolean,
            a0,
        ))),
        ("is_tuple", 1) => Ok(bool_word(eval_type_test(env.heap, TypeTestKind::Tuple, a0))),
        ("is_list", 1) => Ok(bool_word(eval_type_test(env.heap, TypeTestKind::List, a0))),
        ("is_map", 1) => Ok(bool_word(eval_type_test(env.heap, TypeTestKind::Map, a0))),
        ("is_binary", 1) => Ok(bool_word(eval_type_test(
            env.heap,
            TypeTestKind::Binary,
            a0,
        ))),
        ("is_bitstring", 1) => Ok(bool_word(eval_type_test(
            env.heap,
            TypeTestKind::Bitstr,
            a0,
        ))),
        ("is_pid", 1) => Ok(bool_word(eval_type_test(env.heap, TypeTestKind::Pid, a0))),
        ("is_port", 1) => Ok(bool_word(eval_type_test(env.heap, TypeTestKind::Port, a0))),
        ("is_reference", 1) => Ok(bool_word(eval_type_test(
            env.heap,
            TypeTestKind::Reference,
            a0,
        ))),
        ("is_function", 1) => Ok(bool_word(eval_type_test(
            env.heap,
            TypeTestKind::Function,
            a0,
        ))),
        ("is_function", 2) => Ok(bool_word(eval_is_function2(
            env.heap,
            a0,
            a1,
            env.module,
            env.code_server,
        ))),
        ("++", 2) => {
            let Some(heads) = unpack_proper_list(env.heap, a0) else {
                return Err(ATOM_BADARG);
            };
            let base = env.saved_words.len();
            env.saved_words.push(a1);
            env.saved_words.extend_from_slice(&heads);
            let need = heads.len().saturating_mul(2);
            if need > 0 && env.heap.young_top.saturating_add(need) > env.heap.young.len() {
                if dreamvm_core_heap::quota::has_active_isolate_quota() {
                    let extra_bytes = env
                        .heap
                        .young_top
                        .saturating_add(need)
                        .saturating_sub(env.heap.young.len())
                        .saturating_mul(8);
                    let fits = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                        acct.would_fit_total_bytes(extra_bytes)
                    })
                    .unwrap_or(true);
                    if !fits {
                        gc_turn_roots_full(env, 0, true);
                        let _ = crate::interp::take_isolate_quota_refusal(env);
                        let extra_after = env
                            .heap
                            .young_top
                            .saturating_add(need)
                            .saturating_sub(env.heap.young.len())
                            .saturating_mul(8);
                        let ok = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                            acct.check_total_bytes(extra_after)
                        })
                        .unwrap_or(true);
                        if !ok {
                            env.saved_words.truncate(base);
                            return Err(system_limit_atom(env));
                        }
                    }
                }
                gc_turn_roots(env, None, need);
                if crate::interp::take_isolate_quota_refusal(env) {
                    env.saved_words.truncate(base);
                    return Err(system_limit_atom(env));
                }
            }
            let mut acc = env.saved_words[base];
            for i in (0..heads.len()).rev() {
                let h = env.saved_words[base + 1 + i];
                acc = alloc_cons_gc(env, h, acc);
            }
            env.saved_words.truncate(base);
            Ok(acc)
        }
        _ => Err(ATOM_UNDEF),
    }
}

#[inline]
pub fn resolve_select_val_jump(
    env: &InterpTurnEnv<'_, '_>,
    jt: &JumpTableDesc,
    val: RawWord,
) -> u32 {
    if let JumpTableDesc::LinearLiteral {
        keys,
        targets,
        fail_pc,
    } = jt
    {
        for (&kop, &target) in keys.iter().zip(targets.iter()) {
            let kw = read_op16(env.regs, env.saved_words, env.module, kop);
            if eq_exact(env.heap, env.atoms, val, kw) {
                return target;
            }
        }
        *fail_pc
    } else {
        jt.resolve(val)
    }
}

#[inline(always)]
pub fn bool_word(b: bool) -> RawWord {
    RawWord::atom(if b { ATOM_TRUE } else { ATOM_FALSE })
}

/// The system `max_heap_size` default new processes start from.
pub(crate) fn system_max_heap_size(env: &InterpTurnEnv<'_, '_>) -> MaxHeapSize {
    env.code_server
        .map_or(MaxHeapSize::DEFAULT, |cs| cs.system_max_heap_size())
}

/// The system `min_bin_vheap_size` in words (`BIN_VH_MIN_SIZE`).
pub(crate) fn system_min_bin_vheap_size(code_server: Option<&CodeServer>) -> usize {
    code_server.map_or(46_422, |cs| {
        cs.min_bin_vheap_size
            .load(core::sync::atomic::Ordering::Acquire)
    })
}

/// The `min_bin_vheap_size` a process gets when it asks for `words`: the system
/// floor, or the heap size table's size for `words` above it (`process_flag_2` in
/// bif.c, `erts_parse_spawn_opts` in erl_process.c).
pub(crate) fn process_min_bin_vheap_size(words: usize, system: usize) -> usize {
    if words < system {
        system
    } else {
        dreamvm_core_code::otp_next_heap_size(words)
    }
}

/// The system `min_heap_size` in words (`H_MIN_SIZE`).
pub(crate) fn system_min_heap_size(env: &InterpTurnEnv<'_, '_>) -> usize {
    env.code_server.map_or(233, |cs| {
        cs.min_heap_size.load(core::sync::atomic::Ordering::Acquire)
    })
}

/// A `max_heap_size` setting as OTP reports it (`erts_max_heap_size_map`, `erl_gc.c`):
/// `#{error_logger, include_shared_binaries, kill, size}`.
pub(crate) fn alloc_max_heap_size_map(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    setting: MaxHeapSize,
) -> RawWord {
    let size = i64::try_from(setting.size).unwrap_or(i64::MAX);
    alloc_flatmap_gc(
        env,
        &[
            (
                RawWord::atom(atoms.intern("error_logger")),
                bool_word(setting.error_logger),
            ),
            (
                RawWord::atom(atoms.intern("include_shared_binaries")),
                bool_word(setting.include_shared_binaries),
            ),
            (RawWord::atom(atoms.intern("kill")), bool_word(setting.kill)),
            (RawWord::atom(atoms.intern("size")), RawWord::small(size)),
        ],
    )
}

#[inline(always)]
fn bool_of(w: RawWord) -> Option<bool> {
    if w == RawWord::atom(ATOM_TRUE) {
        Some(true)
    } else if w == RawWord::atom(ATOM_FALSE) {
        Some(false)
    } else {
        None
    }
}

pub fn eq_exact(heap: &RegionOwner, atoms: Option<&AtomTable>, a: RawWord, b: RawWord) -> bool {
    if a == b {
        return true;
    }
    if !a.is_direct_ptr() || !b.is_direct_ptr() {
        return false;
    }
    heap.with_turn_read(RawWord::nil(), |read, _| beam_eq_exact(*read, atoms, a, b))
        .unwrap_or(false)
}

pub fn eq_arith(heap: &RegionOwner, atoms: Option<&AtomTable>, a: RawWord, b: RawWord) -> bool {
    if a == b {
        return true;
    }
    heap.with_turn_read(RawWord::nil(), |read, _| beam_eq_arith(*read, atoms, a, b))
        .unwrap_or(false)
}

pub fn cmp_terms(
    heap: &RegionOwner,
    atoms: Option<&AtomTable>,
    a: RawWord,
    b: RawWord,
) -> Ordering {
    if ((a.0 | b.0) & TAG_MASK) == TAG_SMALL {
        return (a.0 as i64).cmp(&(b.0 as i64));
    }
    heap.with_turn_read(RawWord::nil(), |read, _| {
        beam_cmp(*read, atoms, a, b, false)
    })
    .unwrap_or(Ordering::Equal)
}

fn eval_list_length(heap: &RegionOwner, list: RawWord) -> Option<RawWord> {
    if list.is_nil() {
        return Some(RawWord::small(0));
    }
    heap.with_turn_read(list, |read, _| {
        let mut cur = list;
        let mut count: i64 = 0;
        while cur.tag() == TAG_CONS {
            let (_, tail) = read.as_cons(BrandWord::from_raw_unchecked_brand(cur))?;
            count += 1;
            cur = tail.raw();
        }
        if cur.is_nil() {
            Some(RawWord::small(count))
        } else {
            None
        }
    })
    .flatten()
}

fn eval_bit_size(heap: &RegionOwner, bin: RawWord) -> Option<RawWord> {
    if bin.tag() != TAG_BOXED {
        return None;
    }
    heap.with_turn_read(bin, |read, _| {
        let s = read.space_slice(bin.0);
        let idx = bin.ptr_index();
        let hdr = s.get(idx)?.0;
        match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN | HDR_REFC_BIN => {
                Some(RawWord::small((RawWord::header_payload(hdr) as i64) * 8))
            }
            HDR_SUB_BIN => {
                let bytes = s.get(idx + 3)?.0 as i64;
                let (rem, _) = RawWord::sub_bin_rem_bits(hdr);
                Some(RawWord::small(bytes * 8 + (rem as i64)))
            }
            dreamvm_core_word::HDR_MATCH_CTX => {
                let bit_off = s.get(idx + 2)?.0;
                let bit_lim = s.get(idx + 3)?.0;
                Some(RawWord::small(bit_lim.saturating_sub(bit_off) as i64))
            }
            _ => None,
        }
    })
    .flatten()
}

/// Raises an Erlang exception (`class_atom`, `reason`), either unwinding directly to the
/// innermost active `CatchFrame` (`Ok(handler_pc)`) or terminating the actor turn with
/// `Err(TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION))`.
pub fn raise_or_unwind(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    class_atom: u32,
    reason: RawWord,
    existing_trace: Option<RawWord>,
) -> Result<usize, TurnOutcome> {
    raise_or_unwind_with_kctx(env, None, pc, reds, class_atom, reason, existing_trace)
}

fn raise_or_unwind_with_kctx(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    pc: usize,
    reds: u32,
    class_atom: u32,
    reason: RawWord,
    existing_trace: Option<RawWord>,
) -> Result<usize, TurnOutcome> {
    if dreamvm_core_heap::quota::has_active_isolate_quota()
        && !dreamvm_core_heap::quota::is_in_provisional_quota_check()
    {
        let (out, _, _) = dreamvm_core_heap::quota::with_provisional_quota_check(|| {
            raise_or_unwind_inner(env, kctx, pc, reds, class_atom, reason, existing_trace)
        });
        let _ = crate::interp::take_isolate_quota_refusal(env);
        return out;
    }
    raise_or_unwind_inner(env, kctx, pc, reds, class_atom, reason, existing_trace)
}

fn raise_or_unwind_inner(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    pc: usize,
    reds: u32,
    class_atom: u32,
    reason: RawWord,
    existing_trace: Option<RawWord>,
) -> Result<usize, TurnOutcome> {
    // Root `existing_trace` across `unwind_exception_traces`, which may allocate
    // `exception_from` trace tuples and trigger Minor GC (`reason` is rooted internally
    // and returned relocated).
    let saved_mark = env.saved_words.len();
    if let Some(t) = existing_trace {
        env.saved_words.push(t);
    }
    let reason = crate::trace_ops::unwind_exception_traces(env, kctx, class_atom, reason);
    let existing_trace = existing_trace.map(|t| env.saved_words.pop().unwrap_or(t));
    debug_assert_eq!(env.saved_words.len(), saved_mark);
    // Root `reason` in `saved_words` across stacktrace heap allocation!
    env.saved_words.push(reason);
    let raw_trace = if let Some(t_reloc) = existing_trace {
        wrap_raw_trace_if_needed(env, class_atom, t_reloc)
    } else {
        build_raw_trace_tuple(env, pc, class_atom)
    };
    let reason = env.saved_words.pop().unwrap_or(reason);
    debug_assert_eq!(env.saved_words.len(), saved_mark);

    if let Some(cf) = env.catch_frames.last().copied() {
        env.call_frames.truncate(cf.call_depth as usize);
        env.saved_words.truncate(cf.y_stack_depth as usize);
        env.clamp_young_stack_watermark();
        if cf.mod_id != *env.active_mod_id
            && let Some(cs) = env.code_server
            && let Some(handler_mod) = cs.get_by_id(cf.mod_id)
        {
            env.enter_module(handler_mod);
            *env.active_mod_id = cf.mod_id;
        }
        env.regs[0] = RawWord::NON_VALUE;
        env.regs[1] = reason;
        env.regs[2] = raw_trace;
        env.regs[3] = RawWord::atom(class_atom);
        Ok(cf.handler_pc as usize)
    } else {
        env.saved_words.push(reason);
        let frames_list = build_stacktrace(env, raw_trace);
        let reason = env.saved_words.pop().unwrap_or(reason);
        *env.pc = pc as u32;
        *env.reductions_left = reds;
        env.regs[0] = RawWord::atom(class_atom);
        env.regs[1] = reason;
        env.regs[2] = frames_list;
        Err(TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION))
    }
}

pub fn raise_beam_error(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    class_atom: u32,
    reason: RawWord,
) -> Result<usize, TurnOutcome> {
    if class_atom == ATOM_ERROR && env.raising_bif.is_some() {
        return raise_bif_cause(env, pc, reds, reason, None);
    }
    raise_or_unwind(env, pc, reds, class_atom, reason, None)
}

/// Raises `error:Reason` from the running kernel BIF ([`InterpTurnEnv::raising_bif`])
/// with `cause` in its `error_info`, as a BIF that sets `EXF_HAS_EXT_INFO` reports
/// it, so the formatter can name the offending argument. Without a running kernel
/// BIF it raises plainly.
pub fn raise_bif_cause(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    reason: RawWord,
    cause: Option<&str>,
) -> Result<usize, TurnOutcome> {
    let Some((m, f, arity)) = env.raising_bif.take() else {
        return raise_or_unwind(env, pc, reds, ATOM_ERROR, reason, None);
    };
    let args = env.regs[..arity as usize].to_vec();
    let module = error_info_module_for(env.atoms, m, reason);
    raise_bif_error_with_info(env, pc, reds, reason, m, f, &args, module, cause)
}

#[inline]
pub fn error_info_module_for(
    atoms: Option<&AtomTable>,
    mod_atom: u32,
    reason: RawWord,
) -> Option<&'static str> {
    if reason == RawWord::atom(ATOM_UNDEF) {
        return None;
    }
    // The modules `add_stacktrace` (beam_common.c) names a formatter for.
    match atoms.and_then(|a| a.resolve(mod_atom)).as_deref()? {
        "atomics" | "counters" | "erlang" | "erts_internal" | "persistent_term" => {
            Some("erl_erts_errors")
        }
        "code" | "os" => Some("erl_kernel_errors"),
        "binary" | "ets" | "lists" | "maps" | "math" | "re" | "unicode" => {
            Some("erl_stdlib_errors")
        }
        _ => None,
    }
}

/// The callee of an `erlang:apply/2,3` whose argument list is longer than `MAX_ARG`.
enum ApplyTarget {
    Fun(RawWord, RawWord),
    Mfa(u32, u32),
}

/// `erlang:apply/2,3` with more than `MAX_ARG` arguments, as OTP reports it. An argument
/// list that does not fit the register file is `system_limit` against `erlang:apply`: from
/// `MAX_REG` arguments for an MFA (`apply` in `beam_common.c`) and from `MAX_REG - 1` for a
/// fun, whose unpacking keeps the last register free (`emit_apply_fun_shared` in the x86
/// JIT's `instr_fun.cpp`). A shorter list names no existing function (`undef`), and no fun has
/// that arity (`badarity`).
#[allow(clippy::too_many_arguments)]
fn raise_apply_beyond_max_arg(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    (apply_mod, apply_fun): (u32, u32),
    apply_args: &[RawWord],
    target: ApplyTarget,
    args: &[RawWord],
) -> Result<usize, TurnOutcome> {
    let register_limit = match target {
        ApplyTarget::Mfa(..) => MAX_X_REGS,
        ApplyTarget::Fun(..) => MAX_X_REGS - 1,
    };
    if args.len() >= register_limit {
        let reason = RawWord::atom(system_limit_atom(env));
        return raise_bif_error_with_frame(
            env,
            pc,
            reds,
            reason,
            apply_mod,
            apply_fun,
            apply_args,
            Some("erl_erts_errors"),
        );
    }
    match target {
        ApplyTarget::Mfa(m_atom, f_atom) => raise_bif_error_with_frame(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_UNDEF),
            m_atom,
            f_atom,
            args,
            None,
        ),
        ApplyTarget::Fun(fun_w, list_w) => {
            let reason = if eval_type_test(env.heap, TypeTestKind::Function, fun_w) {
                let inner = alloc_tuple_gc(env, &[fun_w, list_w]);
                alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADARITY), inner])
            } else {
                alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_w])
            };
            raise_beam_error(env, pc, reds, ATOM_ERROR, reason)
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn raise_bif_error_with_frame(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    reason: RawWord,
    mod_atom: u32,
    fun_atom: u32,
    args_slice: &[RawWord],
    err_mod_name: Option<&str>,
) -> Result<usize, TurnOutcome> {
    raise_bif_error_with_info(
        env,
        pc,
        reds,
        reason,
        mod_atom,
        fun_atom,
        args_slice,
        err_mod_name,
        None,
    )
}

/// [`raise_bif_error_with_frame`] whose `error_info` map also carries `cause => Cause`, as
/// ERTS reports a BIF that sets `fvalue` (for example `badopt`).
#[allow(clippy::too_many_arguments)]
pub fn raise_bif_error_with_info(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    reason: RawWord,
    mod_atom: u32,
    fun_atom: u32,
    args_slice: &[RawWord],
    err_mod_name: Option<&str>,
    cause: Option<&str>,
) -> Result<usize, TurnOutcome> {
    if dreamvm_core_heap::quota::has_active_isolate_quota()
        && !dreamvm_core_heap::quota::is_in_provisional_quota_check()
    {
        let (out, _, _) = dreamvm_core_heap::quota::with_provisional_quota_check(|| {
            raise_bif_error_frames(
                env,
                pc,
                reds,
                reason,
                (mod_atom, fun_atom),
                args_slice,
                err_mod_name,
                cause,
                false,
            )
        });
        let _ = crate::interp::take_isolate_quota_refusal(env);
        return out;
    }
    raise_bif_error_frames(
        env,
        pc,
        reds,
        reason,
        (mod_atom, fun_atom),
        args_slice,
        err_mod_name,
        cause,
        false,
    )
}

/// [`raise_bif_error_with_info`]; `from_continuation` omits the calling function's
/// frame, as an `undef` from a tail call shows only the continuation (OTP's
/// `error_handler` runs with the caller's return address).
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn raise_bif_error_frames(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    reason: RawWord,
    mfa: (u32, u32),
    args_slice: &[RawWord],
    err_mod_name: Option<&str>,
    cause: Option<&str>,
    from_continuation: bool,
) -> Result<usize, TurnOutcome> {
    raise_bif_error_frames_with_kctx(
        env,
        None,
        pc,
        reds,
        reason,
        mfa,
        args_slice,
        err_mod_name,
        cause,
        from_continuation,
    )
}

#[allow(clippy::too_many_arguments)]
fn raise_bif_error_frames_with_kctx(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    pc: usize,
    reds: u32,
    reason: RawWord,
    (mod_atom, fun_atom): (u32, u32),
    args_slice: &[RawWord],
    err_mod_name: Option<&str>,
    cause: Option<&str>,
    from_continuation: bool,
) -> Result<usize, TurnOutcome> {
    let backtrace_depth = backtrace_depth(env);
    let base = env.saved_words.len();
    env.saved_words.push(reason);
    env.saved_words.extend_from_slice(args_slice);
    let caller_frames = if backtrace_depth <= 1 {
        RawWord::nil()
    } else {
        build_symbolic_trace(
            env,
            (!from_continuation).then_some(pc),
            backtrace_depth.saturating_sub(1),
        )
    };
    env.saved_words.push(caller_frames);

    let mut args_list = RawWord::nil();
    for k in (0..args_slice.len()).rev() {
        let a_val = env.saved_words[base + 1 + k];
        args_list = alloc_cons_gc(env, a_val, args_list);
    }
    env.saved_words.push(args_list);

    let info_list = if let (Some(em_name), Some(atoms)) = (err_mod_name, env.atoms) {
        let module_atom = RawWord::atom(atoms.intern("module"));
        let em_atom = RawWord::atom(atoms.intern(em_name));
        let error_info_atom = RawWord::atom(atoms.intern("error_info"));
        let mut pairs = vec![(module_atom, em_atom)];
        if let Some(cause) = cause {
            pairs.push((
                RawWord::atom(atoms.intern("cause")),
                RawWord::atom(atoms.intern(cause)),
            ));
        }
        let map_opt = env
            .heap
            .with_heap_mut(|h| dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(h, &pairs));
        let info_map = match map_opt {
            Some((Ok(mut m_w), ov)) => {
                if let Some(ov_ref) = ov {
                    env.saved_words.push(m_w);
                    gc_turn_roots(env, Some(&ov_ref), 0);
                    m_w = env.saved_words.pop().unwrap_or(m_w);
                }
                m_w
            }
            _ => RawWord::nil(),
        };
        let info_tup = alloc_tuple_gc(env, &[error_info_atom, info_map]);
        alloc_cons_gc(env, info_tup, RawWord::nil())
    } else {
        RawWord::nil()
    };

    let args_reloc = env.saved_words.pop().unwrap_or(RawWord::nil());
    let rest_frames = env.saved_words.pop().unwrap_or(RawWord::nil());
    env.saved_words.truncate(base + 1);
    env.saved_words.push(rest_frames);
    let top_frame = alloc_tuple_gc(
        env,
        &[
            RawWord::atom(mod_atom),
            RawWord::atom(fun_atom),
            args_reloc,
            info_list,
        ],
    );
    let rest = env.saved_words.pop().unwrap_or(RawWord::nil());
    let full_frames = alloc_cons_gc(env, top_frame, rest);
    let reason_reloc = env.saved_words.pop().unwrap_or(reason);
    debug_assert_eq!(env.saved_words.len(), base);
    raise_or_unwind_with_kctx(
        env,
        kctx,
        pc,
        reds,
        ATOM_ERROR,
        reason_reloc,
        Some(full_frames),
    )
}

/// Raises `error:badarg` for dynamic `Opcode::BApply` (`apply` / `apply_last`) when
/// module (`X[arity]`) or function (`X[arity + 1]`) is not an atom, prepending OTP's
/// synthetic `{erlang, apply, [M, F, Args], [{error_info, #{module => erl_erts_errors}}]}`
/// frame above the caller frame.
pub fn raise_apply_opcode_badarg(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    arity: usize,
) -> Result<usize, TurnOutcome> {
    let Some(atoms) = env.atoms else {
        return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG));
    };
    let mod_w = env.regs.get(arity).copied().unwrap_or(RawWord::nil());
    let fun_w = env.regs.get(arity + 1).copied().unwrap_or(RawWord::nil());
    let erlang_atom = atoms.intern("erlang");
    let apply_atom = atoms.intern("apply");
    let base = env.saved_words.len();
    env.saved_words.push(mod_w);
    env.saved_words.push(fun_w);
    let args_list = build_args_list(env, arity);
    let fun_reloc = env.saved_words.pop().unwrap_or(fun_w);
    let mod_reloc = env.saved_words.pop().unwrap_or(mod_w);
    debug_assert_eq!(env.saved_words.len(), base);
    raise_bif_error_with_frame(
        env,
        pc,
        reds,
        RawWord::atom(ATOM_BADARG),
        erlang_atom,
        apply_atom,
        &[mod_reloc, fun_reloc, args_list],
        Some("erl_erts_errors"),
    )
}

pub fn raise_arith_op_error(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    code: Opcode,
    args: &[RawWord],
    reason_atom: u32,
) -> Result<usize, TurnOutcome> {
    let op_str = match code {
        Opcode::BAdd => "+",
        Opcode::BSub | Opcode::BNeg => "-",
        Opcode::BMul => "*",
        Opcode::BDiv => "div",
        Opcode::BRem => "rem",
        Opcode::BBand => "band",
        Opcode::BBor => "bor",
        Opcode::BBxor => "bxor",
        Opcode::BBsl => "bsl",
        Opcode::BBsr => "bsr",
        Opcode::BBnot => "bnot",
        _ => "+",
    };
    if let Some(atoms) = env.atoms {
        let m = atoms.intern("erlang");
        let f = atoms.intern(op_str);
        raise_bif_error_with_frame(
            env,
            pc,
            reds,
            RawWord::atom(reason_atom),
            m,
            f,
            args,
            Some("erl_erts_errors"),
        )
    } else {
        raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(reason_atom))
    }
}

pub fn build_current_stacktrace(env: &mut InterpTurnEnv<'_, '_>, pc: usize) -> RawWord {
    let depth = backtrace_depth(env).max(1);
    build_symbolic_trace(env, Some(pc), depth)
}

fn raise_caller_error_with_args(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    reason: RawWord,
    args_list: RawWord,
    extra_opts: Option<RawWord>,
) -> Result<usize, TurnOutcome> {
    raise_caller_error_with_args_with_kctx(env, None, pc, reds, reason, args_list, extra_opts)
}

fn raise_caller_error_with_args_with_kctx(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    pc: usize,
    reds: u32,
    reason: RawWord,
    args_list: RawWord,
    extra_opts: Option<RawWord>,
) -> Result<usize, TurnOutcome> {
    // The top frame reports `Args` when it is a list, and otherwise the
    // function's arity (`none`, the documented choice, or any other term), as
    // `erts_build_mfa_item` (beam_common.c) does with a non-list `Args`.
    let args_is_list = eval_type_test(env.heap, TypeTestKind::List, args_list);
    // `error_3`: the options count only as a proper list of `{error_info, Map}`
    // tuples, the last of which is kept; anything else is plain `error/2`.
    let extra_opts = extra_opts.and_then(|opts| error_info_option(env, opts));
    let base = env.saved_words.len();
    env.saved_words.push(reason);
    env.saved_words.push(args_list);
    env.saved_words.push(extra_opts.unwrap_or(RawWord::nil()));
    let depth = backtrace_depth(env).max(1);
    let caller_frames = build_symbolic_trace(env, Some(pc), depth);
    let opts_reloc = env.saved_words.pop().unwrap_or(RawWord::nil());
    let args_reloc = env.saved_words.pop().unwrap_or(RawWord::nil());

    let split = env
        .heap
        .with_turn_read(caller_frames, |read, bw| {
            let (h, t) = read.as_cons(bw)?;
            let m = read.tuple_element_1based(h, 1)?.raw();
            let f = read.tuple_element_1based(h, 2)?.raw();
            let ar = read.tuple_element_1based(h, 3)?.raw();
            let info = read.tuple_element_1based(h, 4)?.raw();
            Some((m, f, ar, info, t.raw()))
        })
        .flatten();
    let final_frames = if let Some((m, f, caller_ar, caller_info, rest)) = split {
        let third = if args_is_list { args_reloc } else { caller_ar };
        env.saved_words.push(rest);
        env.saved_words.push(third);
        // `erts_build_mfa_item`: the location comes first, then `{error_info, Map}`.
        let merged_info = if extra_opts.is_none() {
            caller_info
        } else {
            env.saved_words.push(caller_info);
            let tail = alloc_cons_gc(env, opts_reloc, RawWord::nil());
            let caller_info = env.saved_words.pop().unwrap_or(caller_info);
            append_to_list(env, caller_info, tail)
        };
        let third_reloc = env.saved_words.pop().unwrap_or(third);
        let top = alloc_tuple_gc(env, &[m, f, third_reloc, merged_info]);
        let r = env.saved_words.pop().unwrap_or(RawWord::nil());
        alloc_cons_gc(env, top, r)
    } else {
        caller_frames
    };
    let reason_reloc = env.saved_words.pop().unwrap_or(reason);
    debug_assert_eq!(env.saved_words.len(), base);
    raise_or_unwind_with_kctx(
        env,
        kctx,
        pc,
        reds,
        ATOM_ERROR,
        reason_reloc,
        Some(final_frames),
    )
}

/// The `{error_info, Map}` tuple `error/3` keeps from its options (`error_3`), or
/// `None` when the options fall back to `error/2`.
fn error_info_option(env: &InterpTurnEnv<'_, '_>, opts: RawWord) -> Option<RawWord> {
    let error_info = env.atoms?.intern("error_info");
    let mut kept = None;
    for item in unpack_proper_list(env.heap, opts)? {
        if item.tag() != TAG_TUPLE {
            return None;
        }
        let value = env
            .heap
            .with_turn_read(item, |read, bw| {
                if read.tuple_arity(bw)? != 2
                    || read.tuple_element_1based(bw, 1)?.raw() != RawWord::atom(error_info)
                {
                    return None;
                }
                Some(read.tuple_element_1based(bw, 2)?.raw())
            })
            .flatten()?;
        if !eval_type_test(env.heap, TypeTestKind::Map, value) {
            return None;
        }
        kept = Some(item);
    }
    kept
}

/// `front ++ tail` for a proper list `front`, rooting `tail` across allocation.
fn append_to_list(env: &mut InterpTurnEnv<'_, '_>, front: RawWord, tail: RawWord) -> RawWord {
    let Some(items) = unpack_proper_list(env.heap, front) else {
        return tail;
    };
    let base = env.saved_words.len();
    env.saved_words.extend_from_slice(&items);
    env.saved_words.push(tail);
    let mut acc = tail;
    for idx in (0..items.len()).rev() {
        env.saved_words[base + items.len()] = acc;
        let elem = env.saved_words[base + idx];
        let rest = env.saved_words[base + items.len()];
        acc = alloc_cons_gc(env, elem, rest);
    }
    env.saved_words.truncate(base);
    acc
}

pub fn raise_func_info_clause(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
) -> Result<usize, TurnOutcome> {
    let arity = env
        .module
        .function_containing_pc(pc as u32)
        .map_or(0, |f| f.arity as usize);
    let args_list = build_args_list(env, arity);
    raise_caller_error_with_args(
        env,
        pc,
        reds,
        RawWord::atom(dreamvm_core_word::ATOM_FUNCTION_CLAUSE),
        args_list,
        None,
    )
}

/// The topology `erlang:system_flag(cpu_topology, _)` defined, if any.
fn defined_cpu_topology(
    env: &InterpTurnEnv<'_, '_>,
) -> Option<dreamvm_core_code::cpu_topology::CpuTopology> {
    env.code_server.and_then(|cs| {
        cs.defined_cpu_topology
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    })
}

/// The topology schedulers use: the defined one, else the detected one.
fn used_cpu_topology(
    env: &InterpTurnEnv<'_, '_>,
) -> Option<dreamvm_core_code::cpu_topology::CpuTopology> {
    defined_cpu_topology(env)
        .or_else(|| dreamvm_core_code::cpu_topology::detected_cpu_topology().cloned())
}

/// `erlang:system_info(system_architecture)`: the build target in the
/// `config.guess` form OTP reports, such as `x86_64-pc-linux-gnu`.
fn system_architecture() -> String {
    let arch = std::env::consts::ARCH;
    let os = std::env::consts::OS;
    let vendor = match os {
        "macos" | "ios" => "apple",
        "linux" if arch == "x86_64" || arch == "x86" => "pc",
        _ => "unknown",
    };
    match os {
        "macos" => format!("{arch}-{vendor}-darwin"),
        "linux" if cfg!(target_env = "musl") => format!("{arch}-{vendor}-linux-musl"),
        "linux" => format!("{arch}-{vendor}-linux-gnu"),
        _ => format!("{arch}-{vendor}-{os}"),
    }
}

/// The port table size of a node started without `+Q`, as OTP sizes it
/// (`erts_init_io`, `erts_ptab_init_table`): at least `ERTS_DEFAULT_MAX_PORTS`
/// (65536), raised to the process's open-file limit, within `ERTS_MIN_PORTS`
/// and `ERTS_MAX_PORTS`, rounded up to a power of two.
#[must_use]
pub fn default_port_limit() -> usize {
    const PTAB_MAX_SIZE: usize = 1 << 27;
    #[cfg(unix)]
    let max_files = rustix::process::getrlimit(rustix::process::Resource::Nofile)
        .current
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    #[cfg(not(unix))]
    let max_files = 0;
    max_files
        .max(1 << 16)
        .clamp(1024, PTAB_MAX_SIZE - 1)
        .next_power_of_two()
        .min(PTAB_MAX_SIZE)
}

/// Charges `n` reductions to the running turn. A charge past the end of the slice
/// empties it and keeps the rest as overdraft, which still counts toward the
/// process's reductions, as `BUMP_REDS` drives OTP's `fcalls` negative.
pub fn charge_reductions(env: &mut InterpTurnEnv<'_, '_>, reds: &mut u32, n: u64) {
    match u32::try_from(n) {
        Ok(n) if n <= *reds => *reds -= n,
        _ => {
            let overdraft = n - u64::from(*reds);
            *reds = 0;
            let cold = ensure_cold_state(env.cold_suspended);
            cold.reductions_overdraft = cold.reductions_overdraft.saturating_add(overdraft);
        }
    }
}

#[inline]
pub fn ensure_cold_state(
    cold_opt: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
) -> &mut ColdSuspendedState {
    cold_opt.get_or_insert_with(ColdSuspendedState::new_empty)
}

/// Stages a code operation for the calling process: allocates its receipt and remembers it
/// for [`poll_code_op`]. `expected_gen` is the generation it must act on, if the caller
/// chose one.
pub(crate) fn stage_code_op(
    env: &mut InterpTurnEnv<'_, '_>,
    cs: &CodeServer,
    kind: CodeOpKind,
    module: u32,
    expected_gen: Option<u32>,
) -> CodeOpReceiptKey {
    let pending = PendingCodeOp {
        op_id: cs.alloc_code_op_id(),
        kind,
        module,
        expected_gen,
    };
    ensure_cold_state(env.cold_suspended).pending_code_op = Some(pending);
    pending.receipt_key(env.self_pid.0)
}

/// Parks the caller of a staged code operation on `module`. The call at `pc` re-executes
/// when the coordinator wakes it.
pub(crate) fn await_code_op(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    module: u32,
) -> TurnOutcome {
    *env.pc = pc as u32;
    *env.reductions_left = 0;
    TurnOutcome {
        kind: dreamvm_core_actor::TurnKind::Trap,
        payload: dreamvm_core_code::pack_load_binary_trap_payload(module),
    }
}

/// Parks a load of `module` until the module's earlier image has run its `on_load`
/// function. The call at `pc` then re-executes and stages its own image again.
fn await_earlier_on_load(env: &mut InterpTurnEnv<'_, '_>, pc: usize, module: u32) -> TurnOutcome {
    TurnOutcome {
        payload: dreamvm_core_code::pack_on_load_trap_payload(module),
        ..await_code_op(env, pc, module)
    }
}

/// Consumes the answer to the `kind` operation the calling process staged before this
/// re-execution of the call at `pc`. `Ok(None)` means that it has staged none.
///
/// `Err` ends the turn: another operation on the module woke the process early, or this
/// scheduler's code view does not hold the result yet, and the caller's next call must
/// reach the new generation.
pub(crate) fn poll_code_op(
    env: &mut InterpTurnEnv<'_, '_>,
    cs: &CodeServer,
    pc: usize,
    kind: CodeOpKind,
) -> Result<Option<CodeOpOutcome>, TurnOutcome> {
    let Some(pending) = env
        .cold_suspended
        .as_deref()
        .and_then(|cold| cold.pending_code_op)
        .filter(|pending| pending.kind == kind)
    else {
        return Ok(None);
    };
    let key = pending.receipt_key(env.self_pid.0);
    let Some(result) = cs
        .peek_code_op_outcome(key)
        .filter(|result| pending.is_answered_by(result))
    else {
        return Err(await_code_op(env, pc, pending.module));
    };
    if result.published_cs_ver > cs.view_version() {
        *env.pc = pc as u32;
        *env.reductions_left = 0;
        return Err(TurnOutcome::YIELD);
    }
    let _ = cs.take_code_op_outcome(key);
    ensure_cold_state(env.cold_suspended).pending_code_op = None;
    Ok(Some(result.outcome))
}

/// Shrinks `call_frames`, `catch_frames`, and `saved_words` slack on `hibernate/3` or
/// `erts_internal:hibernate/0`.
pub(crate) fn compact_turn_env_slack(env: &mut InterpTurnEnv<'_, '_>) {
    if env.call_frames.is_empty() {
        if env.call_frames.capacity() > 0 {
            *env.call_frames = Vec::new_in(OriginAlloc::new());
        }
    } else {
        env.call_frames.shrink_to_fit();
    }
    if env.catch_frames.is_empty() {
        if env.catch_frames.capacity() > 0 {
            *env.catch_frames = Vec::new_in(OriginAlloc::new());
        }
    } else {
        env.catch_frames.shrink_to_fit();
    }
    if env.saved_words.is_empty() {
        if env.saved_words.capacity() > 0 {
            *env.saved_words = Vec::new_in(OriginAlloc::new());
        }
    } else {
        env.saved_words.shrink_to_fit();
    }
    env.ic_table.fill(0);
}

pub(crate) fn pdict_get_one(env: &InterpTurnEnv<'_, '_>, key: RawWord) -> RawWord {
    for &(k, v) in env.heap.process_dict_slice() {
        if eq_exact(env.heap, env.atoms, k, key) {
            return v;
        }
    }
    RawWord::atom(ATOM_UNDEFINED)
}

pub(crate) fn pdict_get_all(env: &mut InterpTurnEnv<'_, '_>) -> RawWord {
    let pairs: Vec<(RawWord, RawWord)> = env.heap.process_dict_slice().to_vec();
    build_kv_tuple_list(env, &pairs)
}

/// `erlang:get_keys/0,1`: every key of the process dictionary, or the keys whose
/// value matches `value` exactly (`=:=`).
fn pdict_get_keys(env: &mut InterpTurnEnv<'_, '_>, value: Option<RawWord>) -> RawWord {
    let keys: Vec<RawWord> = env
        .heap
        .process_dict_slice()
        .iter()
        .filter(|&&(_, v)| value.is_none_or(|wanted| eq_exact(env.heap, env.atoms, v, wanted)))
        .map(|&(k, _)| k)
        .collect();
    let base = env.saved_words.len();
    env.saved_words.extend_from_slice(&keys);
    let mut list = RawWord::nil();
    for i in (0..keys.len()).rev() {
        env.saved_words.push(list);
        let key = env.saved_words[base + i];
        let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, key, tail);
    }
    env.saved_words.truncate(base);
    list
}

fn pdict_put(env: &mut InterpTurnEnv<'_, '_>, key: RawWord, val: RawWord) -> RawWord {
    let found = env
        .heap
        .process_dict_slice()
        .iter()
        .position(|&(k, _)| eq_exact(env.heap, env.atoms, k, key));
    let dict = env.heap.process_dict_vec_mut();
    match found {
        Some(idx) => core::mem::replace(&mut dict[idx], (key, val)).1,
        None => {
            dict.push((key, val));
            RawWord::atom(ATOM_UNDEFINED)
        }
    }
}

fn pdict_erase_one(env: &mut InterpTurnEnv<'_, '_>, key: RawWord) -> RawWord {
    let found = env
        .heap
        .process_dict_slice()
        .iter()
        .position(|&(k, _)| eq_exact(env.heap, env.atoms, k, key));
    if let Some(idx) = found {
        env.heap
            .remove_process_dict_at(idx)
            .map_or(RawWord::atom(ATOM_UNDEFINED), |(_, old_v)| old_v)
    } else {
        RawWord::atom(ATOM_UNDEFINED)
    }
}

fn pdict_erase_all(env: &mut InterpTurnEnv<'_, '_>) -> RawWord {
    let pairs = env.heap.take_process_dict();
    build_kv_tuple_list(env, &pairs)
}

fn build_kv_tuple_list(env: &mut InterpTurnEnv<'_, '_>, pairs: &[(RawWord, RawWord)]) -> RawWord {
    if pairs.is_empty() {
        return RawWord::nil();
    }
    let base = env.saved_words.len();
    for &(k, v) in pairs {
        env.saved_words.push(k);
        env.saved_words.push(v);
    }
    let mut list = RawWord::nil();
    for i in (0..pairs.len()).rev() {
        env.saved_words.push(list);
        let k = env.saved_words[base + 2 * i];
        let v = env.saved_words[base + 2 * i + 1];
        let tup = alloc_tuple_gc(env, &[k, v]);
        let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, tup, prev);
    }
    env.saved_words.truncate(base);
    list
}

pub(crate) fn alloc_utf8_charlist_gc(env: &mut InterpTurnEnv<'_, '_>, s: &str) -> RawWord {
    let mut list = RawWord::nil();
    for ch in s.chars().rev() {
        list = alloc_cons_gc(env, RawWord::small(i64::from(u32::from(ch))), list);
    }
    list
}

/// The process's `backtrace_depth` flag: how many frames a stacktrace keeps.
/// The frames a stacktrace keeps: the process's armed `ShadowRing` depth when
/// the debugger set one, else `erlang:system_flag(backtrace_depth, _)`.
fn backtrace_depth(env: &InterpTurnEnv<'_, '_>) -> usize {
    if let Some(d) = env
        .cold_suspended
        .as_deref()
        .and_then(|c| c.shadow_backtrace_depth)
    {
        return d as usize;
    }
    env.code_server.map_or(8, |cs| {
        cs.backtrace_depth
            .load(core::sync::atomic::Ordering::Acquire)
    }) as usize
}

fn has_stitched_trace_extras(env: &InterpTurnEnv<'_, '_>) -> bool {
    let Some(cold) = env.cold_suspended.as_deref() else {
        return false;
    };
    cold.shadow_ring
        .as_deref()
        .is_some_and(|r| r.include_in_beam_stacktrace && (!r.head.is_empty() || !r.tail.is_empty()))
        || !cold.caller_frames.is_empty()
}

/// The trace a raise at `pc` keeps: `{CATCH_VAL, Class, Frames}`, where
/// `Frames` holds only where each frame's code is, as OTP's `save_stacktrace`
/// (beam_common.c) keeps a raw `StackTrace` of code pointers. The symbolic
/// `[{M, F, A, Location}]` list is built only when something asks for it
/// ([`build_stacktrace`]).
fn build_raw_trace_tuple(env: &mut InterpTurnEnv<'_, '_>, pc: usize, class_atom: u32) -> RawWord {
    let max_frames = backtrace_depth(env).max(1);
    let frames = gather_trace_frames(env, Some(pc), max_frames);
    // Code the code server does not hold cannot be found again later, and a
    // frame packs its module version into the bits above its instruction.
    // Armed `ShadowRing` or cross-language `caller_frames` also materialize
    // immediately so caught and uncaught stacktraces retain the full stitched chain.
    if has_stitched_trace_extras(env)
        || !frames
            .iter()
            .all(|&(mod_id, _)| mod_id.is_some_and(|id| id < RAW_TRACE_MOD_LIMIT))
    {
        let symbolic = resolve_trace_frames(env, &frames);
        let list = alloc_symbolic_frames_capped(env, symbolic, max_frames);
        return alloc_tuple_gc(env, &[RawWord::CATCH_VAL, RawWord::atom(class_atom), list]);
    }
    let raw = halloc_tuple(env, &raw_trace_elements(&frames));
    halloc_tuple(env, &[RawWord::CATCH_VAL, RawWord::atom(class_atom), raw])
}

/// Allocates a tuple of `elems` onto `young`, growing `young` in place if needed.
fn halloc_tuple(env: &mut InterpTurnEnv<'_, '_>, elems: &[RawWord]) -> RawWord {
    let words = 1 + elems.len();
    env.heap.reserve_young(words);
    let top = env.heap.young_top;
    env.heap.young[top] = RawWord::tuple_header(elems.len());
    env.heap.young[top + 1..top + words].copy_from_slice(elems);
    env.heap.young_top = top + words;
    RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
}

/// The symbolic frames of a raise at `pc` (the continuation alone when `pc` is
/// `None`), at most `max_frames`, built at once, for a trace whose frames are
/// rewritten before it is raised.
fn build_symbolic_trace(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: Option<usize>,
    max_frames: usize,
) -> RawWord {
    if max_frames == 0 {
        return RawWord::nil();
    }
    let frames = gather_trace_frames(env, pc, max_frames);
    let symbolic = resolve_trace_frames(env, &frames);
    alloc_symbolic_frames_capped(env, symbolic, max_frames)
}

/// A recorded stack frame: the module version its code is in (`None` for the
/// running code when the code server does not hold it) and the instruction it
/// reports, the raise site or the call a continuation returns past.
type TraceFrame = (Option<u32>, u32);

fn is_rust_home_placeholder(env: &InterpTurnEnv<'_, '_>) -> bool {
    *env.active_mod_id == u32::MAX
        && env.module.name_atom == dreamvm_core_word::ATOM_ERLANG
        && env
            .module
            .functions
            .first()
            .is_some_and(|f| f.fun_atom == dreamvm_core_word::ATOM_UNDEFINED && f.arity == 0)
}

/// The frames a raise at `pc` reports, innermost first, at most `max_frames`:
/// the running function, then each BEAM continuation's caller.
fn gather_trace_frames(
    env: &InterpTurnEnv<'_, '_>,
    pc: Option<usize>,
    max_frames: usize,
) -> Vec<TraceFrame> {
    if is_rust_home_placeholder(env) {
        return Vec::new();
    }
    let running_id = env
        .code_server
        .and_then(|cs| cs.get_by_id(*env.active_mod_id))
        .filter(|m| core::ptr::eq(*m, env.module))
        .map(|_| *env.active_mod_id);
    let mut frames = Vec::with_capacity(max_frames.min(16));
    if max_frames > 0
        && let Some(pc) = pc
        && let Some(f) = env.module.function_containing_pc(pc as u32)
        && !is_apply_entry(env, f.fun_atom)
    {
        frames.push((running_id, pc as u32));
    }
    for frame in env.call_frames.iter().rev() {
        if frames.len() >= max_frames {
            break;
        }
        if frame.ret_dst == CALL_FRAME_BEAM_MARKER {
            let call_pc = frame.ret_pc.saturating_sub(1);
            // A version the code server does not hold is the running code's
            // only when the continuation names it; any other is left out.
            let (id, caller_mod) = match env
                .code_server
                .and_then(|cs| cs.get_by_id(frame.caller_mod_id))
            {
                Some(m) => (Some(frame.caller_mod_id), m),
                None if frame.caller_mod_id == *env.active_mod_id => (running_id, env.module),
                None => continue,
            };
            if caller_mod.function_containing_pc(call_pc).is_some() {
                frames.push((id, call_pc));
            }
        }
    }
    frames
}

/// The module versions a raw trace frame can name: the version and the
/// instruction share one small integer.
const RAW_TRACE_MOD_LIMIT: u32 = 1 << 26;

/// The elements of a raw trace tuple: the frame count followed by each frame's
/// packed `(mod_id << 32 | pc)` small integer, with no ERTS bignum padding.
fn raw_trace_elements(frames: &[TraceFrame]) -> Vec<RawWord> {
    let mut elems = Vec::with_capacity(frames.len() + 1);
    elems.push(RawWord::small(frames.len() as i64));
    for &(mod_id, pc) in frames {
        let mod_id = mod_id.expect("a raw trace holds registered code only");
        elems.push(RawWord::small((i64::from(mod_id) << 32) | i64::from(pc)));
    }
    elems
}

/// The frames a raw trace tuple holds, or `None` when `raw` is not one.
fn raw_trace_frames(heap: &RegionOwner, raw: RawWord) -> Option<Vec<TraceFrame>> {
    if raw.tag() != TAG_TUPLE {
        return None;
    }
    heap.with_turn_read(raw, |read, bw| {
        let count = read.tuple_element_1based(bw, 1)?.as_small()?;
        (0..count as usize)
            .map(|k| {
                let packed = read.tuple_element_1based(bw, k + 2)?.as_small()?;
                Some((Some((packed >> 32) as u32), packed as u32))
            })
            .collect()
    })
    .flatten()
}

/// A frame's `{Module, Function, Arity}` atoms and arity, and its source location.
type FrameDesc = (u32, u32, u8, Option<(String, u32)>);

/// Each recorded frame's function and location; a frame whose code was purged
/// since is left out.
fn resolve_trace_frames(env: &InterpTurnEnv<'_, '_>, frames: &[TraceFrame]) -> Vec<FrameDesc> {
    frames
        .iter()
        .filter_map(|&(mod_id, pc)| {
            let module = match mod_id {
                Some(id) => env.code_server?.get_by_id(id)?,
                None => env.module,
            };
            let f = module.function_containing_pc(pc)?;
            let loc = frame_location(env.atoms, module, pc, f.func_info_pc);
            Some((module.name_atom, f.fun_atom, f.arity, loc))
        })
        .collect()
}

/// The `{file, ...}, {line, ...}` source of a stack frame. OTP embeds its preloaded
/// modules without their `Line` chunk (`beam_strip` in `erts/emulator/utils/make_preload`),
/// so frames in them carry no location.
pub(crate) fn frame_location(
    atoms: Option<&AtomTable>,
    module: &CodeModule,
    pc: u32,
    func_info_pc: u32,
) -> Option<(String, u32)> {
    let preloaded = atoms
        .and_then(|a| a.resolve(module.name_atom))
        .is_some_and(|name| is_preloaded_module_name(&name));
    if preloaded {
        return None;
    }
    module
        .location_at_pc(pc, func_info_pc)
        .map(|(file, line)| (file.to_owned(), line))
}

/// Whether the running code is the `erlang:apply/3` a process woke from
/// `hibernate/3` into a BIF through. OTP applies the BIF directly there, so no
/// `erlang:apply` frame appears.
fn is_apply_entry(env: &InterpTurnEnv<'_, '_>, fun_atom: u32) -> bool {
    env.cold_suspended.as_ref().is_some_and(|c| c.woke_into_bif)
        && env.call_frames.is_empty()
        && env.module.name_atom == dreamvm_core_word::ATOM_ERLANG
        && env.atoms.is_some_and(|a| a.eq_str(fun_atom, "apply"))
}

/// The symbolic `[{M, F, A, Location}]` list of `frames`, innermost first
/// (`erts_build_mfa_item`, beam_common.c), interleaved with `ShadowRing` elided
/// tail-call frames and `caller_frames` cross-language transitions when armed.
/// A raw trace's first frame is the raise site, which OTP keeps whatever
/// `backtrace_depth` is (`build_stacktrace`, beam_common.c), so the cap floors
/// at one frame.
fn alloc_symbolic_frames(env: &mut InterpTurnEnv<'_, '_>, mfas: Vec<FrameDesc>) -> RawWord {
    let max_frames = backtrace_depth(env).max(1);
    alloc_symbolic_frames_capped(env, mfas, max_frames)
}

fn alloc_symbolic_frames_capped(
    env: &mut InterpTurnEnv<'_, '_>,
    mfas: Vec<FrameDesc>,
    max_frames: usize,
) -> RawWord {
    if max_frames == 0 {
        return RawWord::nil();
    }
    if !has_stitched_trace_extras(env) {
        let capped = if mfas.len() > max_frames {
            mfas.into_iter().take(max_frames).collect()
        } else {
            mfas
        };
        return alloc_plain_symbolic_frames(env, capped);
    }
    alloc_stitched_symbolic_frames(env, mfas, max_frames)
}

fn alloc_plain_symbolic_frames(env: &mut InterpTurnEnv<'_, '_>, mfas: Vec<FrameDesc>) -> RawWord {
    let mut list = RawWord::nil();
    for (m, f, a, loc) in mfas.into_iter().rev() {
        let base = env.saved_words.len();
        env.saved_words.push(list);
        let info_list = build_frame_loc_proplist(env, loc, RawWord::nil());
        let entry = alloc_tuple_gc(
            env,
            &[
                RawWord::atom(m),
                RawWord::atom(f),
                RawWord::small(i64::from(a)),
                info_list,
            ],
        );
        let prev_list = env.saved_words.pop().unwrap_or(RawWord::nil());
        debug_assert_eq!(env.saved_words.len(), base);
        list = alloc_cons_gc(env, entry, prev_list);
    }
    list
}

fn build_frame_loc_proplist(
    env: &mut InterpTurnEnv<'_, '_>,
    loc: Option<(String, u32)>,
    extra_tail: RawWord,
) -> RawWord {
    if let (Some((file_str, line_num)), Some(atoms)) = (loc, env.atoms) {
        let file_atom = RawWord::atom(atoms.intern("file"));
        let line_atom = RawWord::atom(atoms.intern("line"));
        env.saved_words.push(extra_tail);
        let tail_info = if line_num > 0 {
            let line_tup = alloc_tuple_gc(env, &[line_atom, RawWord::small(i64::from(line_num))]);
            let et = env.saved_words.pop().unwrap_or(RawWord::nil());
            alloc_cons_gc(env, line_tup, et)
        } else {
            env.saved_words.pop().unwrap_or(RawWord::nil())
        };
        env.saved_words.push(tail_info);
        let file_chars = alloc_utf8_charlist_gc(env, &file_str);
        env.saved_words.push(file_chars);
        let fc = env.saved_words.pop().unwrap_or(RawWord::nil());
        let file_tup = alloc_tuple_gc(env, &[file_atom, fc]);
        let ti = env.saved_words.pop().unwrap_or(RawWord::nil());
        alloc_cons_gc(env, file_tup, ti)
    } else {
        extra_tail
    }
}

enum StitchedTraceItem {
    Real(FrameDesc),
    Shadow(dreamvm_core_actor::ShadowFrame, Option<(String, u32)>),
    ShadowGap(u64),
    Boundary(dreamvm_core_actor::BoundaryMarker),
}

/// `{dreamvm_elided_gap, Dropped}`: the marker for the shadow frames a full ring
/// dropped. `Dropped` is the ring's whole `u64` count.
pub(crate) fn alloc_elided_gap_gc(env: &mut InterpTurnEnv<'_, '_>, dropped: u64) -> RawWord {
    let tag = env
        .atoms
        .map_or(dreamvm_core_word::ATOM_UNDEFINED, |atoms| {
            atoms.intern("dreamvm_elided_gap")
        });
    let dropped = alloc_u64_gc(env, dropped);
    alloc_tuple_gc(env, &[RawWord::atom(tag), dropped])
}

fn alloc_stitched_symbolic_frames(
    env: &mut InterpTurnEnv<'_, '_>,
    mfas: Vec<FrameDesc>,
    max_frames: usize,
) -> RawWord {
    let shadow_data = env
        .cold_suspended
        .as_deref()
        .and_then(|c| c.shadow_ring.as_deref())
        .filter(|r| r.include_in_beam_stacktrace)
        .map(dreamvm_core_actor::ShadowRing::ordered_frames);

    let mut seq: Vec<StitchedTraceItem> = Vec::new();
    let mut real_or_boundary_count = 0usize;
    let mut mfa_iter = mfas.into_iter();
    if let Some(first) = mfa_iter.next()
        && real_or_boundary_count < max_frames
    {
        seq.push(StitchedTraceItem::Real(first));
        real_or_boundary_count += 1;
    }
    if let Some((head, dropped, tail)) = shadow_data {
        // Note: if the most-recently recorded tail frame duplicates `first`'s MFA or only one
        // frame exists, preserve all recorded elided frames newest-first (`tail.rev()`, gap, `head.rev()`).
        for sf in tail.into_iter().rev() {
            let loc = crate::dream_debug::resolve_shadow_frame_loc(env, sf);
            seq.push(StitchedTraceItem::Shadow(sf, loc));
        }
        if dropped > 0 {
            seq.push(StitchedTraceItem::ShadowGap(dropped));
        }
        for sf in head.into_iter().rev() {
            let loc = crate::dream_debug::resolve_shadow_frame_loc(env, sf);
            seq.push(StitchedTraceItem::Shadow(sf, loc));
        }
    }
    for rest in mfa_iter {
        if real_or_boundary_count >= max_frames {
            break;
        }
        seq.push(StitchedTraceItem::Real(rest));
        real_or_boundary_count += 1;
    }
    // Walk `caller_frames` newest-to-oldest (`iter().rev()`) so multi-hop
    // `BEAM <-> Native <-> BEAM` chains emit in exact interleaved stack order!
    if let Some(cold) = env.cold_suspended.as_deref() {
        if is_rust_home_placeholder(env)
            && real_or_boundary_count < max_frames
            && let Some(dreamvm_core_actor::ParkedActivation::Beam(b)) = cold.caller_frames.last()
        {
            let (m, f, a) = b.call_site.callee_mfa;
            seq.push(StitchedTraceItem::Real((m, f, a, None)));
            real_or_boundary_count += 1;
        }
        for act in cold.caller_frames.iter().rev() {
            if real_or_boundary_count >= max_frames {
                break;
            }
            match act {
                dreamvm_core_actor::ParkedActivation::Native(n) => {
                    if !n.suppress_in_beam_trace {
                        seq.push(StitchedTraceItem::Boundary(n.boundary_marker()));
                        real_or_boundary_count += 1;
                    }
                }
                dreamvm_core_actor::ParkedActivation::Beam(b) => {
                    let outer_mod = env
                        .code_server
                        .and_then(|cs| cs.get_by_id(b.beam.active_mod_id))
                        .unwrap_or(&b.beam.module);
                    if matches!(
                        b.call_site.completion,
                        dreamvm_core_actor::CallSiteCompletion::NextInsn { .. }
                    ) {
                        let cm = match env
                            .code_server
                            .and_then(|cs| cs.get_by_id(b.call_site.caller_mod_id))
                        {
                            Some(m) => Some(m),
                            None if b.call_site.caller_mod_id == b.beam.active_mod_id => {
                                Some(outer_mod)
                            }
                            None => None,
                        };
                        if let Some(cm) = cm
                            && let Some(f) = cm.function_containing_pc(b.call_site.call_pc)
                        {
                            let loc =
                                frame_location(env.atoms, cm, b.call_site.call_pc, f.func_info_pc);
                            seq.push(StitchedTraceItem::Real((
                                cm.name_atom,
                                f.fun_atom,
                                f.arity,
                                loc,
                            )));
                            real_or_boundary_count += 1;
                        }
                    }
                    for cf in b.beam.call_frames.iter().rev() {
                        if real_or_boundary_count >= max_frames {
                            break;
                        }
                        if cf.ret_dst == CALL_FRAME_BEAM_MARKER {
                            let call_pc = cf.ret_pc.saturating_sub(1);
                            let cm = match env
                                .code_server
                                .and_then(|cs| cs.get_by_id(cf.caller_mod_id))
                            {
                                Some(m) => m,
                                None if cf.caller_mod_id == b.beam.active_mod_id => outer_mod,
                                None => continue,
                            };
                            if let Some(f) = cm.function_containing_pc(call_pc) {
                                let loc = frame_location(env.atoms, cm, call_pc, f.func_info_pc);
                                seq.push(StitchedTraceItem::Real((
                                    cm.name_atom,
                                    f.fun_atom,
                                    f.arity,
                                    loc,
                                )));
                                real_or_boundary_count += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    let mut list = RawWord::nil();
    for item in seq.into_iter().rev() {
        let base = env.saved_words.len();
        env.saved_words.push(list);
        let entry = match item {
            StitchedTraceItem::Real((m, f, a, loc)) => {
                let info_list = build_frame_loc_proplist(env, loc, RawWord::nil());
                alloc_tuple_gc(
                    env,
                    &[
                        RawWord::atom(m),
                        RawWord::atom(f),
                        RawWord::small(i64::from(a)),
                        info_list,
                    ],
                )
            }
            StitchedTraceItem::Shadow(sf, loc) => {
                let mut tail_tags = RawWord::nil();
                if let Some(atoms) = env.atoms {
                    if sf.repeat > 1 {
                        let rep_tup = alloc_tuple_gc(
                            env,
                            &[
                                RawWord::atom(atoms.intern("repeats")),
                                RawWord::small(i64::from(sf.repeat)),
                            ],
                        );
                        tail_tags = alloc_cons_gc(env, rep_tup, tail_tags);
                    }
                    env.saved_words.push(tail_tags);
                    let elided_tup = alloc_tuple_gc(
                        env,
                        &[
                            RawWord::atom(atoms.intern("elided")),
                            RawWord::atom(ATOM_TRUE),
                        ],
                    );
                    let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                    tail_tags = alloc_cons_gc(env, elided_tup, prev);
                }
                let info_list = build_frame_loc_proplist(env, loc, tail_tags);
                alloc_tuple_gc(
                    env,
                    &[
                        RawWord::atom(sf.module_atom),
                        RawWord::atom(sf.fun_atom),
                        RawWord::small(i64::from(sf.arity)),
                        info_list,
                    ],
                )
            }
            StitchedTraceItem::ShadowGap(gap) => alloc_elided_gap_gc(env, gap),
            StitchedTraceItem::Boundary(bm) => {
                let (b_mod, b_fun, info_list) = if let Some(atoms) = env.atoms {
                    let b_mod = atoms.intern("dreamvm_boundary");
                    let b_fun = atoms.intern(bm.kind.as_str());
                    let target_tup = alloc_tuple_gc(
                        env,
                        &[
                            RawWord::atom(bm.mod_atom),
                            RawWord::atom(bm.fun_atom),
                            RawWord::small(i64::from(bm.arity)),
                        ],
                    );
                    let kv =
                        alloc_tuple_gc(env, &[RawWord::atom(atoms.intern("target")), target_tup]);
                    let info = alloc_cons_gc(env, kv, RawWord::nil());
                    (b_mod, b_fun, info)
                } else {
                    (bm.mod_atom, bm.fun_atom, RawWord::nil())
                };
                alloc_tuple_gc(
                    env,
                    &[
                        RawWord::atom(b_mod),
                        RawWord::atom(b_fun),
                        RawWord::small(i64::from(bm.arity)),
                        info_list,
                    ],
                )
            }
        };
        let prev_list = env.saved_words.pop().unwrap_or(RawWord::nil());
        debug_assert_eq!(env.saved_words.len(), base);
        list = alloc_cons_gc(env, entry, prev_list);
    }
    list
}

fn wrap_raw_trace_if_needed(
    env: &mut InterpTurnEnv<'_, '_>,
    class_atom: u32,
    trace: RawWord,
) -> RawWord {
    // A trace a catch handed over keeps its frames, raw or built; a list
    // `erlang:raise/3` was given becomes them.
    let frames = env
        .heap
        .with_turn_read(trace, |read, bw| {
            if read.tuple_element_1based(bw, 1)?.raw() == RawWord::CATCH_VAL {
                Some(read.tuple_element_1based(bw, 3)?.raw())
            } else {
                None
            }
        })
        .flatten()
        .unwrap_or(trace);
    alloc_tuple_gc(
        env,
        &[RawWord::CATCH_VAL, RawWord::atom(class_atom), frames],
    )
}

/// The stacktrace `erlang:raise/3` keeps for the list it was given
/// (`raise_3`, bif.c), or `None` when the list is not an acceptable stacktrace.
/// Each frame is `{M, F, A, Location}`, the old `{M, F, A}`, or a fun form
/// `{Fun, Args}` / `{Fun, Args, Location}`, with a list `Location`. The kept list
/// stops at `backtrace_depth` frames, but never below one frame, and the shorter
/// frame forms gain an empty location. A list that needs neither is kept as is.
fn admit_raise_stacktrace(env: &mut InterpTurnEnv<'_, '_>, stack: RawWord) -> Option<RawWord> {
    let frames = unpack_proper_list(env.heap, stack)?;
    let mut must_copy = false;
    for &frame in &frames {
        let elems = tuple_elements(env.heap, frame)?;
        let is_fun = |w: RawWord| eval_type_test(env.heap, TypeTestKind::Function, w);
        let location = match *elems.as_slice() {
            [fun, _] if is_fun(fun) => {
                must_copy = true;
                RawWord::nil()
            }
            [fun, _, location] if is_fun(fun) => location,
            [m, f, _] if m.as_atom().is_some() && f.as_atom().is_some() => {
                must_copy = true;
                RawWord::nil()
            }
            [m, f, _, location] if m.as_atom().is_some() && f.as_atom().is_some() => location,
            _ => return None,
        };
        if !location.is_nil() && location.tag() != TAG_CONS {
            return None;
        }
    }
    let depth = frames.len().min(backtrace_depth(env).max(1));
    if depth < frames.len() {
        must_copy = true;
    }
    if !must_copy {
        return Some(stack);
    }
    let base = env.saved_words.len();
    env.saved_words.extend_from_slice(&frames[..depth]);
    let mut list = RawWord::nil();
    for i in (0..depth).rev() {
        env.saved_words.push(list);
        let frame = env.saved_words[base + i];
        let elems = tuple_elements(env.heap, frame).unwrap_or_default();
        let entry = match *elems.as_slice() {
            [fun, args] => alloc_tuple_gc(env, &[fun, args, RawWord::nil()]),
            [m, f, a] if m.as_atom().is_some() => alloc_tuple_gc(env, &[m, f, a, RawWord::nil()]),
            _ => env.saved_words[base + i],
        };
        list = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, entry, list);
    }
    env.saved_words.truncate(base);
    Some(list)
}

/// The elements of a tuple, or `None` for any other term.
fn tuple_elements(heap: &RegionOwner, tuple: RawWord) -> Option<Vec<RawWord>> {
    heap.with_turn_read(tuple, |read, bw| {
        (1..=read.tuple_arity(bw)?)
            .map(|i| read.tuple_element_1based(bw, i).map(|w| w.raw()))
            .collect()
    })
    .flatten()
}

/// The symbolic stacktrace of `raw_trace`: the list a catch's trace holds, or
/// the one its raw frames build now, as OTP's `build_stacktrace`
/// (beam_common.c) builds the list each time a catch asks for it. A list
/// passes through, and anything else is `[]`.
pub fn build_stacktrace(env: &mut InterpTurnEnv<'_, '_>, raw_trace: RawWord) -> RawWord {
    if raw_trace.is_nil() || raw_trace.tag() == TAG_CONS {
        return raw_trace;
    }
    let frames = env
        .heap
        .with_turn_read(raw_trace, |read, bw| {
            if read.tuple_element_1based(bw, 1)?.raw() == RawWord::CATCH_VAL {
                Some(read.tuple_element_1based(bw, 3)?.raw())
            } else {
                None
            }
        })
        .flatten()
        .unwrap_or(RawWord::nil());
    match raw_trace_frames(env.heap, frames) {
        Some(raw) => {
            let symbolic = resolve_trace_frames(env, &raw);
            alloc_symbolic_frames(env, symbolic)
        }
        None => frames,
    }
}

pub fn extract_trace_class(heap: &RegionOwner, raw_trace: RawWord) -> Option<u32> {
    heap.with_turn_read(raw_trace, |read, bw| {
        if read.tuple_element_1based(bw, 1)?.raw() == RawWord::CATCH_VAL {
            read.tuple_element_1based(bw, 2)?.as_atom()
        } else {
            None
        }
    })
    .flatten()
}

pub fn alloc_cons_gc(env: &mut InterpTurnEnv<'_, '_>, head: RawWord, tail: RawWord) -> RawWord {
    if let Some(w) = env.heap.try_alloc_cons(head, tail) {
        return w;
    }
    env.saved_words.push(head);
    env.saved_words.push(tail);
    gc_turn_roots(env, None, 2);
    let t2 = env.saved_words.pop().unwrap_or(RawWord::nil());
    let h2 = env.saved_words.pop().unwrap_or(RawWord::nil());
    let top = env.heap.young_top;
    env.heap.young[top] = h2;
    env.heap.young[top + 1] = t2;
    env.heap.young_top = top + 2;
    RawWord::direct(TAG_CONS, SPACE_YOUNG, top)
}

pub fn exec_catch_end(env: &mut InterpTurnEnv<'_, '_>, y_idx: u16) {
    let _ = env.catch_frames.pop();
    write_reg16(env.regs, env.saved_words, Reg16::y(y_idx), RawWord::nil());
    if env.regs[0] == RawWord::NON_VALUE {
        let class_atom = env.regs[3].as_atom().unwrap_or(ATOM_ERROR);
        let reason = env.regs[1];
        let raw_trace = env.regs[2];
        env.regs[0] = match class_atom {
            ATOM_THROW => reason,
            ATOM_EXIT => alloc_tuple_gc(env, &[RawWord::atom(ATOM_EXIT_UPPER), reason]),
            _ => {
                env.saved_words.push(reason);
                let frames = build_stacktrace(env, raw_trace);
                let reason = env.saved_words.pop().unwrap_or(reason);
                let inner = alloc_tuple_gc(env, &[reason, frames]);
                alloc_tuple_gc(env, &[RawWord::atom(ATOM_EXIT_UPPER), inner])
            }
        };
    }
}

pub fn exec_make_fun3(env: &mut InterpTurnEnv<'_, '_>, dst: Reg16, desc_idx: usize) -> bool {
    let Some(desc) = env.module.make_funs.get(desc_idx) else {
        return false;
    };
    let env_len = desc.env.len();
    let need = 2 + env_len;
    let mut env_words = Vec::with_capacity(env_len);
    for &op in &*desc.env {
        env_words.push(read_op16(env.regs, env.saved_words, env.module, op));
    }
    let (cls_flags, packed) = if env.code_server.is_some() {
        (
            CLOSURE_FLAG_HAS_MOD_ID,
            u64::from(env.module.fun_entry_id) | ((desc.lambda_idx as u64) << 32),
        )
    } else {
        (
            0,
            (env.module.name_atom as u64) | ((desc.lambda_idx as u64) << 32),
        )
    };
    if env.heap.young_top + need > env.heap.young.len() {
        let base = env.saved_words.len();
        env.saved_words.extend_from_slice(&env_words);
        gc_turn_roots(env, None, need);
        env_words.copy_from_slice(&env.saved_words[base..]);
        env.saved_words.truncate(base);
    }
    let top = env.heap.young_top;
    env.heap.young[top] = RawWord::closure_header(env_len, cls_flags);
    env.heap.young[top + 1] = RawWord(packed);
    env.heap.young[top + 2..top + 2 + env_len].copy_from_slice(&env_words);
    env.heap.young_top = top + need;
    let fun_word = RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    write_reg16(env.regs, env.saved_words, dst, fun_word);
    true
}

pub fn build_args_list(env: &mut InterpTurnEnv<'_, '_>, arity: usize) -> RawWord {
    let mut list = RawWord::nil();
    for i in (0..arity).rev() {
        let arg = env.regs[i];
        list = alloc_cons_gc(env, arg, list);
    }
    list
}

/// The head and tail of the list cell `w`, if it is one.
fn cons_cell(heap: &RegionOwner, w: RawWord) -> Option<(RawWord, RawWord)> {
    if w.tag() != TAG_CONS {
        return None;
    }
    heap.with_turn_read(w, |read, _| {
        let (h, t) = read.as_cons(BrandWord::from_raw_unchecked_brand(w))?;
        Some((h.raw(), t.raw()))
    })
    .flatten()
}

pub fn unpack_proper_list(heap: &RegionOwner, list: RawWord) -> Option<Vec<RawWord>> {
    if list.is_nil() {
        return Some(Vec::new());
    }
    heap.with_turn_read(list, |read, _| {
        let mut out = Vec::new();
        let mut cur = list;
        while cur.tag() == TAG_CONS {
            let (h, t) = read.as_cons(BrandWord::from_raw_unchecked_brand(cur))?;
            out.push(h.raw());
            cur = t.raw();
        }
        if cur.is_nil() { Some(out) } else { None }
    })
    .flatten()
}

/// Detects when `BCallFun` at `pc` is in tail position (`call_fun | return` or
/// `call_fun | deallocate N | return`), matching C BEAM's `i_call_fun_last` fusion.
#[inline]
pub fn tail_dealloc_after_call_fun(module: &CodeModule, pc: usize) -> Option<usize> {
    let next = *module.insns.get(pc + 1)?;
    if next.op_byte() == Opcode::BReturn as u8 {
        return Some(0);
    }
    if next.op_byte() == Opcode::BDeallocate as u8
        && module
            .insns
            .get(pc + 2)
            .is_some_and(|ret_i| ret_i.op_byte() == Opcode::BReturn as u8)
    {
        return Some(next.a16() as usize);
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub fn exec_call_fun_tail_aware<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    pc: usize,
    reds: &mut u32,
    call_arity: u8,
    fun_word: RawWord,
    tail_dealloc: Option<usize>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    exec_call_fun_impl(
        env,
        pc,
        reds,
        call_arity,
        fun_word,
        false,
        tail_dealloc,
        kctx,
    )
}

/// Invokes a closure or external-fun in `fun_word` with `X[0..call_arity]`!
pub fn exec_call_fun<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    pc: usize,
    reds: &mut u32,
    call_arity: u8,
    fun_word: RawWord,
    is_tail: bool,
) -> Result<Option<usize>, TurnOutcome> {
    exec_call_fun_with_kernel(env, pc, reds, call_arity, fun_word, is_tail, None)
}

#[allow(clippy::too_many_arguments)]
pub fn exec_call_fun_with_kernel<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    pc: usize,
    reds: &mut u32,
    call_arity: u8,
    fun_word: RawWord,
    is_tail: bool,
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    exec_call_fun_impl(env, pc, reds, call_arity, fun_word, is_tail, None, kctx)
}

/// A fun call entering the lambda at `entry_pc` of `module` hits that
/// function's breakpoints: OTP's sit in the function's own code, so a fun call
/// reaches them as a local call does. Answers the function when its debug mark
/// reroutes the call.
fn lambda_entry_breakpoints(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    module: &CodeModule,
    entry_pc: u32,
) -> Option<(u32, u32, u8)> {
    if crate::trace_ops::breakpoints_armed(env, kctx.as_deref())
        && let Some(f) = module.find_function_by_entry_pc(entry_pc)
    {
        let mfa = (module.name_atom, f.fun_atom, f.arity);
        let depth = env.call_frames.len() as u32;
        let hit = crate::trace_ops::on_call_breakpoints(env, kctx, mfa, false, depth, None);
        return (hit == crate::trace_ops::CallBreak::Reroute).then_some(mfa);
    }
    None
}

/// Calls the process's error handler as `breakpoint(M, F, Args)` in place of
/// the call entering `mfa`, whose arguments are in the x registers and which
/// `erts_debug:breakpoint/2` marked (`call_error_handler(..., am_breakpoint)` in
/// `beam_common.c`). The handler takes the call's place, so it returns to the
/// call's caller. A handler module that is not loaded, or does not export
/// `breakpoint/3`, raises `undef` for `mfa`, as the emulator's
/// `i_debug_breakpoint` does; it is not loaded on demand. (The pinned OTP's JIT
/// crashes there instead (OTP 29 `emit_debug_bp` segfault).) `frame_pushed`
/// says the call has already pushed its return frame, which the `undef` drops
/// so the trace names the caller once.
#[cold]
#[inline(never)]
pub(crate) fn enter_breakpoint_handler(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    mfa: (u32, u32, u8),
    frame_pushed: bool,
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    let Some(atoms) = env.atoms else {
        return Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_INSN));
    };
    let (mod_atom, fun_atom, arity) = mfa;
    let arity_u = arity as usize;
    let handler = env
        .cold_suspended
        .as_ref()
        .and_then(|c| c.error_handler)
        .unwrap_or_else(|| atoms.intern("error_handler"));
    let breakpoint_atom = atoms.intern("breakpoint");
    let exported = env.code_server.is_some_and(|cs| {
        cs.get_active(handler)
            .and_then(|m| m.find_function(breakpoint_atom, 3))
            .is_some_and(|f| f.is_exported)
    });
    if !exported {
        if frame_pushed {
            env.call_frames.pop();
            env.clamp_young_stack_watermark();
        }
        let args = ArgRegs::copy_of(&env.regs[..arity_u]);
        return raise_bif_error_with_frame(
            env,
            pc,
            *reds,
            RawWord::atom(ATOM_UNDEF),
            mod_atom,
            fun_atom,
            args.as_slice(),
            None,
        )
        .map(Some);
    }
    let base = env.saved_words.len();
    env.saved_words.extend_from_slice(&env.regs[..arity_u]);
    let mut args_list = RawWord::nil();
    for i in (0..arity_u).rev() {
        let item = env.saved_words[base + i];
        args_list = alloc_cons_gc(env, item, args_list);
    }
    env.saved_words.truncate(base);
    env.regs[0] = RawWord::atom(mod_atom);
    env.regs[1] = RawWord::atom(fun_atom);
    env.regs[2] = args_list;
    dispatch_mfa_dynamic_with_kernel(env, pc, reds, handler, breakpoint_atom, 3, true, kctx)
}

#[allow(clippy::too_many_arguments)]
fn exec_call_fun_impl<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    pc: usize,
    reds: &mut u32,
    call_arity: u8,
    fun_word: RawWord,
    mut is_tail: bool,
    tail_dealloc: Option<usize>,
    mut kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    let returns = !is_tail && tail_dealloc.is_none();
    if fun_word.tag() != TAG_BOXED {
        let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
        return raise_call_fun_error(env, pc, *reds, returns, reason);
    }
    let decoded = env
        .heap
        .with_turn_read(fun_word, |read, _| {
            let s = read.space_slice(fun_word.0);
            let idx = fun_word.ptr_index();
            let hdr = s.get(idx)?.0;
            if (hdr & HDR_SUBTAG_MASK) != HDR_CLOSURE {
                return None;
            }
            let flags = ((hdr >> 7) & 0xFF) as u8;
            let payload = RawWord::header_payload(hdr);
            let packed = s.get(idx + 1)?.0;
            let env_slice = s.get(idx + 2..idx + 2 + payload)?.to_vec();
            Some((flags, packed, env_slice))
        })
        .flatten();
    let Some((flags, packed, env_words)) = decoded else {
        let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
        return raise_call_fun_error(env, pc, *reds, returns, reason);
    };

    if (flags & CLOSURE_FLAG_NATIVE_FUN) != 0 {
        let native_arity = (packed & 0xFF) as u8;
        if native_arity != call_arity {
            env.saved_words.push(fun_word);
            let args_list = build_args_list(env, call_arity as usize);
            let fw = env.saved_words.pop().unwrap_or(fun_word);
            let inner = alloc_tuple_gc(env, &[fw, args_list]);
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADARITY), inner]);
            return raise_call_fun_error(env, pc, *reds, returns, reason);
        }
        let Some(atoms) = env.atoms else {
            return Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_INSN));
        };
        let handle_word = env_words.first().copied().unwrap_or(RawWord::nil());
        let handle_kind = env
            .heap
            .with_turn_read(handle_word, |read, _| {
                if handle_word.tag() != TAG_BOXED {
                    return None;
                }
                let s = read.space_slice(handle_word.0);
                let idx = handle_word.ptr_index();
                let hdr = s.get(idx)?.0;
                let sub = hdr & HDR_SUBTAG_MASK;
                if sub == HDR_COLD_HANDLE {
                    let id = dreamvm_core_heap::cold_resources::read_cold_handle(
                        read,
                        BrandWord::from_raw_unchecked_brand(handle_word),
                    )?;
                    Some(Ok(id))
                } else if sub == HDR_EXTERNAL_ID {
                    Some(Err("callback_unavailable"))
                } else if sub == HDR_LOCAL_REF {
                    Some(Err("callback_closed"))
                } else {
                    None
                }
            })
            .flatten();

        let id = match handle_kind {
            Some(Ok(id))
                if id.kind == dreamvm_core_heap::cold_resources::ColdKind::NativeCallable =>
            {
                id
            }
            Some(Ok(_)) => {
                let reason = RawWord::atom(atoms.intern("callback_closed"));
                return raise_call_fun_error(env, pc, *reds, returns, reason);
            }
            Some(Err(err_atom)) => {
                let reason = RawWord::atom(atoms.intern(err_atom));
                return raise_call_fun_error(env, pc, *reds, returns, reason);
            }
            None => {
                let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
                return raise_call_fun_error(env, pc, *reds, returns, reason);
            }
        };

        let Some(cs) = env.code_server else {
            let reason = RawWord::atom(atoms.intern("callback_closed"));
            return raise_call_fun_error(env, pc, *reds, returns, reason);
        };
        let Some(callable) = cs.resources.get_native_callable(id.slot_idx, id.generation) else {
            let reason = RawWord::atom(atoms.intern("callback_closed"));
            return raise_call_fun_error(env, pc, *reds, returns, reason);
        };
        if callable.is_reentrant_async() && !cs.allows_reentrant_bifs() {
            let mod_atom = (packed >> 32) as u32;
            let fun_atom = atoms.intern(callable.name());
            notify_sandbox_mfa_denied(atoms, mod_atom, fun_atom, call_arity);
            *reds = reds.saturating_sub(1);
            return raise_call_fun_error(env, pc, *reds, returns, RawWord::atom(ATOM_UNDEF));
        }

        let arity_u = call_arity as usize;
        let args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
        let origin_slot = kctx
            .as_deref()
            .and_then(|kc| kc.dir.slot_for_pid(env.self_pid))
            .map_or(0, |s| s.native_origin_slot());
        let call_res = {
            let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
            callable.invoke(
                env.self_pid,
                &args_copy.as_slice()[..arity_u],
                env.heap,
                atoms,
                &cs.resources,
            )
        };
        *reds = reds.saturating_sub(1);
        return match call_res {
            dreamvm_core_heap::cold_resources::NativeCallableResult::Returned(val) => {
                if let Some(drop_w) = tail_dealloc {
                    let keep = env.saved_words.len().saturating_sub(drop_w);
                    env.saved_words.truncate(keep);
                    is_tail = true;
                }
                if exceeds_max_heap_kill(env) {
                    *env.pc = pc as u32;
                    *env.reductions_left = *reds;
                    return Err(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED));
                }
                finish_bif_call_return(env, pc, reds, val, is_tail, kctx)
            }
            dreamvm_core_heap::cold_resources::NativeCallableResult::Raised {
                class_atom,
                reason,
            } => {
                if class_atom == ATOM_ERROR {
                    raise_call_fun_error(env, pc, *reds, returns, reason)
                } else {
                    if returns {
                        env.call_frames.push(CallFrame {
                            caller_mod_id: *env.active_mod_id,
                            ret_pc: (pc + 1) as u32,
                            saved_base: env.saved_words.len() as u32,
                            ret_dst: CALL_FRAME_BEAM_MARKER,
                            saved_count: 0,
                        });
                    }
                    raise_beam_error(env, pc, *reds, class_atom, reason).map(Some)
                }
            }
            dreamvm_core_heap::cold_resources::NativeCallableResult::Closed => {
                let reason = RawWord::atom(atoms.intern("callback_closed"));
                raise_call_fun_error(env, pc, *reds, returns, reason)
            }
            dreamvm_core_heap::cold_resources::NativeCallableResult::Consumed => {
                let reason = RawWord::atom(atoms.intern("callback_consumed"));
                raise_call_fun_error(env, pc, *reds, returns, reason)
            }
            dreamvm_core_heap::cold_resources::NativeCallableResult::Busy => {
                let reason = RawWord::atom(atoms.intern("callback_busy"));
                raise_call_fun_error(env, pc, *reds, returns, reason)
            }
            dreamvm_core_heap::cold_resources::NativeCallableResult::Poisoned => {
                let reason = RawWord::atom(atoms.intern("callback_poisoned"));
                raise_call_fun_error(env, pc, *reds, returns, reason)
            }
            dreamvm_core_heap::cold_resources::NativeCallableResult::Unavailable => {
                let reason = RawWord::atom(atoms.intern("callback_unavailable"));
                raise_call_fun_error(env, pc, *reds, returns, reason)
            }
            dreamvm_core_heap::cold_resources::NativeCallableResult::ParkAsync(boxed_any) => {
                if !cs.allows_reentrant_bifs() {
                    let mod_atom = (packed >> 32) as u32;
                    let fun_atom = atoms.intern(callable.name());
                    notify_sandbox_mfa_denied(atoms, mod_atom, fun_atom, call_arity);
                    return raise_call_fun_error(
                        env,
                        pc,
                        *reds,
                        returns,
                        RawWord::atom(ATOM_UNDEF),
                    );
                }
                let Ok(factory) = boxed_any.downcast::<dreamvm_core_actor::BoxedAsyncFunFactory>()
                else {
                    let reason = RawWord::atom(atoms.intern("callback_closed"));
                    return raise_call_fun_error(env, pc, *reds, returns, reason);
                };
                if !can_nest_native_call(env) {
                    let reason = RawWord::atom(atoms.intern("system_limit"));
                    return raise_call_fun_error(env, pc, *reds, returns, reason);
                }
                let arity_n = (call_arity as usize).min(env.regs.len());
                let mut orig_args: dreamvm_core_heap::ProcWordVec =
                    Vec::with_capacity_in(arity_n, OriginAlloc::new());
                orig_args.extend_from_slice(&env.regs[..arity_n]);
                if let Some(drop_w) = tail_dealloc {
                    let keep = env.saved_words.len().saturating_sub(drop_w);
                    env.saved_words.truncate(keep);
                    env.clamp_young_stack_watermark();
                    is_tail = true;
                }
                let completion = if is_tail {
                    dreamvm_core_actor::CallSiteCompletion::TailReturn
                } else {
                    dreamvm_core_actor::CallSiteCompletion::NextInsn {
                        ret_pc: (pc + 1) as u32,
                    }
                };
                let mod_atom = (packed >> 32) as u32;
                let fun_atom = atoms.intern(callable.name());
                let cold = env
                    .cold_suspended
                    .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty);
                cold.staged_native_entry = Some(dreamvm_core_actor::StagedNativeEntry {
                    call_site: dreamvm_core_actor::CommittedCallSite {
                        callee_mfa: (mod_atom, fun_atom, call_arity),
                        caller_mod_id: *env.active_mod_id,
                        call_pc: pc as u32,
                        completion,
                        site_kind: dreamvm_core_actor::NativeCallSiteKind::CapturedFun,
                        orig_args,
                    },
                    payload: dreamvm_core_actor::NativeEntryPayload::AsyncFun { factory: *factory },
                });
                *env.pc = pc as u32;
                *env.reductions_left = *reds;
                Err(TurnOutcome::ENTER_NATIVE)
            }
        };
    }

    if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
        let ext_arity = env_words.first().and_then(|w| w.as_small()).unwrap_or(-1);
        if ext_arity != (call_arity as i64) {
            env.saved_words.push(fun_word);
            let args_list = build_args_list(env, call_arity as usize);
            let fw = env.saved_words.pop().unwrap_or(fun_word);
            let inner = alloc_tuple_gc(env, &[fw, args_list]);
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADARITY), inner]);
            return raise_call_fun_error(env, pc, *reds, returns, reason);
        }
        let mod_atom = (packed >> 32) as u32;
        let fun_atom = packed as u32;
        if let Some(cs) = env.code_server
            && cs.has_autoload_candidate(mod_atom)
            && !is_native_bif_mfa_with_cs(env.atoms, Some(cs), mod_atom, fun_atom, call_arity)
            && env
                .atoms
                .is_none_or(|a| sandbox_allows_mfa(Some(cs), a, mod_atom, fun_atom, call_arity))
        {
            *env.pc = pc as u32;
            *env.reductions_left = 0;
            *reds = 0;
            return Err(TurnOutcome {
                kind: dreamvm_core_actor::TurnKind::Trap,
                payload: dreamvm_core_code::pack_autoload_trap_payload(mod_atom),
            });
        }
        // A fun naming `erlang:apply/2,3` runs `erlang.erl`'s wrapper as ordinary code,
        // as in OTP: the call costs a reduction and the wrapper's frame is on the stack
        // when its `erlang:apply` call fails. Only OTP's `apply` instruction unwraps
        // `erlang:apply/3` without it (`apply` in `beam_common.c`).
        if mod_atom == ATOM_ERLANG
            && matches!(call_arity, 2 | 3)
            && env.atoms.is_some_and(|atoms| {
                atoms.eq_str(fun_atom, "apply")
                    && sandbox_allows_mfa(env.code_server, atoms, mod_atom, fun_atom, call_arity)
            })
            && let Some(cs) = env.code_server
            && let Some((wrapper_id, entry_pc)) = cs.resolve_export(mod_atom, fun_atom, call_arity)
            && let Some(wrapper) = cs.get_by_id(wrapper_id)
        {
            if let Some(drop_w) = tail_dealloc {
                let keep = env.saved_words.len().saturating_sub(drop_w);
                env.saved_words.truncate(keep);
                is_tail = true;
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
            if wrapper_id != *env.active_mod_id {
                env.enter_module(wrapper);
                *env.active_mod_id = wrapper_id;
            }
            *reds = reds.saturating_sub(1);
            return Ok(Some(entry_pc as usize));
        }
        let saved_n = (call_arity as usize).max(4);
        let prev_regs = ArgRegs::copy_of(&env.regs[..saved_n]);
        let saved_watermark = *env.young_stack_watermark;
        let saved_tail = tail_dealloc.map(|drop_w| {
            let keep = env.saved_words.len().saturating_sub(drop_w);
            let tail = env.saved_words[keep..].to_vec();
            env.saved_words.truncate(keep);
            env.clamp_young_stack_watermark();
            is_tail = true;
            tail
        });
        let res = dispatch_mfa_dynamic_with_kernel(
            env, pc, reds, mod_atom, fun_atom, call_arity, is_tail, kctx,
        );
        if let Err(out) = &res
            && trap_reruns_call(env, out)
        {
            if let Some(tail) = saved_tail {
                env.saved_words.extend_from_slice(&tail);
                *env.young_stack_watermark = saved_watermark.min(env.saved_words.len());
            }
            env.regs[..saved_n].copy_from_slice(prev_regs.as_slice());
        }
        return res;
    }

    if (flags & CLOSURE_FLAG_WIRE_FUN) != 0 {
        if env_words.len() < 4 {
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
            return raise_call_fun_error(env, pc, *reds, returns, reason);
        }
        let meta0 = env_words[0].as_small().unwrap_or(0);
        let wire_arity = ((meta0 >> 32) & 0xFF) as u8;
        if wire_arity != call_arity {
            env.saved_words.push(fun_word);
            let args_list = build_args_list(env, call_arity as usize);
            let fw = env.saved_words.pop().unwrap_or(fun_word);
            let inner = alloc_tuple_gc(env, &[fw, args_list]);
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADARITY), inner]);
            return raise_call_fun_error(env, pc, *reds, returns, reason);
        }
        let index = (packed >> 32) as u32;
        let def_mod_atom = packed as u32;
        let Some(uniq_bytes) = read_heap_bin_16(env.heap, env_words[2]) else {
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
            return raise_call_fun_error(env, pc, *reds, returns, reason);
        };
        let free_vars = &env_words[4..];
        let resolved_mod: Option<(u32, &'code CodeModule)> = if let Some(cs) = env.code_server {
            cs.wire_fun_generation(def_mod_atom, &uniq_bytes)
        } else if def_mod_atom == env.module.name_atom && env.module.md5 == uniq_bytes {
            Some((*env.active_mod_id, env.module))
        } else {
            None
        };
        let Some((target_mod_id, target_mod)) = resolved_mod else {
            if let Some(cs) = env.code_server
                && !cs.is_sandbox_trusted()
                && env
                    .atoms
                    .is_some_and(|a| !cs.is_module_allowed_for_call(a, def_mod_atom))
            {
                let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
                return raise_call_fun_error(env, pc, *reds, returns, reason);
            }
            // Current code that is not the fun's own gives `badfun`; no current code goes
            // to the error handler, which loads the module (`call_fun` in beam_common.c).
            let loaded = env
                .code_server
                .map_or(def_mod_atom == env.module.name_atom, |cs| {
                    cs.active_id_of(def_mod_atom).is_some()
                });
            if loaded {
                let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
                return raise_call_fun_error(env, pc, *reds, returns, reason);
            }
            return call_undefined_lambda(
                env,
                pc,
                reds,
                def_mod_atom,
                fun_word,
                call_arity,
                is_tail,
                tail_dealloc,
                kctx,
            );
        };
        let Some(lam) = target_mod
            .lambdas
            .iter()
            .rev()
            .find(|l| l.index == index && l.arity == call_arity)
        else {
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
            return raise_call_fun_error(env, pc, *reds, returns, reason);
        };
        if lam.num_free as usize != free_vars.len() {
            return raise_call_fun_error(env, pc, *reds, returns, RawWord::atom(ATOM_UNDEF));
        }
        if let Some(drop_w) = tail_dealloc {
            let keep = env.saved_words.len().saturating_sub(drop_w);
            env.saved_words.truncate(keep);
            is_tail = true;
        }
        let arity_u = call_arity as usize;
        env.reserve_x_regs(arity_u + free_vars.len());
        for (i, &w) in free_vars.iter().enumerate() {
            if let Some(slot) = env.regs.get_mut(arity_u + i) {
                *slot = w;
            }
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
        if let Some(mfa) =
            lambda_entry_breakpoints(env, kctx.as_deref_mut(), target_mod, lam.entry_pc)
        {
            return enter_breakpoint_handler(env, pc, reds, mfa, !is_tail, kctx);
        }
        if target_mod_id != *env.active_mod_id {
            env.enter_module(target_mod);
            *env.active_mod_id = target_mod_id;
        }
        *reds = reds.saturating_sub(1);
        return Ok(Some(lam.entry_pc as usize));
    }

    let lam_idx = (packed >> 32) as usize;
    if (flags & CLOSURE_FLAG_HAS_MOD_ID) != 0 {
        let mod_id = packed as u32;
        let generation = env.code_server.and_then(|cs| cs.fun_generation(mod_id));
        let Some((mod_id, target_mod)) = generation else {
            // The call runs again once the purge ends: in this code if the purge was
            // aborted, else as a call into purged code.
            if let Some(module) = env.code_server.and_then(|cs| cs.purging_fun_module(mod_id)) {
                *reds = 0;
                return Err(await_code_op(env, pc, module));
            }
            // ERTS sends a call into purged fun code to the error handler, which reloads
            // the module or raises `undef`. A module that has current code gives
            // `badfun`: `apply/2` does not call the handler again for a missing fun.
            let unloaded = env.code_server.and_then(|cs| {
                cs.module_atom_of_id(mod_id)
                    .filter(|&m| cs.active_id_of(m).is_none())
            });
            if let Some(mod_atom) = unloaded {
                return call_undefined_lambda(
                    env,
                    pc,
                    reds,
                    mod_atom,
                    fun_word,
                    call_arity,
                    is_tail,
                    tail_dealloc,
                    kctx,
                );
            }
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
            return raise_call_fun_error(env, pc, *reds, returns, reason);
        };
        let Some(&lam) = target_mod.lambdas.get(lam_idx) else {
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
            return raise_call_fun_error(env, pc, *reds, returns, reason);
        };
        if lam.arity != call_arity {
            env.saved_words.push(fun_word);
            let args_list = build_args_list(env, call_arity as usize);
            let fw = env.saved_words.pop().unwrap_or(fun_word);
            let inner = alloc_tuple_gc(env, &[fw, args_list]);
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADARITY), inner]);
            return raise_call_fun_error(env, pc, *reds, returns, reason);
        }
        if let Some(drop_w) = tail_dealloc {
            let keep = env.saved_words.len().saturating_sub(drop_w);
            env.saved_words.truncate(keep);
            is_tail = true;
        }
        let arity_u = call_arity as usize;
        env.reserve_x_regs(arity_u + env_words.len());
        for (i, &w) in env_words.iter().enumerate() {
            if let Some(slot) = env.regs.get_mut(arity_u + i) {
                *slot = w;
            }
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
        if let Some(mfa) =
            lambda_entry_breakpoints(env, kctx.as_deref_mut(), target_mod, lam.entry_pc)
        {
            return enter_breakpoint_handler(env, pc, reds, mfa, !is_tail, kctx);
        }
        if mod_id != *env.active_mod_id {
            env.enter_module(target_mod);
            *env.active_mod_id = mod_id;
        }
        *reds = reds.saturating_sub(1);
        return Ok(Some(lam.entry_pc as usize));
    }

    let def_mod_atom = packed as u32;
    let resolved_mod: Option<(u32, &'code CodeModule)> = if let Some(cs) = env.code_server {
        cs.active_id_of(def_mod_atom)
            .and_then(|id| cs.get_by_id(id).map(|m| (id, m)))
    } else if def_mod_atom == env.module.name_atom {
        Some((*env.active_mod_id, env.module))
    } else {
        None
    };

    let Some((target_mod_id, target_mod)) = resolved_mod else {
        return raise_call_fun_error(env, pc, *reds, returns, RawWord::atom(ATOM_UNDEF));
    };
    let Some(&lam) = target_mod.lambdas.get(lam_idx) else {
        let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
        return raise_call_fun_error(env, pc, *reds, returns, reason);
    };
    if lam.arity != call_arity {
        env.saved_words.push(fun_word);
        let args_list = build_args_list(env, call_arity as usize);
        let fw = env.saved_words.pop().unwrap_or(fun_word);
        let inner = alloc_tuple_gc(env, &[fw, args_list]);
        let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADARITY), inner]);
        return raise_call_fun_error(env, pc, *reds, returns, reason);
    }

    if let Some(drop_w) = tail_dealloc {
        let keep = env.saved_words.len().saturating_sub(drop_w);
        env.saved_words.truncate(keep);
        is_tail = true;
    }

    let arity_u = call_arity as usize;
    env.reserve_x_regs(arity_u + env_words.len());
    for (i, &w) in env_words.iter().enumerate() {
        if let Some(slot) = env.regs.get_mut(arity_u + i) {
            *slot = w;
        }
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
    if let Some(mfa) = lambda_entry_breakpoints(env, kctx.as_deref_mut(), target_mod, lam.entry_pc)
    {
        return enter_breakpoint_handler(env, pc, reds, mfa, !is_tail, kctx);
    }
    if target_mod_id != *env.active_mod_id {
        env.enter_module(target_mod);
        *env.active_mod_id = target_mod_id;
    }
    *reds = reds.saturating_sub(1);
    Ok(Some(lam.entry_pc as usize))
}

/// Calls the Erlang definition of `mfa` at its export entry, with its
/// arguments in the x registers; `None` when no loaded module exports it. A
/// BIF that declines to Erlang code leaves that entry unpatched, so the call
/// runs the Erlang code rather than the BIF.
fn enter_erlang_definition<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    pc: usize,
    reds: &mut u32,
    mfa: (u32, u32, u8),
    is_tail: bool,
    mut kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Option<Result<Option<usize>, TurnOutcome>> {
    let (mod_atom, fun_atom, arity) = mfa;
    let resolved = if let Some(cs) = env.code_server {
        match cs.resolve_export_for_caller(env.self_pid, mod_atom, fun_atom, arity) {
            ExportLookup::Resolved { mod_id, entry_pc } => cs
                .get_by_id(mod_id)
                .filter(|m| {
                    // Reject `erts/preloaded` self-recursive BIF stubs (`f(X) -> erlang:f(X)`),
                    // which compile to `BCallOnly(entry_pc)` and would otherwise loop forever,
                    // as well as loader-patched `BCallExtOnly` entries targeting themselves if
                    // native dispatch declined.
                    !m.insns.get(entry_pc as usize).is_some_and(|i| {
                        i.op_byte() == Opcode::BCallOnly as u8 && i.imm_u32() == entry_pc
                    }) && !m.nif_stub_entries.iter().any(|e| {
                        e.fun_atom == fun_atom
                            && e.arity == arity
                            && m.insns.get(e.pc as usize).is_some_and(|i| {
                                i.op_byte() == Opcode::BCallExtOnly as u8
                                    && m.ext_calls.get(i.imm_u32() as usize).is_some_and(|ext| {
                                        ext.mod_atom == mod_atom
                                            && ext.fun_atom == fun_atom
                                            && ext.arity == arity
                                    })
                            })
                    })
                })
                .map(|m| (mod_id, m, entry_pc)),
            ExportLookup::ParkOnLoadPending => {
                *env.pc = pc as u32;
                *env.reductions_left = 0;
                return Some(Err(TurnOutcome {
                    kind: dreamvm_core_actor::TurnKind::Trap,
                    payload: dreamvm_core_code::pack_on_load_trap_payload(
                        cs.effective_module(mod_atom, fun_atom, arity),
                    ),
                }));
            }
            ExportLookup::Undef => None,
        }
    } else if mod_atom == env.module.name_atom {
        env.module
            .find_export(fun_atom, arity)
            .map(|epc| (*env.active_mod_id, env.module, epc))
    } else {
        None
    };
    let (target_mod_id, target_mod, entry_pc) = resolved?;
    if !is_tail {
        env.call_frames.push(CallFrame {
            caller_mod_id: *env.active_mod_id,
            ret_pc: (pc + 1) as u32,
            saved_base: env.saved_words.len() as u32,
            ret_dst: CALL_FRAME_BEAM_MARKER,
            saved_count: 0,
        });
    }
    if crate::trace_ops::breakpoints_armed(env, kctx.as_deref()) {
        let depth = env.call_frames.len() as u32;
        let hit =
            crate::trace_ops::on_call_breakpoints(env, kctx.as_deref_mut(), mfa, true, depth, None);
        if hit == crate::trace_ops::CallBreak::Reroute {
            return Some(enter_breakpoint_handler(env, pc, reds, mfa, !is_tail, kctx));
        }
    }
    if target_mod_id != *env.active_mod_id {
        env.enter_module(target_mod);
        *env.active_mod_id = target_mod_id;
    }
    *reds = reds.saturating_sub(1);
    Some(Ok(Some(entry_pc as usize)))
}

/// Enters the Erlang definition of a call its BIF declined, whose arguments are in the x
/// registers; `None` when there is none. A call that has to wait for the definition's
/// module is parked, so that it resumes here instead of calling the BIF again.
fn enter_declined_definition(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    mfa: (u32, u32, u8),
    is_tail: bool,
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Option<Result<Option<usize>, TurnOutcome>> {
    let entered = enter_erlang_definition(env, pc, reds, mfa, is_tail, kctx)
        .or_else(|| trap_to_autoload(env, pc, reds, mfa.0).map(Err));
    if let Some(Err(out)) = &entered
        && trap_reruns_call(env, out)
    {
        park_declined_call(env, pc, mfa, is_tail);
    }
    entered
}

/// Parks a call its BIF declined, whose arguments are in the x registers.
fn park_declined_call(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    mfa: (u32, u32, u8),
    is_tail: bool,
) {
    let mut args = dreamvm_core_heap::ProcWordVec::with_capacity_in(
        usize::from(mfa.2),
        dreamvm_core_heap::OriginAlloc::new(),
    );
    args.extend_from_slice(&env.regs[..usize::from(mfa.2)]);
    park_waiting_call(env, pc, mfa, is_tail, args, Box::new(ParkedDeclinedCall));
}

/// The trap of a call at `pc` that waits for this VM to load `mod_atom`; `None` when
/// the VM does not load it.
fn trap_to_autoload(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    mod_atom: u32,
) -> Option<TurnOutcome> {
    if !env.code_server?.has_autoload_candidate(mod_atom) {
        return None;
    }
    *env.pc = pc as u32;
    *env.reductions_left = 0;
    *reds = 0;
    Some(TurnOutcome {
        kind: dreamvm_core_actor::TurnKind::Trap,
        payload: dreamvm_core_code::pack_autoload_trap_payload(mod_atom),
    })
}

/// How a yielding BIF's slices ended.
enum YieldedSlices {
    Done(Result<RawWord, CoreBifFailure>),
    /// The turn's reductions ran out first.
    Unfinished,
    /// The BIF gave up the rest of the turn without billing it
    /// ([`CoreYieldStep::GiveUp`]).
    ///
    /// [`CoreYieldStep::GiveUp`]: dreamvm_core_bif::yielding::CoreYieldStep::GiveUp
    GaveUp,
    /// The BIF handed the call to its module's Erlang definition
    /// ([`CoreYieldStep::Decline`]).
    ///
    /// [`CoreYieldStep::Decline`]: dreamvm_core_bif::yielding::CoreYieldStep::Decline
    Declined,
}

/// Runs `bif`'s slices against `reds`, the turn's remaining reductions, until
/// it completes, raises, or exhausts them.
///
/// Each slice runs inside the process's BIF context. Words a slice left in
/// overflow scratch are collected into the heap with the call's words and the
/// slice's result rooted.
fn run_yielding_slices(
    env: &mut InterpTurnEnv<'_, '_>,
    bif: &mut YieldingBif,
    reds: &mut u32,
) -> YieldedSlices {
    use dreamvm_core_bif::yielding::CoreYieldStep;
    let Some(atoms) = env.atoms else {
        return YieldedSlices::Done(Err(CoreBifFailure::Fast(BifErr::BadArg, RawWord::nil())));
    };
    let code_server = env.code_server;
    let cur_mod = env.module;
    // Consulted afresh each slice, against the code loaded now.
    let active = |m: u32, f: u32, arity: u32| active_export(code_server, atoms, m, f, arity);
    let make_stub = |m: u32, f: u32, arity: u32| make_export_stub(code_server, atoms, m, f, arity);
    let local_funs = code_server.map(CodeServerFuns);
    let lambda = |flags: u8, packed: u64| -> Option<LocalFunWireMeta> {
        let code = local_fun_code(code_server, cur_mod, flags, packed)?;
        let lam = code.lambdas().get((packed >> 32) as usize).copied()?;
        Some(LocalFunWireMeta {
            mod_atom: code.module(),
            arity: lam.arity,
            uniq: code.md5(),
            index: lam.index,
            old_index: lam.old_index as i32,
            old_uniq: lam.old_uniq as i32,
        })
    };
    let fun_encoder = TurnLocalFuns {
        lambda,
        creator: fun_info_init_pid(env),
    };
    let live = dreamvm_core_bif::yielding::LiveExports {
        active: &active,
        make_stub: &make_stub,
        local_funs: local_funs
            .as_ref()
            .map(|funs| funs as &dyn dreamvm_core_heap::etf_wire::LocalFunDecoder),
        local_fun_encoder: Some(&fun_encoder),
    };
    loop {
        if *reds == 0 {
            return YieldedSlices::Unfinished;
        }
        let budget = *reds;
        let YieldingBif {
            work,
            args: _,
            roots,
        } = bif;
        let mut gave_up = false;
        let mut declined = false;
        let slice = env.heap.with_bif_ctx(|ctx| {
            let mut resources = dreamvm_core_heap::cold_resources::ColdResourceTable::new();
            match work.step_with_exports(ctx, atoms, &mut resources, roots, budget, live) {
                CoreYieldStep::Yielded { reductions }
                | CoreYieldStep::BudgetExhausted { reductions } => (reductions, None),
                CoreYieldStep::GiveUp { reductions } => {
                    gave_up = true;
                    (reductions, None)
                }
                CoreYieldStep::Decline { reductions } => {
                    declined = true;
                    (reductions, None)
                }
                CoreYieldStep::Complete { result, reductions } => (reductions, Some(Ok(result))),
                CoreYieldStep::Failed {
                    err,
                    culprit,
                    reductions,
                } => (reductions, Some(Err(CoreBifFailure::Fast(err, culprit)))),
                CoreYieldStep::Exception {
                    class,
                    reason_raw,
                    is_nif_error,
                    reductions,
                } => (
                    reductions,
                    Some(Err(cold_failure(class, reason_raw, is_nif_error))),
                ),
            }
        });
        let Some(((spent, mut done), overflow)) = slice else {
            return YieldedSlices::Done(Err(CoreBifFailure::Fast(BifErr::BadArg, RawWord::nil())));
        };
        if let Some(ov) = overflow {
            let result = match &mut done {
                Some(Ok(w)) => Some(w),
                Some(Err(CoreBifFailure::Fast(_, w) | CoreBifFailure::Cold { reason: w, .. })) => {
                    Some(w)
                }
                _ => None,
            };
            bif.collect_overflow(env, &ov, result);
        }
        // A slice that bills nothing still costs a reduction, so a BIF cannot
        // keep the slot without spending its budget.
        *reds = reds.saturating_sub(spent.max(1));
        if let Some(done) = done {
            return YieldedSlices::Done(done);
        }
        if declined {
            return YieldedSlices::Declined;
        }
        if gave_up {
            return YieldedSlices::GaveUp;
        }
    }
}

/// Finishes a yielding BIF's work in this turn, for callers that cannot give
/// the turn up, and bills that work to the turn's balance (past the slice, as
/// overdraft); any other result passes through. A request to give the turn up is
/// moot here: the work runs to its end.
fn finish_yielding_inline(
    env: &mut InterpTurnEnv<'_, '_>,
    result: Result<RawWord, CoreBifFailure>,
) -> Result<RawWord, CoreBifFailure> {
    let Err(CoreBifFailure::Yield(mut bif)) = result else {
        return result;
    };
    let mut spent = 0u64;
    let finished = loop {
        let mut budget = u32::MAX;
        let slices = run_yielding_slices(env, &mut bif, &mut budget);
        spent += u64::from(u32::MAX - budget);
        match slices {
            YieldedSlices::Done(done) => break done,
            YieldedSlices::Declined => break Err(CoreBifFailure::Declined),
            YieldedSlices::Unfinished | YieldedSlices::GaveUp => {}
        }
    };
    bill_reductions(env.reductions_left, env.cold_suspended, spent);
    finished
}

/// A call whose BIF yielded: runs its slices with the turn's remaining
/// reductions and returns its result, or parks it on the process to resume
/// before the process's next instruction, as OTP's `BIF_TRAP` does, so that
/// other processes run in between.
///
/// `mfa` is the BIF's `{Module, Function, Arity}`; while the call is parked
/// the process is in its trap export (`ParkedBif::trap_mfa`).
fn park_or_finish_yielding_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    mfa: (u32, u32, u8),
    is_tail: bool,
    mut bif: Box<YieldingBif>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    match run_yielding_slices(env, &mut bif, reds) {
        YieldedSlices::Done(Ok(mut val)) => {
            if crate::interp::has_isolate_quota_refusal(env) {
                return crate::interp::handle_isolate_quota_refusal(env, pc, *reds).map(Some);
            }
            if dreamvm_core_heap::quota::has_active_isolate_quota() {
                let over = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                    acct.binary_live_bytes() > acct.quota().max_binary_bytes
                        || acct.total_live_bytes() > acct.quota().max_total_bytes
                })
                .unwrap_or(false);
                if over {
                    bif.collect_finished(env, &mut val);
                    let _ = crate::interp::take_isolate_quota_refusal(env);
                    let still_over = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                        if acct.binary_live_bytes() > acct.quota().max_binary_bytes {
                            let _ = acct.enforce_binary_bytes(1);
                            true
                        } else if acct.total_live_bytes() > acct.quota().max_total_bytes {
                            let _ = acct.check_total_bytes(1);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                    if still_over {
                        // Frees the result; the exception still names the arguments.
                        bif.collect_finished(env, &mut RawWord::nil());
                        let _ = crate::interp::take_isolate_quota_refusal(env);
                        if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                            *env.pc = pc as u32;
                            *env.reductions_left = 0;
                            return Err(TurnOutcome::YIELD);
                        }
                        let mut args = ArgRegs::copy_of(&bif.args);
                        let arity = bif.args.len();
                        return raise_core_bif_failure(
                            env,
                            pc,
                            *reds,
                            CoreBifFailure::Fast(BifErr::SystemLimit, RawWord::nil()),
                            mfa.0,
                            mfa.1,
                            args.as_mut_slice(),
                            arity,
                        )
                        .map(Some);
                    }
                }
            }
            if exceeds_max_heap_kill(env) {
                *env.pc = pc as u32;
                *env.reductions_left = *reds;
                return Err(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED));
            }
            finish_bif_call_return(env, pc, reds, val, is_tail, kctx)
        }
        YieldedSlices::Done(Err(failure)) => {
            if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                *env.pc = pc as u32;
                *env.reductions_left = 0;
                return Err(TurnOutcome::YIELD);
            }
            let mut args = ArgRegs::copy_of(&bif.args);
            let arity = bif.args.len();
            raise_core_bif_failure(
                env,
                pc,
                *reds,
                failure,
                mfa.0,
                mfa.1,
                args.as_mut_slice(),
                arity,
            )
            .map(Some)
        }
        YieldedSlices::Declined => {
            env.reserve_x_regs(bif.args.len());
            env.regs[..bif.args.len()].copy_from_slice(&bif.args);
            continue_declined_call(env, pc, reds, mfa, is_tail, kctx)
        }
        unfinished @ (YieldedSlices::Unfinished | YieldedSlices::GaveUp) => {
            let YieldingBif { work, args, roots } = *bif;
            let trap_mfa = match (work.trap_mfa(), env.atoms) {
                (Some((m, f, a)), Some(atoms)) => (atoms.intern(m), atoms.intern(f), a),
                _ => mfa,
            };
            ensure_cold_state(env.cold_suspended).parked_bif =
                Some(dreamvm_core_actor::ParkedBif {
                    work: Box::new(ParkedSlices(work)),
                    args,
                    roots,
                    mfa,
                    trap_mfa,
                    call_pc: pc as u32,
                    is_tail,
                    charges_return: is_tail,
                    collect_first: matches!(unfinished, YieldedSlices::GaveUp),
                });
            *env.pc = pc as u32;
            // A call that gave up the turn leaves the rest of it unspent, as
            // `ERTS_VBUMP_ALL_REDS` does.
            *env.reductions_left = if matches!(unfinished, YieldedSlices::GaveUp) {
                *reds
            } else {
                0
            };
            Err(TurnOutcome::YIELD)
        }
    }
}

/// Applies a completed or raised native activation's [`dreamvm_core_actor::AsyncFunOutcome`]
/// directly onto a restored [`dreamvm_core_actor::BeamHome`] (`call_site`), advancing `pc`
/// (`NextInsn`), popping `call_frames` (`TailReturn`), or raising/unwinding to the innermost
/// active `CatchFrame` without requiring any per-turn interpreter resume flag.
pub(crate) fn apply_native_outcome_to_beam(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    call_site: &dreamvm_core_actor::CommittedCallSite,
    outcome: dreamvm_core_actor::AsyncFunOutcome,
) -> Result<usize, TurnOutcome> {
    let call_pc = call_site.call_pc as usize;
    let is_tail = matches!(
        call_site.completion,
        dreamvm_core_actor::CallSiteCompletion::TailReturn
    );
    let mut reds = *env.reductions_left;
    match outcome {
        dreamvm_core_actor::AsyncFunOutcome::Returned(val) => {
            env.reserve_x_regs(1);
            let need_words = val.heap_words();
            let free_words = env.heap.young.len().saturating_sub(env.heap.young_top);
            let quota_res = if need_words > free_words
                && dreamvm_core_heap::quota::has_active_isolate_quota()
            {
                let need_bytes = need_words.saturating_mul(core::mem::size_of::<RawWord>());
                let reserved = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                    acct.try_reserve_total_bytes(need_bytes)
                });
                if matches!(reserved, Some(None)) {
                    drop(val);
                    let _ = crate::interp::take_isolate_quota_refusal(env);
                    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                        *env.pc = call_site.call_pc;
                        *env.reductions_left = 0;
                        return Err(TurnOutcome::YIELD);
                    }
                    let reason = RawWord::atom(system_limit_atom(env));
                    return match raise_reentrant_site_error(
                        env,
                        kctx,
                        call_pc,
                        reds,
                        call_site.callee_mfa,
                        is_tail,
                        call_site.site_kind,
                        reason,
                        call_site.orig_args.as_slice(),
                        None,
                        None,
                    ) {
                        Ok(Some(next_pc)) => {
                            *env.pc = next_pc as u32;
                            *env.reductions_left = reds;
                            Ok(next_pc)
                        }
                        Ok(None) => {
                            let next_pc = call_pc + 1;
                            *env.pc = next_pc as u32;
                            *env.reductions_left = reds;
                            Ok(next_pc)
                        }
                        Err(out) => Err(out),
                    };
                }
                reserved.flatten()
            } else {
                None
            };
            let val_w = val.materialize_into(env.heap);
            drop(quota_res);
            let _ = crate::interp::take_isolate_quota_refusal(env);
            if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                *env.pc = call_site.call_pc;
                *env.reductions_left = 0;
                return Err(TurnOutcome::YIELD);
            }
            if exceeds_max_heap_kill(env) {
                *env.pc = call_site.call_pc;
                return Err(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED));
            }
            match finish_bif_call_return(env, call_pc, &mut reds, val_w, is_tail, kctx) {
                Ok(Some(next_pc)) => {
                    *env.pc = next_pc as u32;
                    *env.reductions_left = reds;
                    Ok(next_pc)
                }
                Ok(None) => {
                    let next_pc = call_pc + 1;
                    *env.pc = next_pc as u32;
                    *env.reductions_left = reds;
                    Ok(next_pc)
                }
                Err(out) => Err(out),
            }
        }
        dreamvm_core_actor::AsyncFunOutcome::Raised {
            mut class_atom,
            mut reason,
            mut stacktrace,
            mut error_info_module,
        } => {
            env.reserve_x_regs(4);
            let need_words = reason.heap_words().saturating_add(
                stacktrace
                    .as_ref()
                    .map_or(0, dreamvm_core_actor::DetachedTerm::heap_words),
            );
            let free_words = env.heap.young.len().saturating_sub(env.heap.young_top);
            let quota_res = if need_words > free_words
                && dreamvm_core_heap::quota::has_active_isolate_quota()
            {
                let need_bytes = need_words.saturating_mul(core::mem::size_of::<RawWord>());
                let reserved = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                    acct.try_reserve_total_bytes(need_bytes)
                });
                if matches!(reserved, Some(None)) {
                    let _ = crate::interp::take_isolate_quota_refusal(env);
                    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                        *env.pc = call_site.call_pc;
                        *env.reductions_left = 0;
                        return Err(TurnOutcome::YIELD);
                    }
                    class_atom = ATOM_ERROR;
                    reason = dreamvm_core_actor::DetachedTerm::immediate(RawWord::atom(
                        system_limit_atom(env),
                    ));
                    stacktrace = None;
                    error_info_module = None;
                    None
                } else {
                    reserved.flatten()
                }
            } else {
                None
            };
            let reason_w = reason.materialize_into(env.heap);
            let st_w_opt = if let Some(st_det) = stacktrace {
                let base = env.saved_words.len();
                env.saved_words.push(reason_w);
                let st_w = st_det.materialize_into(env.heap);
                let r_reloc = env.saved_words.pop().unwrap_or(reason_w);
                debug_assert_eq!(env.saved_words.len(), base);
                Some((r_reloc, st_w))
            } else {
                None
            };
            drop(quota_res);
            let _ = crate::interp::take_isolate_quota_refusal(env);
            if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                *env.pc = call_site.call_pc;
                *env.reductions_left = 0;
                return Err(TurnOutcome::YIELD);
            }
            let res = if let Some((r_reloc, st_w)) = st_w_opt {
                // Path 2: Internal `BeamRaised` rethrow — preserve symbolic `X2` trace verbatim!
                raise_or_unwind_with_kctx(env, kctx, call_pc, reds, class_atom, r_reloc, Some(st_w))
            } else {
                // Native-origin exception (`BifErr`, `Codec`, or `{rust_panic, MsgBin}`):
                let (callee_m, callee_f, _) = call_site.callee_mfa;
                match (class_atom, call_site.site_kind) {
                    (
                        ATOM_ERROR,
                        dreamvm_core_actor::NativeCallSiteKind::ExportBif {
                            error_info_module: site_em,
                        },
                    ) => {
                        let em = error_info_module
                            .or(site_em)
                            .or_else(|| error_info_module_for(env.atoms, callee_m, reason_w));
                        raise_bif_error_frames_with_kctx(
                            env,
                            kctx,
                            call_pc,
                            reds,
                            reason_w,
                            (callee_m, callee_f),
                            &call_site.orig_args,
                            em,
                            None,
                            is_tail,
                        )
                    }
                    (ATOM_ERROR, dreamvm_core_actor::NativeCallSiteKind::PrivateNifStub) => {
                        let base = env.saved_words.len();
                        let arity_u = call_site.orig_args.len();
                        env.saved_words.extend_from_slice(&call_site.orig_args);
                        env.saved_words.push(reason_w);
                        let mut args_list = RawWord::nil();
                        for i in (0..arity_u).rev() {
                            let item = env.saved_words[base + i];
                            args_list = alloc_cons_gc(env, item, args_list);
                        }
                        let reason_reloc = env.saved_words[base + arity_u];
                        env.saved_words.truncate(base);
                        raise_caller_error_with_args_with_kctx(
                            env,
                            kctx,
                            call_pc,
                            reds,
                            reason_reloc,
                            args_list,
                            None,
                        )
                    }
                    _ => {
                        if is_tail {
                            let base = env.saved_words.len();
                            env.saved_words.push(reason_w);
                            let trace =
                                build_symbolic_trace(env, None, backtrace_depth(env).max(1));
                            let r_reloc = env.saved_words.pop().unwrap_or(reason_w);
                            debug_assert_eq!(env.saved_words.len(), base);
                            raise_or_unwind_with_kctx(
                                env,
                                kctx,
                                call_pc,
                                reds,
                                class_atom,
                                r_reloc,
                                Some(trace),
                            )
                        } else {
                            raise_or_unwind_with_kctx(
                                env, kctx, call_pc, reds, class_atom, reason_w, None,
                            )
                        }
                    }
                }
            };
            if let Ok(handler_pc) = res {
                *env.pc = handler_pc as u32;
                *env.reductions_left = reds;
            }
            res
        }
    }
}

/// Resumes the BIF call the process is parked in, before its next
/// instruction; `None` when it is not parked. The result continues the turn
/// after the call, or parks the call again.
pub(crate) fn resume_parked_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    reds: &mut u32,
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Option<Result<Option<usize>, TurnOutcome>> {
    let dreamvm_core_actor::ParkedBif {
        work,
        args,
        roots,
        mfa,
        trap_mfa,
        call_pc,
        is_tail,
        charges_return: _,
        collect_first: _,
    } = env.cold_suspended.as_mut()?.parked_bif.take()?;
    let work: Box<dyn core::any::Any> = work;
    if work.is::<ParkedExportTrap>() {
        return Some(trap_to_export(
            env,
            call_pc as usize,
            reds,
            BifTrap {
                mfa: trap_mfa,
                args,
            },
            is_tail,
            kctx,
        ));
    }
    if work.is::<ParkedDeclinedCall>() {
        env.reserve_x_regs(args.len());
        env.regs[..args.len()].copy_from_slice(&args);
        let pc = call_pc as usize;
        return Some(continue_declined_call(env, pc, reds, mfa, is_tail, kctx));
    }
    let ParkedSlices(work) = *work
        .downcast::<ParkedSlices>()
        .expect("only core-exec parks a BIF call");
    let bif = Box::new(YieldingBif { work, args, roots });
    Some(park_or_finish_yielding_bif(
        env,
        call_pc as usize,
        reds,
        mfa,
        is_tail,
        bif,
        kctx,
    ))
}

/// Makes the image of a returning frame's caller the turn's, so the module id and the
/// return pc that follow name the same code: the instrumented image under the debug
/// gate when line breakpoints are armed on it, else the recorded generation. `false`,
/// with the turn's image untouched, when the code server no longer holds that
/// generation, so the return address cannot be paired with any image.
pub(crate) fn enter_caller_image(
    env: &mut InterpTurnEnv<'_, '_>,
    caller_mod_id: u32,
    debug_break: bool,
) -> bool {
    let Some(cs) = env.code_server else {
        return true;
    };
    if caller_mod_id == *env.active_mod_id {
        return true;
    }
    let caller_mod = if debug_break {
        cs.instrumented_ref_for_mod_id(caller_mod_id)
            .or_else(|| cs.get_by_id(caller_mod_id))
    } else {
        cs.get_by_id(caller_mod_id)
    };
    let Some(caller_mod) = caller_mod else {
        return false;
    };
    env.enter_module(caller_mod);
    *env.active_mod_id = caller_mod_id;
    true
}

#[inline]
pub(crate) fn finish_bif_call_return(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    mut val: RawWord,
    is_tail: bool,
    mut kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    if is_tail {
        let cur_depth = env.call_frames.len() as u32;
        let bif_depth = cur_depth + 1;
        if let Some(kc) = kctx.as_deref_mut() {
            if crate::trace_ops::has_pending_return_trace(env, bif_depth) {
                // A traced BIF reports `return_to` as the function that called it,
                // tail call or not, as OTP's BIF trace wrapper does.
                let bif_site = Some((*env.active_mod_id, pc as u32));
                val = crate::trace_ops::on_return_traced(env, kc, bif_depth, val, bif_site);
            }
            if crate::trace_ops::has_pending_return_trace(env, cur_depth) {
                // Then pop the tail-calling function's own continuation so its caller
                // receives its `return_to` trace.
                let caller_site = env.call_frames.last().map(|f| (f.caller_mod_id, f.ret_pc));
                val = crate::trace_ops::on_return_traced(env, kc, cur_depth, val, caller_site);
            }
        }
        env.regs[0] = val;
        if let Some(frame) = env.call_frames.pop() {
            env.clamp_young_stack_watermark();
            let debug_break = kctx
                .as_deref()
                .is_some_and(|kc| (*kc.gates & dreamvm_core_actor::gate_bits::DEBUG_BREAK) != 0);
            if !enter_caller_image(env, frame.caller_mod_id, debug_break) {
                *env.pc = pc as u32;
                *env.reductions_left = *reds;
                return Err(TurnOutcome::fault(FAULT_BAD_CALL_FRAME));
            }
            Ok(Some(frame.ret_pc as usize))
        } else {
            *env.pc = pc as u32;
            *env.reductions_left = *reds;
            Err(TurnOutcome::completed(val))
        }
    } else {
        let bif_depth = env.call_frames.len() as u32 + 1;
        if let Some(kc) = kctx
            && crate::trace_ops::has_pending_return_trace(env, bif_depth)
        {
            let site = Some((*env.active_mod_id, pc as u32));
            val = crate::trace_ops::on_return_traced(env, kc, bif_depth, val, site);
        }
        env.regs[0] = val;
        Ok(Some(pc + 1))
    }
}

/// Dispatches a dynamic `M:F/A` call (`apply/1`, `apply_last/2`, `erlang:apply/3`, external funs).
pub fn dispatch_mfa_dynamic<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    pc: usize,
    reds: &mut u32,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
    is_tail: bool,
) -> Result<Option<usize>, TurnOutcome> {
    dispatch_mfa_dynamic_with_kernel(env, pc, reds, mod_atom, fun_atom, arity, is_tail, None)
}

/// Raises a failed fun call's `error:Reason`. A call that returns to its caller has
/// pushed its continuation before `call_fun` fails (beam_common.c), so the caller's
/// frame appears twice in the stacktrace: as the current function and as the frame the
/// call would have returned to.
fn raise_call_fun_error(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    returns: bool,
    reason: RawWord,
) -> Result<Option<usize>, TurnOutcome> {
    if returns {
        env.call_frames.push(CallFrame {
            caller_mod_id: *env.active_mod_id,
            ret_pc: (pc + 1) as u32,
            saved_base: env.saved_words.len() as u32,
            ret_dst: CALL_FRAME_BEAM_MARKER,
            saved_count: 0,
        });
    }
    raise_beam_error(env, pc, reds, ATOM_ERROR, reason).map(Some)
}

/// Calls `Handler:undefined_lambda(Module, Fun, Args)` for a fun whose module has no
/// current code, `Handler` being the process's `error_handler` flag, as `call_fun` in
/// beam_common.c does. The handler loads `Module` and applies the fun, or raises
/// `undef`. Without an exported `undefined_lambda/3` (ERTS looks it up without loading
/// the handler) the call itself fails with `undef`.
#[allow(clippy::too_many_arguments)]
fn call_undefined_lambda<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    pc: usize,
    reds: &mut u32,
    mod_atom: u32,
    fun_word: RawWord,
    call_arity: u8,
    mut is_tail: bool,
    tail_dealloc: Option<usize>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    let returns = !is_tail && tail_dealloc.is_none();
    let handler = env.atoms.and_then(|atoms| {
        let handler = env
            .cold_suspended
            .as_ref()
            .and_then(|c| c.error_handler)
            .unwrap_or_else(|| atoms.intern("error_handler"));
        let lambda = atoms.intern("undefined_lambda");
        let cs = env.code_server?;
        let dev_reload = cs.is_dev_reload_enabled();
        let has_export = cs.resolve_export(handler, lambda, 3).is_some()
            || CoreBifRegistry::resolve_atoms_checked(atoms, handler, lambda, 3, dev_reload)
                .is_some();
        has_export.then_some((handler, lambda))
    });
    let Some((handler, lambda)) = handler else {
        return raise_call_fun_error(env, pc, *reds, returns, RawWord::atom(ATOM_UNDEF));
    };
    let saved_n = (call_arity as usize).max(4);
    let prev_regs = ArgRegs::copy_of(&env.regs[..saved_n]);
    env.saved_words.push(fun_word);
    let args_list = build_args_list(env, call_arity as usize);
    let fun_word = env.saved_words.pop().unwrap_or(fun_word);
    env.reserve_x_regs(3);
    env.regs[0] = RawWord::atom(mod_atom);
    env.regs[1] = fun_word;
    env.regs[2] = args_list;
    let saved_watermark = *env.young_stack_watermark;
    let saved_tail = tail_dealloc.map(|drop_w| {
        let keep = env.saved_words.len().saturating_sub(drop_w);
        let tail = env.saved_words[keep..].to_vec();
        env.saved_words.truncate(keep);
        env.clamp_young_stack_watermark();
        is_tail = true;
        tail
    });
    let res = dispatch_mfa_dynamic_with_kernel(env, pc, reds, handler, lambda, 3, is_tail, kctx);
    if let Err(out) = &res
        && trap_reruns_call(env, out)
    {
        if let Some(tail) = saved_tail {
            env.saved_words.extend_from_slice(&tail);
            *env.young_stack_watermark = saved_watermark.min(env.saved_words.len());
        }
        env.regs[..saved_n].copy_from_slice(prev_regs.as_slice());
    }
    res
}

#[allow(clippy::too_many_arguments)]
pub fn dispatch_mfa_dynamic_with_kernel<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    pc: usize,
    reds: &mut u32,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
    is_tail: bool,
    mut kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    // `erlang:hibernate/0` is an instruction only where code calls it directly.
    // Applied, OTP runs its Erlang fallback in `erlang.erl`, so the process waits
    // inside `erlang:hibernate/0` and returns from it once woken.
    if arity == 0
        && mod_atom == ATOM_ERLANG
        && env.atoms.is_some_and(|a| a.eq_str(fun_atom, "hibernate"))
        && let Some(entered) = enter_erlang_definition(
            env,
            pc,
            reds,
            (mod_atom, fun_atom, arity),
            is_tail,
            kctx.as_deref_mut(),
        )
    {
        return entered;
    }
    dispatch_mfa_with_ic_kernel(
        env, pc, reds, mod_atom, fun_atom, arity, is_tail, None, kctx,
    )
}

/// Whether the process records its calls (`process_flag(save_calls, N)` with `N > 0`).
#[inline]
pub(crate) fn records_calls(env: &InterpTurnEnv<'_, '_>) -> bool {
    env.cold_suspended
        .as_ref()
        .is_some_and(|cold| cold.save_calls > 0)
}

/// Records `call` in the process's `save_calls` buffer, dropping the oldest entry
/// once it holds `N` (`save_calls` in `erl_trace.c`).
pub fn save_call(env: &mut InterpTurnEnv<'_, '_>, call: dreamvm_core_actor::SavedCall) {
    if let Some(cold) = env.cold_suspended.as_mut() {
        cold.record_saved_call(call);
    }
}

/// The BIF a process stopped at `pc` is about to enter.
pub(crate) fn bif_call_at(
    module: &CodeModule,
    pc: u32,
    atoms: Option<&AtomTable>,
    code_server: Option<&CodeServer>,
) -> Option<(u32, u32, u8)> {
    let insn = module.insns.get(pc as usize)?;
    let op = insn.op_byte();
    if op == Opcode::BBeamSend as u8 {
        return Some((ATOM_ERLANG, atoms?.intern("send"), 2));
    }
    if op != Opcode::BCallExt as u8 && op != Opcode::BCallExtOnly as u8 {
        return None;
    }
    let ext = module.ext_calls.get(insn.imm_u32() as usize)?;
    is_ext_call_native_bif(module, ext, atoms, code_server).then_some((
        ext.mod_atom,
        ext.fun_atom,
        ext.arity,
    ))
}

/// Dispatches an external `M:F/A` call with optional `16 B` `BifIC` inline cache.
#[allow(clippy::too_many_arguments)]
pub fn dispatch_mfa_with_ic<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    pc: usize,
    reds: &mut u32,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
    is_tail: bool,
    bif_ic: Option<&BifIC>,
) -> Result<Option<usize>, TurnOutcome> {
    dispatch_mfa_with_ic_kernel(
        env, pc, reds, mod_atom, fun_atom, arity, is_tail, bif_ic, None,
    )
}

#[allow(clippy::too_many_arguments)]
fn raise_core_bif_failure(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    failure: CoreBifFailure,
    mod_atom: u32,
    fun_atom: u32,
    args_copy: &mut [RawWord],
    arity_u: usize,
) -> Result<usize, TurnOutcome> {
    match failure {
        CoreBifFailure::Yield(_) | CoreBifFailure::Trap(_) | CoreBifFailure::Declined => {
            unreachable!("a caller parks, finishes or continues such a call before raising")
        }
        CoreBifFailure::AwaitDirty => {
            unreachable!("a dirty NIF is reached only through its NIF stub")
        }
        CoreBifFailure::Fast(err, culprit) => {
            let cause = dreamvm_core_bif::registry::take_error_cause();
            let base = env.saved_words.len();
            env.saved_words.extend_from_slice(&args_copy[..arity_u]);
            let reason = bif_err_to_reason_word(env, err, culprit);
            args_copy[..arity_u].copy_from_slice(&env.saved_words[base..]);
            env.saved_words.truncate(base);
            let em = error_info_module_for(env.atoms, mod_atom, reason);
            raise_bif_error_with_info(
                env,
                pc,
                reds,
                reason,
                mod_atom,
                fun_atom,
                &args_copy[..arity_u],
                em,
                cause.filter(|_| em.is_some()),
            )
        }
        CoreBifFailure::Cold {
            class_atom,
            reason,
            is_nif_error,
        } => {
            let cause = dreamvm_core_bif::registry::take_error_cause();
            if class_atom == ATOM_ERROR {
                let em = if is_nif_error {
                    None
                } else {
                    error_info_module_for(env.atoms, mod_atom, reason)
                };
                raise_bif_error_with_info(
                    env,
                    pc,
                    reds,
                    reason,
                    mod_atom,
                    fun_atom,
                    &args_copy[..arity_u],
                    em,
                    cause.filter(|_| em.is_some()),
                )
            } else {
                raise_beam_error(env, pc, reds, class_atom, reason)
            }
        }
    }
}

const MAX_REENTRANT_PANIC_MSG_BYTES: usize = 4096;

fn truncate_reentrant_panic_msg(msg: &str) -> &str {
    if msg.len() <= MAX_REENTRANT_PANIC_MSG_BYTES {
        return msg;
    }
    let mut end = MAX_REENTRANT_PANIC_MSG_BYTES;
    while end > 0 && !msg.is_char_boundary(end) {
        end -= 1;
    }
    &msg[..end]
}

#[allow(clippy::too_many_arguments)]
fn raise_reentrant_site_error(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    pc: usize,
    reds: u32,
    (mod_atom, fun_atom, _arity): (u32, u32, u8),
    is_tail: bool,
    site_kind: dreamvm_core_actor::NativeCallSiteKind,
    reason_w: RawWord,
    args_slice: &[RawWord],
    err_info_mod: Option<&str>,
    cause: Option<&str>,
) -> Result<Option<usize>, TurnOutcome> {
    match site_kind {
        dreamvm_core_actor::NativeCallSiteKind::PrivateNifStub => {
            let base = env.saved_words.len();
            let arity_u = args_slice.len();
            env.saved_words.extend_from_slice(args_slice);
            env.saved_words.push(reason_w);
            let mut args_list = RawWord::nil();
            for i in (0..arity_u).rev() {
                let item = env.saved_words[base + i];
                args_list = alloc_cons_gc(env, item, args_list);
            }
            let reason_reloc = env.saved_words[base + arity_u];
            env.saved_words.truncate(base);
            raise_caller_error_with_args_with_kctx(
                env,
                kctx,
                pc,
                reds,
                reason_reloc,
                args_list,
                None,
            )
            .map(Some)
        }
        _ => raise_bif_error_frames_with_kctx(
            env,
            kctx,
            pc,
            reds,
            reason_w,
            (mod_atom, fun_atom),
            args_slice,
            err_info_mod,
            cause.filter(|_| err_info_mod.is_some()),
            is_tail,
        )
        .map(Some),
    }
}

#[allow(clippy::too_many_arguments)]
fn raise_reentrant_panic(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
    pc: usize,
    reds: &mut u32,
    atoms: &AtomTable,
    mfa: (u32, u32, u8),
    is_tail: bool,
    site_kind: dreamvm_core_actor::NativeCallSiteKind,
    orig_args: &mut [RawWord],
    msg: &str,
) -> Result<Option<usize>, TurnOutcome> {
    let _ = crate::interp::take_isolate_quota_refusal(env);
    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
        *env.pc = pc as u32;
        *env.reductions_left = 0;
        return Err(TurnOutcome::YIELD);
    }
    if exceeds_max_heap_kill(env) {
        *reds = reds.saturating_sub(1);
        *env.pc = pc as u32;
        *env.reductions_left = *reds;
        return Err(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED));
    }
    *reds = reds.saturating_sub(1);
    let truncated = truncate_reentrant_panic_msg(msg);
    let base = env.saved_words.len();
    env.saved_words.extend_from_slice(orig_args);
    let bin_w = match alloc_binary_gc(env, truncated.as_bytes()) {
        Ok(w) => w,
        Err(out) => {
            env.saved_words.truncate(base);
            return Err(out);
        }
    };
    let reason_w = alloc_tuple_gc(env, &[RawWord::atom(atoms.intern("rust_panic")), bin_w]);
    orig_args.copy_from_slice(&env.saved_words[base..]);
    env.saved_words.truncate(base);
    raise_reentrant_site_error(
        env, kctx, pc, *reds, mfa, is_tail, site_kind, reason_w, orig_args, None, None,
    )
}

/// Strictly ordered one-shot admission, decode, commit, and staging path for a
/// same-pid BEAM-reentrant `#[bif]` call (`Async`, `Fiber`, or `Thread`).
///
/// Never replays `(reent.start)(...)` under provisional-quota GC retry.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn stage_reentrant_bif_call(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    atoms: &AtomTable,
    mfa: (u32, u32, u8),
    is_tail: bool,
    site_kind: dreamvm_core_actor::NativeCallSiteKind,
    snap: &CoreBifRowSnapshot,
    reent: ReentrantBifEntry,
    mut kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    use dreamvm_core_actor::ReentrantBifReserveErr;
    use dreamvm_core_bif::registry::{fallback_ets_registry, fallback_resource_table};

    let (mod_atom, fun_atom, arity) = mfa;
    let arity_u = arity as usize;

    // 1. SandboxPolicy schedule gate (before any decode or admission mutation).
    if env
        .code_server
        .is_some_and(|cs| !reentrant_row_allowed(cs, snap, reent))
    {
        notify_sandbox_mfa_denied(atoms, mod_atom, fun_atom, arity);
        let args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
        *reds = reds.saturating_sub(1);
        return raise_reentrant_site_error(
            env,
            kctx,
            pc,
            *reds,
            mfa,
            is_tail,
            site_kind,
            RawWord::atom(ATOM_UNDEF),
            args_copy.as_slice(),
            None,
            None,
        );
    }

    // 2. Kernel context gate (bare interpreter without scheduler shard -> `notsup`).
    let Some(kc_ref) = kctx.as_deref() else {
        let args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
        *reds = reds.saturating_sub(1);
        return raise_reentrant_site_error(
            env,
            None,
            pc,
            *reds,
            mfa,
            is_tail,
            site_kind,
            RawWord::atom(atoms.intern("notsup")),
            args_copy.as_slice(),
            None,
            None,
        );
    };

    // 3. Cross-language activation nesting ceiling (`MAX_ACTIVATION_DEPTH = 64`).
    if !can_nest_native_call(env) {
        let args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
        *reds = reds.saturating_sub(1);
        let reason = RawWord::atom(system_limit_atom(env));
        return raise_reentrant_site_error(
            env,
            kctx,
            pc,
            *reds,
            mfa,
            is_tail,
            site_kind,
            reason,
            args_copy.as_slice(),
            None,
            None,
        );
    }

    // 4. Clone `subs = kctx.dir.subsystems()` ONCE so reserve and commit hit the same authority.
    let origin_slot = kc_ref
        .dir
        .slot_for_pid(env.self_pid)
        .map_or(0, |s| s.native_origin_slot());
    let Some(subs) = kc_ref.dir.subsystems() else {
        let args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
        *reds = reds.saturating_sub(1);
        return raise_reentrant_site_error(
            env,
            kctx,
            pc,
            *reds,
            mfa,
            is_tail,
            site_kind,
            RawWord::atom(atoms.intern("notsup")),
            args_copy.as_slice(),
            None,
            None,
        );
    };

    // 5. Fallible `orig_args` allocation checked against active isolate quota before reserving.
    let orig_args_bytes = arity_u.saturating_mul(core::mem::size_of::<RawWord>());
    let quota_res = if orig_args_bytes > 0 && dreamvm_core_heap::quota::has_active_isolate_quota() {
        let reserved = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
            acct.try_reserve_total_bytes(orig_args_bytes)
        });
        if matches!(reserved, Some(None)) {
            if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                *env.pc = pc as u32;
                *env.reductions_left = 0;
                return Err(TurnOutcome::YIELD);
            }
            let args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
            *reds = reds.saturating_sub(1);
            let reason = RawWord::atom(system_limit_atom(env));
            return raise_reentrant_site_error(
                env,
                kctx,
                pc,
                *reds,
                mfa,
                is_tail,
                site_kind,
                reason,
                args_copy.as_slice(),
                None,
                None,
            );
        }
        reserved.flatten()
    } else {
        None
    };
    let mut orig_args: dreamvm_core_heap::ProcWordVec = Vec::new_in(OriginAlloc::new());
    if orig_args.try_reserve_exact(arity_u).is_err() {
        drop(quota_res);
        if dreamvm_core_heap::quota::is_current_isolate_terminated() {
            *env.pc = pc as u32;
            *env.reductions_left = 0;
            return Err(TurnOutcome::YIELD);
        }
        let args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
        *reds = reds.saturating_sub(1);
        let reason = RawWord::atom(system_limit_atom(env));
        return raise_reentrant_site_error(
            env,
            kctx,
            pc,
            *reds,
            mfa,
            is_tail,
            site_kind,
            reason,
            args_copy.as_slice(),
            None,
            None,
        );
    }
    orig_args.extend_from_slice(&env.regs[..arity_u]);
    drop(quota_res);

    // 6. Upfront non-blocking subsystem reservation (thread permit / persistent fiber stack quota).
    let reservation = match subs.reserve_reentrant_bif(env.self_pid, reent.schedule) {
        Ok(guard) => guard,
        Err(err) => {
            let reason_atom = match err {
                ReentrantBifReserveErr::Unsupported | ReentrantBifReserveErr::FeatureDisabled => {
                    atoms.intern("notsup")
                }
                ReentrantBifReserveErr::SystemLimit => system_limit_atom(env),
            };
            *reds = reds.saturating_sub(1);
            return raise_reentrant_site_error(
                env,
                kctx,
                pc,
                *reds,
                mfa,
                is_tail,
                site_kind,
                RawWord::atom(reason_atom),
                orig_args.as_slice(),
                None,
                None,
            );
        }
    };

    // 7. One-shot argument decode inside `with_bif_ctx` + `catch_unwind` (zero replay loop).
    let _ = take_bif_extra_reductions();
    dreamvm_core_bif::registry::clear_bif_call_meta();
    let (ets_ref, res_ref, pt_ref) = match env.code_server {
        Some(cs) => (&cs.ets, &cs.resources, Some(&cs.persistent_terms)),
        None => (fallback_ets_registry(), fallback_resource_table(), None),
    };
    let self_pid = env.self_pid;
    let reductions_remaining = *reds;
    let schedulers = env.code_server.map_or(1, |cs| {
        cs.schedulers.load(core::sync::atomic::Ordering::Acquire)
    });
    let non_trusted_mask;
    let (sandbox_surface, bif_visibility) = match env.code_server {
        Some(cs) if !cs.is_sandbox_trusted() => {
            non_trusted_mask = cs.bif_visibility_mask();
            (cs.sandbox_surface(), &non_trusted_mask)
        }
        _ => (
            dreamvm_core_bif::SandboxSurface::TrustedNode,
            &dreamvm_core_bif::TRUSTED_BIF_VISIBILITY_MASK,
        ),
    };
    let decode_attempt = env.heap.with_bif_ctx(|ctx| {
        let n = orig_args.len().min(MAX_ARG);
        let mut small_args = [dreamvm_core_bif::BifVal::nil(); 6];
        let wide_args: Vec<dreamvm_core_bif::BifVal<'_>>;
        let arg_slice: &[dreamvm_core_bif::BifVal<'_>] = if n <= 6 {
            for i in 0..n {
                small_args[i] = ctx.brand_raw(orig_args[i]);
            }
            &small_args[..n]
        } else {
            wide_args = orig_args[..n].iter().map(|&w| ctx.brand_raw(w)).collect();
            &wide_args
        };
        ctx.reductions_remaining = reductions_remaining;
        ctx.can_park = false;
        let mut cenv = CoreBifEnv {
            ctx,
            meta: dreamvm_core_bif::CoreBifMeta {
                raise_term: dreamvm_core_bif::yielding::raise_bif_term,
                self_pid,
                atoms,
                ets: ets_ref,
                resources: res_ref,
                persistent_terms: pt_ref,
                regex_cache: env.code_server.map(|cs| &cs.regex_cache),
                extensions: env
                    .code_server
                    .filter(|_| snap.dylib_gen == 0)
                    .map(|cs| &*cs.extensions),
                is_dev_leaf: snap.dylib_gen != 0,
                schedulers,
                sandbox_surface,
                bif_visibility,
            },
            bad_culprit: RawWord::nil(),
        };
        let _caught = dreamvm_resources::CaughtDispatch::new();
        let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
        let _active_pid_guard =
            dreamvm_resources::core_resource::enter_active_actor_pid(self_pid.0);
        let call_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (reent.start)(
                &mut cenv,
                arg_slice,
                self_pid,
                snap.dylib_gen,
                reent.dev_entry_id,
            )
        }));
        (call_res, cenv.bad_culprit)
    });
    take_turn_signals(kctx.as_deref_mut().map(|k| &mut *k.events));
    let _ = take_bif_extra_reductions();

    let Some(((call_res, mut bad_culprit), overflow)) = decode_attempt else {
        drop(reservation);
        dreamvm_core_bif::registry::clear_bif_call_meta();
        *reds = reds.saturating_sub(1);
        let reason = RawWord::atom(system_limit_atom(env));
        return raise_reentrant_site_error(
            env,
            kctx,
            pc,
            *reds,
            mfa,
            is_tail,
            site_kind,
            reason,
            orig_args.as_slice(),
            None,
            None,
        );
    };

    if let Some(ov) = overflow {
        let base = env.saved_words.len();
        env.saved_words.extend_from_slice(&orig_args);
        env.saved_words.push(bad_culprit);
        gc_turn_roots(env, Some(&ov), 0);
        bad_culprit = env.saved_words.pop().unwrap_or(bad_culprit);
        orig_args.copy_from_slice(&env.saved_words[base..]);
        env.saved_words.truncate(base);
    }

    let prepared = match call_res {
        Ok(Ok(prepared)) => {
            dreamvm_core_bif::registry::clear_bif_call_meta();
            prepared
        }
        Ok(Err(ReentrantStartErr::Fast(bif_err))) => {
            let cause = dreamvm_core_bif::registry::take_error_cause();
            drop(reservation);
            let _ = crate::interp::take_isolate_quota_refusal(env);
            if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                *env.pc = pc as u32;
                *env.reductions_left = 0;
                return Err(TurnOutcome::YIELD);
            }
            if exceeds_max_heap_kill(env) {
                *reds = reds.saturating_sub(1);
                *env.pc = pc as u32;
                *env.reductions_left = *reds;
                return Err(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED));
            }
            *reds = reds.saturating_sub(1);
            let base = env.saved_words.len();
            env.saved_words.extend_from_slice(&orig_args);
            let reason_w = bif_err_to_reason_word(env, bif_err, bad_culprit);
            orig_args.copy_from_slice(&env.saved_words[base..]);
            env.saved_words.truncate(base);
            let em = match site_kind {
                dreamvm_core_actor::NativeCallSiteKind::ExportBif { error_info_module } => reent
                    .error_info_module
                    .or(error_info_module)
                    .or_else(|| error_info_module_for(Some(atoms), mod_atom, reason_w)),
                _ => None,
            };
            return raise_reentrant_site_error(
                env,
                kctx,
                pc,
                *reds,
                mfa,
                is_tail,
                site_kind,
                reason_w,
                orig_args.as_slice(),
                em,
                cause,
            );
        }
        Ok(Err(ReentrantStartErr::Panicked(msg))) => {
            dreamvm_core_bif::registry::clear_bif_call_meta();
            drop(reservation);
            return raise_reentrant_panic(
                env,
                kctx,
                pc,
                reds,
                atoms,
                mfa,
                is_tail,
                site_kind,
                orig_args.as_mut_slice(),
                &msg,
            );
        }
        Err(payload) => {
            dreamvm_core_bif::registry::clear_bif_call_meta();
            let msg_owned = {
                let msg_str = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("non-string panic payload");
                truncate_reentrant_panic_msg(msg_str).to_owned()
            };
            {
                let _caught = dreamvm_resources::CaughtDispatch::new();
                let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
                crate::polyglot::dispose_panic_payload(payload);
            }
            drop(reservation);
            return raise_reentrant_panic(
                env,
                kctx,
                pc,
                reds,
                atoms,
                mfa,
                is_tail,
                site_kind,
                orig_args.as_mut_slice(),
                &msg_owned,
            );
        }
    };

    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
        crate::polyglot::drop_contained(origin_slot, prepared);
        drop(reservation);
        *env.pc = pc as u32;
        *env.reductions_left = 0;
        return Err(TurnOutcome::YIELD);
    }
    if exceeds_max_heap_kill(env) {
        crate::polyglot::drop_contained(origin_slot, prepared);
        drop(reservation);
        *env.pc = pc as u32;
        *env.reductions_left = *reds;
        return Err(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED));
    }
    if crate::interp::take_isolate_quota_refusal(env) {
        crate::polyglot::drop_contained(origin_slot, prepared);
        drop(reservation);
        *reds = reds.saturating_sub(1);
        let reason = RawWord::atom(system_limit_atom(env));
        return raise_reentrant_site_error(
            env,
            kctx,
            pc,
            *reds,
            mfa,
            is_tail,
            site_kind,
            reason,
            orig_args.as_slice(),
            None,
            None,
        );
    }

    // 8. Commit into `NativeEntryPayload::ReadyHome` using the same `subs` handle.
    let activation_id = dreamvm_core_actor::alloc_activation_id();
    let payload = match subs.commit_reentrant_bif(
        env.self_pid,
        activation_id,
        reent.schedule,
        reservation,
        prepared,
        mfa,
    ) {
        Ok(payload) => payload,
        Err(err) => {
            let reason_atom = match err {
                ReentrantBifReserveErr::Unsupported | ReentrantBifReserveErr::FeatureDisabled => {
                    atoms.intern("notsup")
                }
                ReentrantBifReserveErr::SystemLimit => system_limit_atom(env),
            };
            *reds = reds.saturating_sub(1);
            return raise_reentrant_site_error(
                env,
                kctx,
                pc,
                *reds,
                mfa,
                is_tail,
                site_kind,
                RawWord::atom(reason_atom),
                orig_args.as_slice(),
                None,
                None,
            );
        }
    };

    // 9. Charge 1 reduction, clamp stack watermark, stage native entry, and exit turn.
    *reds = reds.saturating_sub(1);
    env.clamp_young_stack_watermark();
    let completion = if is_tail {
        dreamvm_core_actor::CallSiteCompletion::TailReturn
    } else {
        dreamvm_core_actor::CallSiteCompletion::NextInsn {
            ret_pc: (pc + 1) as u32,
        }
    };
    let cold = env
        .cold_suspended
        .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty);
    cold.staged_native_entry = Some(dreamvm_core_actor::StagedNativeEntry {
        call_site: dreamvm_core_actor::CommittedCallSite {
            callee_mfa: mfa,
            caller_mod_id: *env.active_mod_id,
            call_pc: pc as u32,
            completion,
            site_kind,
            orig_args,
        },
        payload,
    });
    *env.pc = pc as u32;
    *env.reductions_left = *reds;
    Err(TurnOutcome::ENTER_NATIVE)
}

#[inline]
fn take_parked_dirty_snapshot_at(
    cold: &mut Option<Box<ColdSuspendedState, OriginAlloc<Processes>>>,
    mod_id: u32,
    pc: usize,
    mfa: (u32, u32, u8),
) -> Option<(usize, CoreBifRowSnapshot)> {
    let cold = cold.as_deref_mut()?;
    let matches = cold
        .parked_dirty_snapshot
        .as_ref()
        .is_some_and(|p| p.mod_id == mod_id && p.pc == pc as u32 && p.mfa == mfa);
    if matches {
        cold.parked_dirty_snapshot
            .take()
            .map(|p| (p.slot, p.snapshot))
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_dispatched_core_bif_result(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    (mod_atom, fun_atom, arity): (u32, u32, u8),
    is_tail: bool,
    args_slice: &mut [RawWord],
    arity_u: usize,
    core_res: Result<RawWord, CoreBifFailure>,
    dirty_snap: Option<(usize, CoreBifRowSnapshot)>,
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    if matches!(core_res, Err(CoreBifFailure::Declined)) {
        let mfa = (mod_atom, fun_atom, arity);
        return continue_declined_call(env, pc, reds, mfa, is_tail, kctx);
    }
    charge_bif_call(reds, env.cold_suspended);
    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
        *env.pc = pc as u32;
        *env.reductions_left = 0;
        return Err(TurnOutcome::YIELD);
    }
    match core_res {
        Ok(val) => {
            if exceeds_max_heap_kill(env) {
                *env.pc = pc as u32;
                *env.reductions_left = *reds;
                return Err(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED));
            }
            finish_bif_call_return(env, pc, reds, val, is_tail, kctx)
        }
        Err(CoreBifFailure::Yield(bif)) => {
            let mfa = (mod_atom, fun_atom, arity);
            park_or_finish_yielding_bif(env, pc, reds, mfa, is_tail, bif, kctx)
        }
        Err(CoreBifFailure::Trap(trap)) => trap_to_export(env, pc, reds, *trap, is_tail, kctx),
        Err(CoreBifFailure::AwaitDirty) => {
            if let Some((slot, snapshot)) = dirty_snap {
                ensure_cold_state(env.cold_suspended).parked_dirty_snapshot =
                    Some(dreamvm_core_actor::ParkedDirtySnapshot {
                        slot,
                        mod_id: *env.active_mod_id,
                        pc: pc as u32,
                        mfa: (mod_atom, fun_atom, arity),
                        snapshot,
                    });
            }
            *env.pc = pc as u32;
            *env.reductions_left = *reds;
            Err(TurnOutcome {
                kind: dreamvm_core_actor::TurnKind::Trap,
                payload: DIRTY_NIF_WAIT_TRAP,
            })
        }
        // A quota that refused the failed call's memory outranks the failure it left.
        Err(_) if crate::interp::has_isolate_quota_refusal(env) => {
            crate::interp::handle_isolate_quota_refusal(env, pc, *reds).map(Some)
        }
        Err(failure) => raise_core_bif_failure(
            env, pc, *reds, failure, mod_atom, fun_atom, args_slice, arity_u,
        )
        .map(Some),
    }
}

/// Trap payload of a process parked on its own running dirty NIF job.
pub(crate) const DIRTY_NIF_WAIT_TRAP: u64 = u64::from_be_bytes(*b"DIRTYNIF");

/// Evaluates `nif_start` (`Opcode::BNop` with `flags == 1`) at the entry of a `.beam` NIF stub.
/// If a public or `PrivateNif` `CoreBifRegistry` entry exists for `(module.name_atom, fun_atom, arity)`,
/// executes it natively (with `O(1)` `BifIC` slot caching) and returns immediately (`is_tail = true`);
/// otherwise falls through (`pc + 1`) to the compiler-emitted `erlang:nif_error(undef)` stub.
pub fn eval_nif_start_with_kernel(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    func_idx: usize,
    bif_ic_idx: usize,
    mut kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    let Some(atoms) = env.atoms else {
        return Ok(Some(pc + 1));
    };
    let Some(fdesc) = env.module.functions.get(func_idx) else {
        return Ok(Some(pc + 1));
    };
    let mod_atom = env.module.name_atom;
    let fun_atom = fdesc.fun_atom;
    let arity = fdesc.arity;
    let arity_u = arity as usize;
    let mut args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
    let args_copy = args_copy.as_mut_slice();

    let (core_res, pending_dirty_snap) = if let Some((slot, snap)) = take_parked_dirty_snapshot_at(
        env.cold_suspended,
        *env.active_mod_id,
        pc,
        (mod_atom, fun_atom, arity),
    ) {
        // Resuming an already-admitted Gen 1 dynamic dev raw dirty NIF after
        // `DIRTY_NIF_WAIT_TRAP`: execute the pinned snapshot even if a later hot
        // reload retired the slot or switched it to a reentrant BIF.
        *env.reductions_left = *reds;
        let res = eval_core_bif_snapshot(env, atoms, slot, &snap, args_copy);
        (res, Some((slot, snap)))
    } else {
        if !sandbox_allows_mfa(env.code_server, atoms, mod_atom, fun_atom, arity) {
            notify_sandbox_mfa_denied(atoms, mod_atom, fun_atom, arity);
            *reds = reds.saturating_sub(1);
            return raise_bif_error_frames_with_kctx(
                env,
                kctx,
                pc,
                *reds,
                RawWord::atom(ATOM_UNDEF),
                (mod_atom, fun_atom),
                args_copy,
                None,
                None,
                true,
            )
            .map(Some);
        }
        // Only a dev-reload VM calls NIFs that a `dreamvm dev` crate generation registered.
        let dev_reload = env.code_server.is_some_and(|cs| cs.is_dev_reload_enabled());
        let bif_ic = env.module.bif_ics.get(bif_ic_idx);
        let slot_opt = if let Some(ic) = bif_ic {
            match ic.probe_slot() {
                Some(Some(slot)) => {
                    if env
                        .code_server
                        .is_some_and(|cs| !cs.is_bif_slot_allowed(slot))
                    {
                        None
                    } else {
                        Some(slot)
                    }
                }
                Some(None) => {
                    if dev_reload {
                        let resolved = CoreBifRegistry::resolve_nif_stub_atoms(
                            atoms, mod_atom, fun_atom, arity, true,
                        );
                        if resolved.is_some() {
                            ic.populate_slot(resolved);
                        }
                        resolved
                    } else {
                        None
                    }
                }
                None => {
                    let resolved = CoreBifRegistry::resolve_nif_stub_atoms(
                        atoms, mod_atom, fun_atom, arity, dev_reload,
                    );
                    ic.populate_slot(resolved);
                    resolved
                }
            }
        } else {
            CoreBifRegistry::resolve_nif_stub_atoms(atoms, mod_atom, fun_atom, arity, dev_reload)
        };
        let Some(slot) = slot_opt else {
            return Ok(Some(pc + 1));
        };
        if env
            .code_server
            .is_some_and(|cs| !cs.is_bif_slot_allowed(slot))
        {
            notify_sandbox_mfa_denied(atoms, mod_atom, fun_atom, arity);
            *reds = reds.saturating_sub(1);
            return raise_bif_error_frames_with_kctx(
                env,
                kctx,
                pc,
                *reds,
                RawWord::atom(ATOM_UNDEF),
                (mod_atom, fun_atom),
                args_copy,
                None,
                None,
                true,
            )
            .map(Some);
        }
        if is_registry_bif_slot(slot) && CoreBifRegistry::parks_caller(slot) {
            let Some(snap) = CoreBifRegistry::snapshot_slot(slot, dev_reload) else {
                return Ok(Some(pc + 1));
            };
            if let Some(reent) = snap.reentrant {
                return stage_reentrant_bif_call(
                    env,
                    pc,
                    reds,
                    atoms,
                    (mod_atom, fun_atom, arity),
                    true,
                    dreamvm_core_actor::NativeCallSiteKind::PrivateNifStub,
                    &snap,
                    reent,
                    kctx,
                );
            }
            *env.reductions_left = *reds;
            let res = eval_core_bif_snapshot(env, atoms, slot, &snap, args_copy);
            let keep = CoreBifRegistry::is_dynamic_dev_slot(slot).then_some((slot, snap));
            (res, keep)
        } else {
            *env.reductions_left = *reds;
            (eval_core_bif_slot(env, atoms, slot, args_copy), None)
        }
    };
    take_turn_signals(kctx.as_deref_mut().map(|k| &mut *k.events));
    let Some(core_res) = core_res else {
        return Ok(Some(pc + 1));
    };

    charge_bif_call(reds, env.cold_suspended);
    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
        *env.pc = pc as u32;
        *env.reductions_left = 0;
        return Err(TurnOutcome::YIELD);
    }
    match core_res {
        // The stub's own body is the Erlang definition.
        Err(CoreBifFailure::Declined) => Ok(Some(pc + 1)),
        Err(CoreBifFailure::Yield(bif)) => {
            park_or_finish_yielding_bif(env, pc, reds, (mod_atom, fun_atom, arity), true, bif, kctx)
        }
        Err(CoreBifFailure::Trap(trap)) => trap_to_export(env, pc, reds, *trap, true, kctx),
        // The process parks off the scheduler while its dirty job runs, so other
        // processes, signals, and exits proceed (`erl_nif.c` `schedule_dirty_*`).
        // The stub re-runs on completion and takes the job's result.
        Err(CoreBifFailure::AwaitDirty) => {
            if let Some((slot, snapshot)) = pending_dirty_snap {
                ensure_cold_state(env.cold_suspended).parked_dirty_snapshot =
                    Some(dreamvm_core_actor::ParkedDirtySnapshot {
                        slot,
                        mod_id: *env.active_mod_id,
                        pc: pc as u32,
                        mfa: (mod_atom, fun_atom, arity),
                        snapshot,
                    });
            }
            *env.pc = pc as u32;
            *env.reductions_left = *reds;
            Err(TurnOutcome {
                kind: dreamvm_core_actor::TurnKind::Trap,
                payload: DIRTY_NIF_WAIT_TRAP,
            })
        }
        Ok(val) => {
            if exceeds_max_heap_kill(env) {
                *env.pc = pc as u32;
                *env.reductions_left = *reds;
                return Err(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED));
            }
            finish_bif_call_return(env, pc, reds, val, true, kctx)
        }
        Err(CoreBifFailure::Fast(err, culprit)) => {
            let base = env.saved_words.len();
            env.saved_words.extend_from_slice(&args_copy[..arity_u]);
            let reason = bif_err_to_reason_word(env, err, culprit);
            env.saved_words.push(reason);
            let mut args_list = RawWord::nil();
            for i in (0..arity_u).rev() {
                let item = env.saved_words[base + i];
                args_list = alloc_cons_gc(env, item, args_list);
            }
            let reason_reloc = env.saved_words[base + arity_u];
            env.saved_words.truncate(base);
            raise_caller_error_with_args(env, pc, *reds, reason_reloc, args_list, None).map(Some)
        }
        Err(CoreBifFailure::Cold {
            class_atom, reason, ..
        }) => {
            if class_atom == ATOM_ERROR {
                let base = env.saved_words.len();
                env.saved_words.extend_from_slice(&args_copy[..arity_u]);
                env.saved_words.push(reason);
                let mut args_list = RawWord::nil();
                for i in (0..arity_u).rev() {
                    let item = env.saved_words[base + i];
                    args_list = alloc_cons_gc(env, item, args_list);
                }
                let reason_reloc = env.saved_words[base + arity_u];
                env.saved_words.truncate(base);
                raise_caller_error_with_args(env, pc, *reds, reason_reloc, args_list, None)
                    .map(Some)
            } else {
                raise_beam_error(env, pc, *reds, class_atom, reason).map(Some)
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn dispatch_mfa_with_ic_kernel<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    pc: usize,
    reds: &mut u32,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
    is_tail: bool,
    bif_ic: Option<&BifIC>,
    mut kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    let arity_u = arity as usize;
    // Resume an already-admitted Gen 1 dynamic dev raw dirty NIF across `DIRTY_NIF_WAIT_TRAP`
    // even if a subsequent hot reload retired, privatized, or switched the slot to reentrant.
    if let Some((slot, snap)) = take_parked_dirty_snapshot_at(
        env.cold_suspended,
        *env.active_mod_id,
        pc,
        (mod_atom, fun_atom, arity),
    ) && let Some(atoms) = env.atoms
    {
        let mut args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
        let args_slice = args_copy.as_mut_slice();
        *env.reductions_left = *reds;
        let core_res = eval_core_bif_snapshot(env, atoms, slot, &snap, args_slice);
        take_turn_signals(kctx.as_deref_mut().map(|k| &mut *k.events));
        if let Some(core_res) = core_res {
            return finish_dispatched_core_bif_result(
                env,
                pc,
                reds,
                (mod_atom, fun_atom, arity),
                is_tail,
                args_slice,
                arity_u,
                core_res,
                Some((slot, snap)),
                kctx,
            );
        }
    }
    if let Some(cs) = env.code_server
        && !cs.is_sandbox_trusted()
        && let Some(atoms) = env.atoms
        && !sandbox_allows_mfa(Some(cs), atoms, mod_atom, fun_atom, arity)
    {
        notify_sandbox_mfa_denied(atoms, mod_atom, fun_atom, arity);
        let args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
        *reds = reds.saturating_sub(1);
        return raise_bif_error_frames_with_kctx(
            env,
            kctx,
            pc,
            *reds,
            RawWord::atom(ATOM_UNDEF),
            (mod_atom, fun_atom),
            args_copy.as_slice(),
            None,
            None,
            is_tail,
        )
        .map(Some);
    }
    // A parked `port_control/3` runs again for its reply, when the call is
    // recorded and traced already.
    if records_calls(env) && !crate::cluster::port_control_parked(env) {
        // Every call through an export is recorded, except `apply/2,3`, which the
        // loader turns into `apply` instructions that record only their target.
        let is_apply = (arity == 2 || arity == 3)
            && env.atoms.is_some_and(|atoms| {
                is_erlang_atom(atoms, mod_atom)
                    && atoms.with_str(fun_atom, |f| f == "apply") == Some(true)
            });
        if !is_apply {
            save_call(
                env,
                dreamvm_core_actor::SavedCall::Export {
                    module: mod_atom,
                    function: fun_atom,
                    arity,
                },
            );
        }
    }

    // A traced BIF reports its call at its export entry, before its body runs, as
    // OTP's export breakpoint does. Its `return_from` fires in `finish_bif_call_return`.
    if crate::trace_ops::breakpoints_armed(env, kctx.as_deref())
        && !crate::cluster::port_control_parked(env)
        && is_native_bif_mfa_with_cs(env.atoms, env.code_server, mod_atom, fun_atom, arity)
    {
        let depth = env.call_frames.len() as u32 + 1;
        let hit = crate::trace_ops::on_call_breakpoints(
            env,
            kctx.as_deref_mut(),
            (mod_atom, fun_atom, arity),
            true,
            depth,
            (!is_tail).then_some(pc),
        );
        if hit == crate::trace_ops::CallBreak::Reroute {
            if !is_tail {
                env.call_frames.push(CallFrame {
                    caller_mod_id: *env.active_mod_id,
                    ret_pc: (pc + 1) as u32,
                    saved_base: env.saved_words.len() as u32,
                    ret_dst: CALL_FRAME_BEAM_MARKER,
                    saved_count: 0,
                });
            }
            return enter_breakpoint_handler(
                env,
                pc,
                reds,
                (mod_atom, fun_atom, arity),
                !is_tail,
                kctx,
            );
        }
    }

    // Fast path: `16 B` `BifIC` already resolved to a `CoreBifRegistry` slot (`O(1)` atomic load,
    // zero string/HashMap lookups!). Static non-parking slots stay on the untouched fast path;
    // parking, reentrant, and dynamic `dreamvm dev` slots take a single consistent row snapshot.
    let mut skip_uncached_core_bif = false;
    if let Some(cached_slot) = bif_ic.and_then(|ic| ic.probe_slot()).flatten() {
        if is_registry_bif_slot(cached_slot) && CoreBifRegistry::parks_caller(cached_slot) {
            if let Some(atoms) = env.atoms
                && env
                    .code_server
                    .is_none_or(|cs| cs.is_bif_slot_allowed(cached_slot))
            {
                let dev_reload = env.code_server.is_some_and(|cs| cs.is_dev_reload_enabled());
                if let Some(snap) = CoreBifRegistry::snapshot_slot(cached_slot, dev_reload) {
                    if snap.is_public {
                        if let Some(reent) = snap.reentrant {
                            return stage_reentrant_bif_call(
                                env,
                                pc,
                                reds,
                                atoms,
                                (mod_atom, fun_atom, arity),
                                is_tail,
                                dreamvm_core_actor::NativeCallSiteKind::ExportBif {
                                    error_info_module: reent.error_info_module,
                                },
                                &snap,
                                reent,
                                kctx,
                            );
                        }
                        let mut args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
                        let args_slice = args_copy.as_mut_slice();
                        *env.reductions_left = *reds;
                        let core_res =
                            eval_core_bif_snapshot(env, atoms, cached_slot, &snap, args_slice);
                        take_turn_signals(kctx.as_deref_mut().map(|k| &mut *k.events));
                        if let Some(core_res) = core_res {
                            let dirty_snap = CoreBifRegistry::is_dynamic_dev_slot(cached_slot)
                                .then_some((cached_slot, snap));
                            return finish_dispatched_core_bif_result(
                                env,
                                pc,
                                reds,
                                (mod_atom, fun_atom, arity),
                                is_tail,
                                args_slice,
                                arity_u,
                                core_res,
                                dirty_snap,
                                kctx,
                            );
                        }
                    }
                    skip_uncached_core_bif = true;
                } else {
                    skip_uncached_core_bif = true;
                }
            }
        } else if let Some(atoms) = env.atoms
            && cached_slot_allowed(env.code_server, cached_slot)
        {
            let mut args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
            let args_slice = args_copy.as_mut_slice();
            *env.reductions_left = *reds;
            let _ = take_bif_extra_reductions();
            let core_res = if let Some(val) =
                try_eval_mctx_erlang_bif(env, atoms, mod_atom, fun_atom, arity, args_slice)
            {
                Some(Ok(val))
            } else {
                eval_resolved_public_bif_slot(
                    env,
                    atoms,
                    mod_atom,
                    fun_atom,
                    arity,
                    cached_slot,
                    args_slice,
                    CoreBifSite::Call,
                )
            };
            take_turn_signals(kctx.as_deref_mut().map(|k| &mut *k.events));
            if let Some(core_res) = core_res {
                return finish_dispatched_core_bif_result(
                    env,
                    pc,
                    reds,
                    (mod_atom, fun_atom, arity),
                    is_tail,
                    args_slice,
                    arity_u,
                    core_res,
                    None,
                    kctx,
                );
            }
            skip_uncached_core_bif = true;
        }
    }

    // Intercept special control & process-kernel BIFs (`erlang:apply/2,3`, `error/1,2,3`, `throw/1`,
    // `exit/1,2`, `spawn*`, `monitor/2,3`, `demonitor/1,2`, `link/1`, `unlink/1`, `process_flag/2`).
    let is_erlang = env.atoms.is_some_and(|t| is_erlang_atom(t, mod_atom));
    if is_erlang && kctx.is_some() {
        env.raising_bif = Some((mod_atom, fun_atom, arity));
        let fast_kernel = match kctx.as_deref_mut() {
            Some(kc) => try_eval_kernel_bif_by_atom(env, kc, pc, reds, fun_atom, arity),
            None => None,
        };
        env.raising_bif = None;
        if let Some(kres) = fast_kernel {
            return match kres {
                Ok(val) => {
                    *reds = reds.saturating_sub(1);
                    finish_bif_call_return(env, pc, reds, val, is_tail, kctx)
                }
                Err(Ok(handler_pc)) => {
                    *reds = reds.saturating_sub(1);
                    Ok(Some(handler_pc))
                }
                Err(Err(turn_out)) => Err(turn_out),
            };
        }
    }
    let mut inline_fname = [0u8; 64];
    let mut inline_fname_len = 0usize;
    let mut heap_fname: Option<String> = None;
    let has_fname = is_erlang
        && env
            .atoms
            .and_then(|t| {
                t.with_str(fun_atom, |s| {
                    if s.len() <= inline_fname.len() {
                        inline_fname[..s.len()].copy_from_slice(s.as_bytes());
                        inline_fname_len = s.len();
                    } else {
                        heap_fname = Some(s.to_owned());
                    }
                })
            })
            .is_some();
    if has_fname {
        let fname: &str = match &heap_fname {
            Some(s) => s.as_str(),
            None => core::str::from_utf8(&inline_fname[..inline_fname_len]).unwrap_or(""),
        };
        match (fname, arity) {
            ("apply", 2) => {
                let fun_w = env.regs[0];
                let list_w = env.regs[1];
                let Some(args) = unpack_proper_list(env.heap, list_w) else {
                    return raise_bif_error_with_frame(
                        env,
                        pc,
                        *reds,
                        RawWord::atom(ATOM_BADARG),
                        mod_atom,
                        fun_atom,
                        &[fun_w, list_w],
                        Some("erl_erts_errors"),
                    )
                    .map(Some);
                };
                if args.len() > MAX_ARG {
                    return raise_apply_beyond_max_arg(
                        env,
                        pc,
                        *reds,
                        (mod_atom, fun_atom),
                        &[fun_w, list_w],
                        ApplyTarget::Fun(fun_w, list_w),
                        &args,
                    )
                    .map(Some);
                }
                let saved_n = args.len().max(2);
                let prev_regs = ArgRegs::copy_of(&env.regs[..saved_n]);
                env.reserve_x_regs(args.len());
                env.regs[..args.len()].copy_from_slice(&args);
                let res = exec_call_fun_with_kernel(
                    env,
                    pc,
                    reds,
                    args.len() as u8,
                    fun_w,
                    is_tail,
                    kctx,
                );
                if let Err(out) = &res
                    && trap_reruns_call(env, out)
                {
                    env.regs[..saved_n].copy_from_slice(prev_regs.as_slice());
                }
                return res;
            }
            ("apply", 3) => {
                let r0 = env.regs[0];
                let r1 = env.regs[1];
                let r2 = env.regs[2];
                let Some(m_atom) = r0.as_atom() else {
                    return raise_bif_error_with_frame(
                        env,
                        pc,
                        *reds,
                        RawWord::atom(ATOM_BADARG),
                        mod_atom,
                        fun_atom,
                        &[r0, r1, r2],
                        Some("erl_erts_errors"),
                    )
                    .map(Some);
                };
                let Some(f_atom) = r1.as_atom() else {
                    return raise_bif_error_with_frame(
                        env,
                        pc,
                        *reds,
                        RawWord::atom(ATOM_BADARG),
                        mod_atom,
                        fun_atom,
                        &[r0, r1, r2],
                        Some("erl_erts_errors"),
                    )
                    .map(Some);
                };
                let Some(args) = unpack_proper_list(env.heap, r2) else {
                    return raise_bif_error_with_frame(
                        env,
                        pc,
                        *reds,
                        RawWord::atom(ATOM_BADARG),
                        mod_atom,
                        fun_atom,
                        &[r0, r1, r2],
                        Some("erl_erts_errors"),
                    )
                    .map(Some);
                };
                if args.len() > MAX_ARG {
                    return raise_apply_beyond_max_arg(
                        env,
                        pc,
                        *reds,
                        (mod_atom, fun_atom),
                        &[r0, r1, r2],
                        ApplyTarget::Mfa(m_atom, f_atom),
                        &args,
                    )
                    .map(Some);
                }
                if let Some(cs) = env.code_server {
                    let allow_target = env.atoms.is_none_or(|atoms| {
                        sandbox_allows_mfa(Some(cs), atoms, m_atom, f_atom, args.len() as u8)
                    });
                    if allow_target
                        && cs.has_autoload_candidate(m_atom)
                        && !is_native_bif_mfa_with_cs(
                            env.atoms,
                            Some(cs),
                            m_atom,
                            f_atom,
                            args.len() as u8,
                        )
                    {
                        *env.pc = pc as u32;
                        *env.reductions_left = 0;
                        *reds = 0;
                        return Err(TurnOutcome {
                            kind: dreamvm_core_actor::TurnKind::Trap,
                            payload: dreamvm_core_code::pack_autoload_trap_payload(m_atom),
                        });
                    }
                    if allow_target
                        && matches!(
                            cs.resolve_export_for_caller(
                                env.self_pid,
                                m_atom,
                                f_atom,
                                args.len() as u8
                            ),
                            ExportLookup::ParkOnLoadPending
                        )
                    {
                        *env.pc = pc as u32;
                        *env.reductions_left = 0;
                        *reds = 0;
                        return Err(TurnOutcome {
                            kind: dreamvm_core_actor::TurnKind::Trap,
                            payload: dreamvm_core_code::pack_on_load_trap_payload(
                                cs.effective_module(m_atom, f_atom, args.len() as u8),
                            ),
                        });
                    }
                }
                let saved_n = args.len().max(3);
                let prev_regs = ArgRegs::copy_of(&env.regs[..saved_n]);
                env.reserve_x_regs(args.len());
                env.regs[..args.len()].copy_from_slice(&args);
                let res = dispatch_mfa_dynamic_with_kernel(
                    env,
                    pc,
                    reds,
                    m_atom,
                    f_atom,
                    args.len() as u8,
                    is_tail,
                    kctx,
                );
                // A trap, or a send parked on a busy port or connection, re-runs this
                // `apply/3`, which must find its own arguments again.
                let reruns = env
                    .cold_suspended
                    .as_ref()
                    .is_some_and(|c| c.parked_on_busy_port);
                if let Err(out) = &res
                    && out.kind != dreamvm_core_actor::TurnKind::EnterNative
                    && (reruns || trap_reruns_call(env, out))
                {
                    env.regs[..saved_n].copy_from_slice(prev_regs.as_slice());
                }
                return res;
            }
            ("error", 1) => {
                // An exception BIF is a light BIF in OTP: its call charges the
                // entry reduction, and it never returns (`is_exit_bif`).
                *reds = reds.saturating_sub(1);
                let reason =
                    crate::trace_ops::unwind_exception_traces(env, kctx, ATOM_ERROR, env.regs[0]);
                return raise_beam_error(env, pc, *reds, ATOM_ERROR, reason).map(Some);
            }
            // `nif_error/1,2` is a BIF: its own frame tops the stacktrace, holding the
            // BIF's arguments and the `erl_erts_errors` error_info.
            ("nif_error", 1 | 2) => {
                // An exception BIF is a light BIF in OTP: its call charges the
                // entry reduction, and it never returns (`is_exit_bif`).
                *reds = reds.saturating_sub(1);
                let n = arity as usize;
                let mark = env.saved_words.len();
                env.saved_words.extend_from_slice(&env.regs[..n]);
                let reason =
                    crate::trace_ops::unwind_exception_traces(env, kctx, ATOM_ERROR, env.regs[0]);
                let bif_args = env.saved_words.split_off(mark);
                return raise_bif_error_with_info(
                    env,
                    pc,
                    *reds,
                    reason,
                    mod_atom,
                    fun_atom,
                    &bif_args,
                    Some("erl_erts_errors"),
                    None,
                )
                .map(Some);
            }
            ("error", 2) => {
                // An exception BIF is a light BIF in OTP: its call charges the
                // entry reduction, and it never returns (`is_exit_bif`).
                *reds = reds.saturating_sub(1);
                let args_l = env.regs[1];
                env.saved_words.push(args_l);
                let reason =
                    crate::trace_ops::unwind_exception_traces(env, kctx, ATOM_ERROR, env.regs[0]);
                let args_reloc = env.saved_words.pop().unwrap_or(args_l);
                return raise_caller_error_with_args(env, pc, *reds, reason, args_reloc, None)
                    .map(Some);
            }
            ("error", 3) => {
                // An exception BIF is a light BIF in OTP: its call charges the
                // entry reduction, and it never returns (`is_exit_bif`).
                *reds = reds.saturating_sub(1);
                let args_l = env.regs[1];
                let opts_l = env.regs[2];
                env.saved_words.push(args_l);
                env.saved_words.push(opts_l);
                let reason =
                    crate::trace_ops::unwind_exception_traces(env, kctx, ATOM_ERROR, env.regs[0]);
                let opts_reloc = env.saved_words.pop().unwrap_or(opts_l);
                let args_reloc = env.saved_words.pop().unwrap_or(args_l);
                return raise_caller_error_with_args(
                    env,
                    pc,
                    *reds,
                    reason,
                    args_reloc,
                    Some(opts_reloc),
                )
                .map(Some);
            }
            ("raise", 3) => {
                let class_w = env.regs[0];
                let mut reason = env.regs[1];
                let stack = env.regs[2];
                let valid_class = class_w
                    .as_atom()
                    .filter(|&a| matches!(a, ATOM_ERROR | ATOM_THROW | ATOM_EXIT));
                let is_raw_trace = env
                    .heap
                    .with_turn_read(stack, |read, bw| {
                        read.tuple_element_1based(bw, 1)
                            .is_some_and(|w| w.raw() == RawWord::CATCH_VAL)
                    })
                    .unwrap_or(false);
                *reds = reds.saturating_sub(1);
                let admitted = if valid_class.is_none() {
                    None
                } else if is_raw_trace {
                    Some(stack)
                } else {
                    env.saved_words.push(reason);
                    let admitted = admit_raise_stacktrace(env, stack);
                    reason = env.saved_words.pop().unwrap_or(reason);
                    admitted
                };
                return if let (Some(class_atom), Some(mut stack)) = (valid_class, admitted) {
                    env.saved_words.push(stack);
                    reason =
                        crate::trace_ops::unwind_exception_traces(env, kctx, class_atom, reason);
                    stack = env.saved_words.pop().unwrap_or(stack);
                    raise_or_unwind(env, pc, *reds, class_atom, reason, Some(stack)).map(Some)
                } else {
                    finish_bif_call_return(env, pc, reds, RawWord::atom(ATOM_BADARG), is_tail, kctx)
                };
            }
            ("throw", 1) => {
                // An exception BIF is a light BIF in OTP: its call charges the
                // entry reduction, and it never returns (`is_exit_bif`).
                *reds = reds.saturating_sub(1);
                let val =
                    crate::trace_ops::unwind_exception_traces(env, kctx, ATOM_THROW, env.regs[0]);
                return raise_beam_error(env, pc, *reds, ATOM_THROW, val).map(Some);
            }
            ("exit", 1) => {
                // An exception BIF is a light BIF in OTP: its call charges the
                // entry reduction, and it never returns (`is_exit_bif`).
                *reds = reds.saturating_sub(1);
                let reason =
                    crate::trace_ops::unwind_exception_traces(env, kctx, ATOM_EXIT, env.regs[0]);
                return raise_beam_error(env, pc, *reds, ATOM_EXIT, reason).map(Some);
            }
            ("put", 2) => {
                *reds = reds.saturating_sub(1);
                let old = pdict_put(env, env.regs[0], env.regs[1]);
                return finish_bif_call_return(env, pc, reds, old, is_tail, kctx);
            }
            ("get", 0) => {
                *reds = reds.saturating_sub(1);
                let all = pdict_get_all(env);
                return finish_bif_call_return(env, pc, reds, all, is_tail, kctx);
            }
            ("get", 1) => {
                *reds = reds.saturating_sub(1);
                let v = pdict_get_one(env, env.regs[0]);
                return finish_bif_call_return(env, pc, reds, v, is_tail, kctx);
            }
            ("get_keys", 0) => {
                *reds = reds.saturating_sub(1);
                let keys = pdict_get_keys(env, None);
                return finish_bif_call_return(env, pc, reds, keys, is_tail, kctx);
            }
            ("get_keys", 1) => {
                *reds = reds.saturating_sub(1);
                let keys = pdict_get_keys(env, Some(env.regs[0]));
                return finish_bif_call_return(env, pc, reds, keys, is_tail, kctx);
            }
            ("erase", 0) => {
                *reds = reds.saturating_sub(1);
                let all = pdict_erase_all(env);
                return finish_bif_call_return(env, pc, reds, all, is_tail, kctx);
            }
            ("erase", 1) => {
                *reds = reds.saturating_sub(1);
                let v = pdict_erase_one(env, env.regs[0]);
                return finish_bif_call_return(env, pc, reds, v, is_tail, kctx);
            }
            ("yield", 0) => {
                // OTP's loader turns a call to `erlang:yield/0` into `i_yield` (`ops.tab`):
                // it returns `true` and schedules the process out. The `erlang.beam` body
                // only calls `erlang:yield()` again, so it must never be entered.
                *reds = 0;
                return finish_bif_call_return(
                    env,
                    pc,
                    reds,
                    RawWord::atom(ATOM_TRUE),
                    is_tail,
                    kctx,
                );
            }
            // Another process's collection is a system task request, which
            // `erlang:garbage_collect/1` in erlang.erl sends and awaits.
            ("garbage_collect", 0) | ("garbage_collect", 1)
                if arity == 0 || env.regs[0] == env.self_pid =>
            {
                *reds = reds.saturating_sub(1);
                crate::trace_ops::run_gc_with_trace(env, kctx.as_deref_mut(), |e| {
                    e.live_x_regs().fill(RawWord::nil());
                    gc_turn_roots_full(e, 0, false);
                });
                if exceeds_max_heap_kill(env) {
                    *env.pc = pc as u32;
                    *env.reductions_left = *reds;
                    return Err(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED));
                }
                return finish_bif_call_return(
                    env,
                    pc,
                    reds,
                    RawWord::atom(ATOM_TRUE),
                    is_tail,
                    kctx,
                );
            }
            ("load_nif", 2) => {
                *reds = reds.saturating_sub(1);
                // The library's load callback runs here and may send as the caller.
                let loaded = eval_load_nif(env, pc, *reds, bif_ic.is_some());
                take_turn_signals(kctx.as_deref_mut().map(|k| &mut *k.events));
                return match loaded {
                    Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                    Err(handler_or_out) => handler_or_out.map(Some),
                };
            }
            ("system_info", 1) => {
                *reds = reds.saturating_sub(1);
                return match eval_system_info(env, kctx.as_deref(), pc, *reds) {
                    Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                    Err(handler_or_out) => handler_or_out.map(Some),
                };
            }
            ("statistics", 1) => {
                *reds = reds.saturating_sub(1);
                return match eval_statistics(env, kctx.as_deref(), pc, *reds) {
                    Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                    Err(handler_or_out) => handler_or_out.map(Some),
                };
            }
            ("memory", 0 | 1) => {
                *reds = reds.saturating_sub(1);
                return match eval_memory(env, kctx.as_deref(), pc, *reds, arity) {
                    Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                    Err(handler_or_out) => handler_or_out.map(Some),
                };
            }
            ("fun_info", 1 | 2) | ("fun_to_list" | "fun_info_mfa", 1) => {
                *reds = reds.saturating_sub(1);
                return match eval_fun_info_or_to_list(env, pc, *reds, fname, arity) {
                    Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                    Err(handler_or_out) => handler_or_out.map(Some),
                };
            }
            ("loaded", 0) => {
                *reds = reds.saturating_sub(1);
                let val = eval_erlang_loaded(env);
                return finish_bif_call_return(env, pc, reds, val, is_tail, kctx);
            }
            ("dt_spread_tag" | "dt_restore_tag", 1) => {
                *reds = reds.saturating_sub(1);
                // A VM without DTrace probes accepts a boolean to spread and
                // `true` to restore (`dt_spread_tag_1`, `dt_restore_tag_1`, bif.c).
                let arg = env.regs[0];
                let accepted = arg == RawWord::atom(ATOM_TRUE)
                    || (fname == "dt_spread_tag" && arg == RawWord::atom(ATOM_FALSE));
                if !accepted {
                    return raise_bif_error_with_frame(
                        env,
                        pc,
                        *reds,
                        RawWord::atom(ATOM_BADARG),
                        mod_atom,
                        fun_atom,
                        &[arg],
                        None,
                    )
                    .map(Some);
                }
                return finish_bif_call_return(
                    env,
                    pc,
                    reds,
                    RawWord::atom(ATOM_TRUE),
                    is_tail,
                    kctx,
                );
            }
            ("dt_get_tag" | "dt_get_tag_data", 0) | ("dt_put_tag", 1) => {
                *reds = reds.saturating_sub(1);
                return finish_bif_call_return(
                    env,
                    pc,
                    reds,
                    RawWord::atom(ATOM_UNDEFINED),
                    is_tail,
                    kctx,
                );
            }
            ("dt_prepend_vm_tag_data" | "dt_append_vm_tag_data", 1) => {
                *reds = reds.saturating_sub(1);
                return finish_bif_call_return(env, pc, reds, env.regs[0], is_tail, kctx);
            }
            ("bump_reductions", 1) => {
                let Some(n) = env.regs[0].as_small().filter(|&v| v >= 0) else {
                    return raise_bif_error_with_frame(
                        env,
                        pc,
                        *reds,
                        RawWord::atom(ATOM_BADARG),
                        mod_atom,
                        fun_atom,
                        &[env.regs[0]],
                        None,
                    )
                    .map(Some);
                };
                // A bump past the slice ends the turn and still counts in full.
                charge_reductions(env, reds, n.max(1).unsigned_abs());
                return finish_bif_call_return(
                    env,
                    pc,
                    reds,
                    RawWord::atom(ATOM_TRUE),
                    is_tail,
                    kctx,
                );
            }
            ("get_module_info", 1) | ("get_module_info", 2) => {
                *reds = reds.saturating_sub(1);
                return match eval_get_module_info(env, pc, *reds, mod_atom, fun_atom, arity) {
                    Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                    Err(handler_or_out) => handler_or_out.map(Some),
                };
            }
            ("load_module", 2) => {
                return match eval_load_binary_bif(env, pc, reds, false) {
                    Ok(val) => {
                        *reds = reds.saturating_sub(1);
                        finish_bif_call_return(env, pc, reds, val, is_tail, kctx)
                    }
                    Err(handler_or_out) => handler_or_out.map(Some),
                };
            }
            ("has_prepared_code_on_load", 1) => {
                return match eval_has_prepared_code_on_load_bif(env, pc, *reds) {
                    Ok(val) => {
                        *reds = reds.saturating_sub(1);
                        finish_bif_call_return(env, pc, reds, val, is_tail, kctx)
                    }
                    Err(handler_or_out) => handler_or_out.map(Some),
                };
            }
            ("finish_loading", 1) => {
                return match eval_finish_loading_bif(env, pc, reds) {
                    Ok(val) => {
                        *reds = reds.saturating_sub(1);
                        finish_bif_call_return(env, pc, reds, val, is_tail, kctx)
                    }
                    Err(handler_or_out) => handler_or_out.map(Some),
                };
            }
            ("check_old_code", 1) => {
                let Some(mod_a) = env.regs[0].as_atom() else {
                    return raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )
                    .map(Some);
                };
                *reds = reds.saturating_sub(1);
                let has_old = env
                    .code_server
                    .is_some_and(|cs| cs.old_id_of(mod_a).is_some());
                return finish_bif_call_return(env, pc, reds, bool_word(has_old), is_tail, kctx);
            }
            // OTP `beam_bif_load.c` `delete_module_1`: the code coordinator decides the
            // outcome and the caller re-executes this call to read it back.
            ("delete_module", 1) => {
                let (Some(mod_a), Some(cs)) = (env.regs[0].as_atom(), env.code_server) else {
                    return raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )
                    .map(Some);
                };
                let outcome =
                    poll_code_op(env, cs, pc, CodeOpKind::Delete).inspect_err(|_| *reds = 0)?;
                let Some(outcome) = outcome else {
                    let receipt = stage_code_op(env, cs, CodeOpKind::Delete, mod_a, None);
                    cs.enqueue_code_op(dreamvm_core_code::StagedCodeOp::Delete {
                        module: mod_a,
                        receipt,
                    });
                    *reds = 0;
                    return Err(await_code_op(env, pc, mod_a));
                };
                *reds = reds.saturating_sub(1);
                let result = match outcome {
                    dreamvm_core_code::CodeOpOutcome::Deleted => ATOM_TRUE,
                    dreamvm_core_code::CodeOpOutcome::NotLoaded => ATOM_UNDEFINED,
                    dreamvm_core_code::CodeOpOutcome::Purged
                    | dreamvm_core_code::CodeOpOutcome::PurgePrepared
                    | dreamvm_core_code::CodeOpOutcome::NoOldCode
                    | dreamvm_core_code::CodeOpOutcome::Loaded
                    | dreamvm_core_code::CodeOpOutcome::OnLoadFailed
                    | dreamvm_core_code::CodeOpOutcome::OnLoadPending
                    | dreamvm_core_code::CodeOpOutcome::OnLoadInProgress
                    | dreamvm_core_code::CodeOpOutcome::Refused
                    | dreamvm_core_code::CodeOpOutcome::AlreadyLoaded
                    | dreamvm_core_code::CodeOpOutcome::VmStopped => {
                        unreachable!("a delete_module caller only receives a delete outcome")
                    }
                    dreamvm_core_code::CodeOpOutcome::NotPurged => {
                        let name = env.atoms.and_then(|a| a.resolve(mod_a)).unwrap_or_default();
                        if let Some(k) = kctx {
                            report_emulator_error(
                                env,
                                k,
                                &format!(
                                    "Module {} must be purged before deleting",
                                    erts_print_atom(&name)
                                ),
                            );
                        }
                        return raise_beam_error(
                            env,
                            pc,
                            *reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARG),
                        )
                        .map(Some);
                    }
                };
                return finish_bif_call_return(env, pc, reds, RawWord::atom(result), is_tail, kctx);
            }
            ("pre_loaded", 0) => {
                *reds = reds.saturating_sub(1);
                let mut list = RawWord::nil();
                if let Some(atoms) = env.atoms {
                    for &name in dreamvm_core_code::OTP_PRELOADED_MODULES {
                        let a = RawWord::atom(atoms.intern(name));
                        env.saved_words.push(list);
                        let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                        list = alloc_cons_gc(env, a, prev);
                    }
                }
                return finish_bif_call_return(env, pc, reds, list, is_tail, kctx);
            }
            ("processes_iterator", 0) => {
                *reds = reds.saturating_sub(1);
                let tup = alloc_tuple_gc(env, &[RawWord::small(0), RawWord::nil()]);
                return finish_bif_call_return(env, pc, reds, tup, is_tail, kctx);
            }
            // `beam_bif_load.c` `finish_after_on_load_2`: the code coordinator makes the
            // pending image current (`true`) or discards it, and this call re-executes to
            // read that back.
            ("finish_after_on_load", 2) => {
                let (Some(mod_a), Some(cs)) = (env.regs[0].as_atom(), env.code_server) else {
                    return raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )
                    .map(Some);
                };
                let keep = match env.regs[1] {
                    w if w == RawWord::atom(ATOM_TRUE) => true,
                    w if w == RawWord::atom(ATOM_FALSE) => false,
                    _ => {
                        return raise_beam_error(
                            env,
                            pc,
                            *reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARG),
                        )
                        .map(Some);
                    }
                };
                let outcome = poll_code_op(env, cs, pc, CodeOpKind::FinishOnLoad)
                    .inspect_err(|_| *reds = 0)?;
                if outcome.is_none()
                    && let Some((pending_gen, _)) = cs.pending_on_load_entry(mod_a)
                {
                    let receipt =
                        stage_code_op(env, cs, CodeOpKind::FinishOnLoad, mod_a, Some(pending_gen));
                    cs.enqueue_code_op(dreamvm_core_code::StagedCodeOp::FinishOnLoad {
                        module: mod_a,
                        receipt,
                        expected_gen: pending_gen,
                        keep,
                    });
                    *reds = 0;
                    return Err(await_code_op(env, pc, mod_a));
                }
                // Nothing is pending, or another call finished the image first.
                if matches!(
                    outcome,
                    None | Some(dreamvm_core_code::CodeOpOutcome::Refused)
                ) {
                    return raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )
                    .map(Some);
                }
                *reds = reds.saturating_sub(1);
                return finish_bif_call_return(
                    env,
                    pc,
                    reds,
                    RawWord::atom(dreamvm_core_word::ATOM_OK),
                    is_tail,
                    kctx,
                );
            }
            // `call_on_load_function_1`: run the pending image's `on_load` function in this
            // process, as a call into that generation.
            ("call_on_load_function", 1) => {
                let entry = env.regs[0]
                    .as_atom()
                    .zip(env.code_server)
                    .and_then(|(mod_a, cs)| {
                        let (mod_id, entry_pc) = cs.pending_on_load_entry(mod_a)?;
                        Some((mod_id, cs.get_by_id(mod_id)?, entry_pc))
                    });
                let Some((mod_id, module, entry_pc)) = entry else {
                    return raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )
                    .map(Some);
                };
                if !is_tail {
                    env.call_frames.push(CallFrame {
                        caller_mod_id: *env.active_mod_id,
                        ret_pc: (pc + 1) as u32,
                        saved_base: env.saved_words.len() as u32,
                        ret_dst: CALL_FRAME_BEAM_MARKER,
                        saved_count: 0,
                    });
                }
                if mod_id != *env.active_mod_id {
                    env.enter_module(module);
                    *env.active_mod_id = mod_id;
                }
                *reds = reds.saturating_sub(1);
                return Ok(Some(entry_pc as usize));
            }
            ("hibernate", 0) => {
                *reds = reds.saturating_sub(1);
                env.live_x_regs().fill(RawWord::nil());
                *env.save_cursor = 0;
                gc_turn_roots_full(env, 0, true);
                if exceeds_max_heap_kill(env) {
                    *env.pc = pc as u32;
                    *env.reductions_left = *reds;
                    return Err(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED));
                }
                let ok_val = RawWord::atom(dreamvm_core_word::ATOM_OK);
                let resume_pc = match finish_bif_call_return(env, pc, reds, ok_val, is_tail, kctx) {
                    Ok(Some(npc)) => npc as u32,
                    Ok(None) => (pc + 1) as u32,
                    Err(done) => return Err(done),
                };
                ensure_cold_state(env.cold_suspended).hibernated =
                    Some(dreamvm_core_actor::Hibernation::KeepStack);
                compact_turn_env_slack(env);
                *env.pc = resume_pc;
                *env.reductions_left = *reds;
                return Err(TurnOutcome::WAITING_RECV);
            }
            _ => {
                env.raising_bif = Some((mod_atom, fun_atom, arity));
                let kernel = match kctx.as_deref_mut() {
                    Some(kc) => try_eval_kernel_bif(env, kc, pc, reds, fname, arity),
                    None => None,
                };
                env.raising_bif = None;
                if let Some(kres) = kernel {
                    return match kres {
                        Ok(val) => {
                            *reds = reds.saturating_sub(1);
                            finish_bif_call_return(env, pc, reds, val, is_tail, kctx)
                        }
                        Err(Ok(handler_pc)) => {
                            *reds = reds.saturating_sub(1);
                            Ok(Some(handler_pc))
                        }
                        Err(Err(turn_out)) => Err(turn_out),
                    };
                }
            }
        }
    }

    if !is_erlang
        && let Some(mname) = env.atoms.and_then(|t| t.resolve(mod_atom))
        && let Some(fname) = env.atoms.and_then(|t| t.resolve(fun_atom))
    {
        if mname == "code" && fname == "is_module_native" && arity == 1 {
            *reds = reds.saturating_sub(1);
            if env.regs[0].as_atom().is_none() {
                return raise_bif_error_with_frame(
                    env,
                    pc,
                    *reds,
                    RawWord::atom(ATOM_BADARG),
                    mod_atom,
                    fun_atom,
                    &[env.regs[0]],
                    None,
                )
                .map(Some);
            }
            return finish_bif_call_return(env, pc, reds, bool_word(false), is_tail, kctx);
        }
        if mname == "records"
            && let Some(rres) = eval_records_bif(env, pc, *reds, fname.as_str(), arity)
        {
            *reds = reds.saturating_sub(1);
            return match rres {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if mname == "erts_trace_cleaner"
            && let Some(kc) = kctx.as_deref_mut()
            && let Some(res) =
                crate::system_trace::try_eval_cleaner(env, kc, pc, *reds, fname.as_str(), arity)
        {
            *reds = reds.saturating_sub(1);
            return match res {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if mname == "erts_debug"
            && let Some(res) = crate::erts_debug::try_eval(env, pc, *reds, fname.as_str(), arity)
        {
            *reds = reds.saturating_sub(1);
            return match res {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if mname == "erts_debug"
            && fname == "breakpoint"
            && arity == 2
            && let Some(res) = crate::trace_ops::eval_debug_breakpoint(env, pc, *reds)
        {
            *reds = reds.saturating_sub(1);
            return match res {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if mname == "erts_debug"
            && let Some(kc) = kctx.as_deref_mut()
            && let Some(is_res) = crate::trace_ops::try_eval_internal_state_bif(
                env,
                kc,
                pc,
                *reds,
                fname.as_str(),
                arity,
            )
        {
            *reds = reds.saturating_sub(1);
            return match is_res {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if (mname == "erl_debugger" || mname == "erts_internal")
            && let Some(kc) = kctx.as_deref_mut()
            && let Some(dbg_res) = crate::erl_debugger::try_eval_erl_debugger_bif(
                env,
                kc,
                pc,
                *reds,
                mname.as_str(),
                fname.as_str(),
                arity,
            )
        {
            *reds = reds.saturating_sub(1);
            return match dbg_res {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if mname == "dreamvm_debug"
            && let Some(kc) = kctx.as_deref_mut()
            && let Some(ddbg_res) = crate::dream_debug::try_eval_dreamvm_debug_bif(
                env,
                kc,
                pc,
                *reds,
                fname.as_str(),
                arity,
            )
        {
            *reds = reds.saturating_sub(1);
            let jit_excluded = (*kc.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) != 0;
            return match ddbg_res {
                Ok(val) => match finish_bif_call_return(env, pc, reds, val, is_tail, kctx) {
                    Ok(None) if jit_excluded => Ok(Some(pc + 1)),
                    other => other,
                },
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if mname == "dreamvm"
            && let Some(kc) = kctx.as_deref_mut()
            && let Some(dvm_res) =
                crate::dream_debug::try_eval_dreamvm_bif(env, kc, pc, *reds, fname.as_str(), arity)
        {
            *reds = reds.saturating_sub(1);
            let jit_excluded = (*kc.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) != 0;
            return match dvm_res {
                Ok(val) => match finish_bif_call_return(env, pc, reds, val, is_tail, kctx) {
                    Ok(None) if jit_excluded => Ok(Some(pc + 1)),
                    other => other,
                },
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if mname == "dreamvm_sim"
            && let Some(kc) = kctx.as_deref_mut()
            && let Some(sim_res) = crate::sim_cluster_multi::try_eval_dreamvm_sim_bif(
                env,
                kc,
                pc,
                *reds,
                fname.as_str(),
                arity,
            )
        {
            *reds = reds.saturating_sub(1);
            let jit_excluded = (*kc.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) != 0;
            return match sim_res {
                Ok(val) => match finish_bif_call_return(env, pc, reds, val, is_tail, kctx) {
                    Ok(None) if jit_excluded => Ok(Some(pc + 1)),
                    other => other,
                },
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if mname == "erl_ddll"
            && let Some(kc) = kctx.as_deref_mut()
            && let Some(ddll_res) =
                crate::erl_ddll::try_eval_erl_ddll_bif(env, kc, pc, *reds, fname.as_str(), arity)
        {
            *reds = reds.saturating_sub(1);
            return match ddll_res {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if mname == "erl_tracer"
            && let Some(kc) = kctx.as_deref_mut()
            && let Some(traced) = crate::erl_tracer::try_eval_erl_tracer_bif(
                env,
                kc,
                pc,
                *reds,
                fname.as_str(),
                arity,
            )
        {
            *reds = reds.saturating_sub(1);
            return match traced {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if mname == "erts_literal_area_collector"
            && let Some(kc) = kctx.as_deref_mut()
            && let Some(lac_res) = crate::cluster::try_eval_literal_area_collector_bif(
                env,
                kc,
                pc,
                *reds,
                fname.as_str(),
                arity,
            )
        {
            *reds = reds.saturating_sub(1);
            return match lac_res {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if mname == "net_kernel"
            && let Some(kc) = kctx.as_deref_mut()
            && let Some(nk_res) =
                crate::cluster::try_eval_net_kernel_bif(env, kc, pc, *reds, fname.as_str(), arity)
        {
            *reds = reds.saturating_sub(1);
            return match nk_res {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if mname.as_str() == "dreamvm_internal"
            && let Some(kc) = kctx.as_deref_mut()
            && let Some(ad_res) = crate::cluster::try_eval_dreamvm_internal_bif(
                env,
                kc,
                pc,
                *reds,
                mname.as_str(),
                fname.as_str(),
                arity,
            )
        {
            *reds = reds.saturating_sub(1);
            return match ad_res {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if is_host_boot_bif_name(mname.as_str(), fname.as_str(), arity)
            && env.code_server.is_some_and(|cs| {
                !host_boot_bif_declined(cs, mod_atom, mname.as_str(), fname.as_str(), arity)
            })
            && let Some(boot_res) = try_eval_host_boot_bif(
                env,
                pc,
                reds,
                mname.as_str(),
                fname.as_str(),
                arity,
                is_tail,
            )
        {
            return match boot_res {
                Ok(val) => {
                    *reds = reds.saturating_sub(1);
                    finish_bif_call_return(env, pc, reds, val, is_tail, kctx)
                }
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
    }

    if env.atoms.and_then(|t| t.resolve(mod_atom)).as_deref() == Some("erts_internal")
        && let Some(fname) = env.atoms.and_then(|t| t.resolve(fun_atom))
    {
        if fname == "cmp_term" && arity == 2 {
            *reds = reds.saturating_sub(1);
            let ord = env
                .heap
                .with_turn_read(RawWord::nil(), |read, _| {
                    beam_cmp(*read, env.atoms, env.regs[0], env.regs[1], true)
                })
                .unwrap_or(Ordering::Equal);
            let v = match ord {
                Ordering::Less => -1,
                Ordering::Equal => 0,
                Ordering::Greater => 1,
            };
            return finish_bif_call_return(env, pc, reds, RawWord::small(v), is_tail, kctx);
        }
        if fname == "erase_persistent_terms" && arity == 0 {
            *reds = reds.saturating_sub(1);
            if let Some(cs) = env.code_server {
                cs.persistent_terms.erase_all();
            }
            return finish_bif_call_return(
                env,
                pc,
                reds,
                RawWord::atom(dreamvm_core_word::ATOM_OK),
                is_tail,
                kctx,
            );
        }
        if fname == "prepare_loading" && arity == 2 {
            return match eval_prepare_loading_bif(env, pc, *reds) {
                Ok(val) => {
                    *reds = reds.saturating_sub(1);
                    finish_bif_call_return(env, pc, reds, val, is_tail, kctx)
                }
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if let Some(kc) = kctx.as_deref_mut()
            && let Some(sres) = crate::cluster::try_eval_erts_internal_spawn_bif(
                env,
                kc,
                pc,
                *reds,
                fname.as_str(),
                arity,
            )
        {
            *reds = reds.saturating_sub(1);
            return match sres {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        if let Some(kc) = kctx.as_deref_mut()
            && let Some(pres) =
                crate::cluster::try_eval_port_bif(env, kc, pc, *reds, fname.as_str(), arity, true)
        {
            *reds = reds.saturating_sub(1);
            return match pres {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(handler_or_out) => handler_or_out.map(Some),
            };
        }
        // Its errors carry `erl_erts_errors` info and a cause, which erlang.erl's
        // wrappers re-raise for the caller (`error_with_inherited_info`).
        env.raising_bif = Some((mod_atom, fun_atom, arity));
        let trace_res = match kctx.as_deref_mut() {
            Some(kc) => crate::trace_ops::try_eval_trace_or_reg_bif(
                env,
                kc,
                pc,
                reds,
                "erts_internal",
                fname.as_str(),
                arity,
            ),
            None => None,
        };
        env.raising_bif = None;
        if let Some(kres) = trace_res {
            *reds = reds.saturating_sub(1);
            return match kres {
                Ok(val) => finish_bif_call_return(env, pc, reds, val, is_tail, kctx),
                Err(Ok(handler_pc)) => Ok(Some(handler_pc)),
                Err(Err(turn_out)) => Err(turn_out),
            };
        }
    }

    // Check `CoreBifRegistry` once (populates `bif_ic` on first resolution for `O(1)` future
    // hits without re-resolving on `None` or non-parking slots across concurrent dev reload).
    if !skip_uncached_core_bif && let Some(atoms) = env.atoms {
        let effective_ic = bif_ic.filter(|ic| ic.raw_state() != BIF_IC_HOST_INTERCEPT);
        if let Some(val) =
            try_eval_mctx_erlang_bif(env, atoms, mod_atom, fun_atom, arity, &env.regs[..arity_u])
        {
            let _ = take_bif_extra_reductions();
            let mut args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
            return finish_dispatched_core_bif_result(
                env,
                pc,
                reds,
                (mod_atom, fun_atom, arity),
                is_tail,
                args_copy.as_mut_slice(),
                arity_u,
                Ok(val),
                None,
                kctx,
            );
        }
        if let Some(slot) =
            resolve_public_bif_slot_ic(env, atoms, mod_atom, fun_atom, arity, effective_ic)
        {
            if is_registry_bif_slot(slot) && CoreBifRegistry::parks_caller(slot) {
                if env
                    .code_server
                    .is_none_or(|cs| cs.is_bif_slot_allowed(slot))
                {
                    let dev_reload = env.code_server.is_some_and(|cs| cs.is_dev_reload_enabled());
                    if let Some(snap) = CoreBifRegistry::snapshot_slot(slot, dev_reload)
                        && snap.is_public
                    {
                        if let Some(reent) = snap.reentrant {
                            return stage_reentrant_bif_call(
                                env,
                                pc,
                                reds,
                                atoms,
                                (mod_atom, fun_atom, arity),
                                is_tail,
                                dreamvm_core_actor::NativeCallSiteKind::ExportBif {
                                    error_info_module: reent.error_info_module,
                                },
                                &snap,
                                reent,
                                kctx,
                            );
                        }
                        let mut args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
                        let args_slice = args_copy.as_mut_slice();
                        *env.reductions_left = *reds;
                        let core_res = eval_core_bif_snapshot(env, atoms, slot, &snap, args_slice);
                        take_turn_signals(kctx.as_deref_mut().map(|k| &mut *k.events));
                        if let Some(core_res) = core_res {
                            let dirty_snap =
                                CoreBifRegistry::is_dynamic_dev_slot(slot).then_some((slot, snap));
                            return finish_dispatched_core_bif_result(
                                env,
                                pc,
                                reds,
                                (mod_atom, fun_atom, arity),
                                is_tail,
                                args_slice,
                                arity_u,
                                core_res,
                                dirty_snap,
                                kctx,
                            );
                        }
                    }
                }
            } else {
                let mut args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
                let args_slice = args_copy.as_mut_slice();
                *env.reductions_left = *reds;
                let _ = take_bif_extra_reductions();
                let core_res = eval_resolved_public_bif_slot(
                    env,
                    atoms,
                    mod_atom,
                    fun_atom,
                    arity,
                    slot,
                    args_slice,
                    CoreBifSite::Call,
                );
                take_turn_signals(kctx.as_deref_mut().map(|k| &mut *k.events));
                if let Some(core_res) = core_res {
                    return finish_dispatched_core_bif_result(
                        env,
                        pc,
                        reds,
                        (mod_atom, fun_atom, arity),
                        is_tail,
                        args_slice,
                        arity_u,
                        core_res,
                        None,
                        kctx,
                    );
                }
            }
        }
    }

    let args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
    let args_copy = args_copy.as_slice();

    // Native `erlang:*` op/guard BIFs take precedence over `otp/erlang.beam` `nif_error` stubs,
    // while falling through to `CodeServer` on `ATOM_UNDEF` so pure-Erlang wrappers in
    // `otp/erlang.beam` (e.g. `atom_to_binary/1`, `float_to_binary/1`) run their `.beam` body!
    if is_erlang {
        let mut args = [RawWord::nil(); 3];
        let n = arity_u.min(3);
        args[..n].copy_from_slice(&args_copy[..n]);
        *env.reductions_left = *reds;
        // The core BIFs were tried above, so a call none of them took is not tried again.
        let evaluated = match env.atoms {
            Some(atoms) => {
                eval_runtime_erlang_bif(env, atoms, fun_atom, arity, args, kctx.as_deref_mut())
            }
            None => Err(ATOM_BADARG),
        };
        match evaluated {
            Ok(val) => {
                *reds = (*env.reductions_left).saturating_sub(1);
                if exceeds_max_heap_kill(env) {
                    *env.pc = pc as u32;
                    *env.reductions_left = *reds;
                    return Err(TurnOutcome::fault(FAULT_MAX_HEAP_KILLED));
                }
                return finish_bif_call_return(env, pc, reds, val, is_tail, kctx);
            }
            Err(reason_atom) if reason_atom != ATOM_UNDEF => {
                let reason_word = RawWord::atom(reason_atom);
                if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                    *env.pc = pc as u32;
                    *env.reductions_left = 0;
                    return Err(TurnOutcome::YIELD);
                }
                *reds = reds.saturating_sub(1);
                let em = error_info_module_for(env.atoms, mod_atom, reason_word);
                return raise_bif_error_with_frame(
                    env,
                    pc,
                    *reds,
                    reason_word,
                    mod_atom,
                    fun_atom,
                    &args_copy[..arity_u],
                    em,
                )
                .map(Some);
            }
            Err(_) => {}
        }
    }

    if let Some(entered) = enter_erlang_definition(
        env,
        pc,
        reds,
        (mod_atom, fun_atom, arity),
        is_tail,
        kctx.as_deref_mut(),
    ) {
        return entered;
    }
    if let Some(out) = trap_to_autoload(env, pc, reds, mod_atom) {
        env.regs[..arity_u].copy_from_slice(args_copy);
        return Err(out);
    }
    let mfa = (mod_atom, fun_atom, arity);
    call_undefined_function(env, pc, reds, mfa, is_tail, kctx)
}

/// Continues a call its BIF declined, whose arguments are in the x registers, in its
/// Erlang definition, or as a call to an undefined function.
fn continue_declined_call(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    mfa: (u32, u32, u8),
    is_tail: bool,
    mut kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    let entered = enter_declined_definition(env, pc, reds, mfa, is_tail, kctx.as_deref_mut());
    if let Some(entered) = entered {
        return entered;
    }
    let res = call_undefined_function(env, pc, reds, mfa, is_tail, kctx);
    // Only waiting for the handler's module traps, which leaves the arguments in place.
    if let Err(out) = &res
        && trap_reruns_call(env, out)
    {
        park_declined_call(env, pc, mfa, is_tail);
    }
    res
}

/// Calls the function `mfa` that no loaded module defines, with its arguments in the x
/// registers: through the process's error handler, or raising `undef`.
fn call_undefined_function(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    (mod_atom, fun_atom, arity): (u32, u32, u8),
    is_tail: bool,
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    let arity_u = usize::from(arity);
    let is_erlang = env.atoms.is_some_and(|t| is_erlang_atom(t, mod_atom));
    let args_copy = ArgRegs::copy_of(&env.regs[..arity_u]);
    let args_copy = args_copy.as_slice();
    // ERTS rewrites an undefined call to `Handler:undefined_function(Mod, Fun, ArgsList)`.
    // A custom `process_flag(error_handler, CustomMod)` (e.g. `Kernel.ErrorHandler` during
    // Elixir compilation) gets every undefined non-`erlang` call, and so does OTP's
    // `error_handler` once `code_server` has taken over loading: it loads a module without
    // current code through `code:ensure_loaded/1`, consults `'$handle_undefined_function'/2`,
    // and raises `undef`. Before that, this VM raises `undef` here with the same frame.
    let handler = env.atoms.and_then(|atoms| {
        let custom = env
            .cold_suspended
            .as_ref()
            .and_then(|c| c.error_handler)
            .filter(|&eh| atoms.resolve(eh).as_deref() != Some("error_handler"));
        custom.or_else(|| {
            env.code_server
                .is_some_and(|cs| cs.autoload_handed_off())
                .then(|| atoms.intern("error_handler"))
        })
    });
    // ERTS raises the original `undef` when the handler has no `undefined_function/3` and
    // none can be loaded (`call_error_handler` in `beam_common.c`).
    let handler = handler.filter(|&eh| {
        env.code_server.is_none_or(|cs| {
            let undefined_function = env.atoms.map(|a| a.intern("undefined_function"));
            undefined_function.is_some_and(|uf| cs.resolve_export(eh, uf, 3).is_some())
                || cs.get_active(eh).is_none() && cs.may_have_code(eh)
        })
    });
    if !is_erlang
        && let Some(atoms) = env.atoms
        && let Some(eh_atom) = handler
        && mod_atom != eh_atom
    {
        let undef_fn_atom = atoms.intern("undefined_function");
        if let Some(cs) = env.code_server {
            // The handler itself must be resident to take the call; this VM loads it even
            // after `code_server` has taken over loading, which would need the handler.
            if cs.get_active(eh_atom).is_none() && cs.may_have_code(eh_atom) {
                env.regs[..arity_u].copy_from_slice(&args_copy[..arity_u]);
                *env.pc = pc as u32;
                *env.reductions_left = 0;
                *reds = 0;
                return Err(TurnOutcome {
                    kind: dreamvm_core_actor::TurnKind::Trap,
                    payload: dreamvm_core_code::pack_autoload_trap_payload(eh_atom),
                });
            }
            if matches!(
                cs.resolve_export_for_caller(env.self_pid, eh_atom, undef_fn_atom, 3),
                ExportLookup::ParkOnLoadPending
            ) {
                env.regs[..arity_u].copy_from_slice(&args_copy[..arity_u]);
                *env.pc = pc as u32;
                *env.reductions_left = 0;
                *reds = 0;
                return Err(TurnOutcome {
                    kind: dreamvm_core_actor::TurnKind::Trap,
                    payload: dreamvm_core_code::pack_on_load_trap_payload(cs.effective_module(
                        eh_atom,
                        undef_fn_atom,
                        3,
                    )),
                });
            }
        }
        let base = env.saved_words.len();
        env.saved_words.extend_from_slice(&args_copy[..arity_u]);
        let mut args_list = RawWord::nil();
        for i in (0..arity_u).rev() {
            let item = env.saved_words[base + i];
            args_list = alloc_cons_gc(env, item, args_list);
        }
        env.saved_words.truncate(base);
        env.regs[0] = RawWord::atom(mod_atom);
        env.regs[1] = RawWord::atom(fun_atom);
        env.regs[2] = args_list;
        return dispatch_mfa_dynamic_with_kernel(
            env,
            pc,
            reds,
            eh_atom,
            undef_fn_atom,
            3,
            is_tail,
            kctx,
        );
    }

    *reds = reds.saturating_sub(1);
    raise_bif_error_frames(
        env,
        pc,
        *reds,
        RawWord::atom(ATOM_UNDEF),
        (mod_atom, fun_atom),
        &args_copy[..arity_u],
        None,
        None,
        is_tail,
    )
    .map(Some)
}

/// Executes `BPutMapAssoc` (`=>`) and `BPutMapExact` (`:=`), supporting `FlatMap`,
/// seamless `FlatMap(32) -> HAMT(33)` promotion, keys tuple reuse whenever the key set is
/// unchanged, and compound keys.
pub fn exec_put_map(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    is_exact: bool,
    dst: Reg16,
    desc_idx: usize,
) -> Result<usize, TurnOutcome> {
    let Some(desc) = env.module.map_ops.get(desc_idx) else {
        return Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_INSN));
    };
    let fail_pc = desc.fail_pc;
    let lit_key_tuple = desc.literal_key_tuple;
    let src_map = read_op16(env.regs, env.saved_words, env.module, desc.src);
    let mut updates: Vec<(RawWord, RawWord)> = Vec::with_capacity(desc.entries.len());
    for &(k_op, v_u16, _) in &*desc.entries {
        let kw = read_op16(env.regs, env.saved_words, env.module, k_op);
        let vw = read_op16(env.regs, env.saved_words, env.module, Op16(v_u16));
        updates.push((kw, vw));
    }

    if !eval_type_test(env.heap, TypeTestKind::Map, src_map) {
        if fail_pc != NO_FAIL_PC {
            return Ok(fail_pc as usize);
        }
        let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADMAP), src_map]);
        return raise_beam_error(env, pc, reds, ATOM_ERROR, reason);
    }
    // OTP's loader sorts an update's keys, so an exact update reports its first missing key
    // in map-key order.
    if is_exact && updates.len() > 1 {
        let atoms_ref = env.atoms;
        env.heap.with_turn_read(src_map, |read, _| {
            updates.sort_by(|(ka, _), (kb, _)| map_key_cmp(read, atoms_ref, *ka, *kb));
        });
    }

    let is_hamt = env
        .heap
        .with_turn_read(src_map, |read, _| {
            read.space_slice(src_map.0)
                .get(src_map.ptr_index())
                .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_HAMT_NODE)
        })
        .unwrap_or(false);
    let updates_all_imm = updates.iter().all(|(k, _)| !k.is_direct_ptr());

    // Fast path 1: a `HAMT` places any key by its hash -> `O(log_16 N)` persistent
    // path-copying, compound keys included.
    if is_hamt {
        let atoms_ref = env.atoms;
        if is_exact {
            let missing = env
                .heap
                .with_heap_mut(|h| {
                    updates
                        .iter()
                        .map(|&(k, _)| k)
                        .find(|&k| hamt_get_in_heap(h, atoms_ref, src_map, k).is_err())
                })
                .and_then(|(m, _)| m);
            if let Some(bad_k) = missing {
                if fail_pc != NO_FAIL_PC {
                    return Ok(fail_pc as usize);
                }
                let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADKEY), bad_k]);
                return raise_beam_error(env, pc, reds, ATOM_ERROR, reason);
            }
        }
        let Some((res, ov)) = env.heap.with_heap_mut(|h| {
            let mut acc = src_map;
            for &(k, v) in &updates {
                acc = hamt_insert_raw(h, atoms_ref, acc, k, v)?;
            }
            Ok::<RawWord, HeapErr>(acc)
        }) else {
            return Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_MAP_GET));
        };
        let Ok(new_map) = res else {
            return Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_MAP_GET));
        };
        write_reg16(env.regs, env.saved_words, dst, new_map);
        if let Some(overflow) = ov {
            gc_turn_roots(env, Some(&overflow), 0);
        }
        return Ok(pc + 1);
    }

    // Fast path 2: `FlatMap` `BPutMapExact` -> zero keys tuple allocation/copy!
    if !is_hamt && is_exact {
        let atoms_ref = env.atoms;
        let flat_info = env
            .heap
            .with_turn_read(src_map, |read, _| {
                let s = read.space_slice(src_map.0);
                let idx = src_map.ptr_index();
                let hdr = s.get(idx)?.0;
                let flags = ((hdr >> 7) & 0xFF) as u8;
                let arity = RawWord::header_payload(hdr);
                let kt_word = *s.get(idx + 1)?;
                let vals = s.get(idx + 2..idx + 2 + arity)?.to_vec();
                let ks_s = read.space_slice(kt_word.0);
                let kt_idx = kt_word.ptr_index();
                let keys = if arity == 0 {
                    Vec::new()
                } else {
                    ks_s.get(kt_idx + 1..kt_idx + 1 + arity)?.to_vec()
                };
                let mut new_vals = vals.clone();
                for &(uk, uv) in &updates {
                    let pos = keys
                        .iter()
                        .position(|&k| term_eq_exact(read, atoms_ref, k, uk));
                    match pos {
                        Some(p) => new_vals[p] = uv,
                        None => return Some(Err(uk)),
                    }
                }
                Some(Ok((flags, kt_word, (new_vals != vals).then_some(new_vals))))
            })
            .flatten();
        match flat_info {
            Some(Ok((_, _, None))) => {
                // Every key already holds its value: OTP returns the source map.
                write_reg16(env.regs, env.saved_words, dst, src_map);
                return Ok(pc + 1);
            }
            Some(Ok((flags, kt_word, Some(new_vals)))) => {
                let Some((Ok(new_map), ov)) = env.heap.with_heap_mut(|h| {
                    alloc_flatmap_with_descriptor_raw(h, flags, kt_word, &new_vals)
                }) else {
                    return Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_MAP_GET));
                };
                write_reg16(env.regs, env.saved_words, dst, new_map);
                if let Some(overflow) = ov {
                    gc_turn_roots(env, Some(&overflow), 0);
                }
                return Ok(pc + 1);
            }
            Some(Err(bad_k)) => {
                if fail_pc != NO_FAIL_PC {
                    return Ok(fail_pc as usize);
                }
                let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADKEY), bad_k]);
                return raise_beam_error(env, pc, reds, ATOM_ERROR, reason);
            }
            None => return Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_MAP_GET)),
        }
    }

    // Fast path 3: `FlatMap` `BPutMapAssoc` with all-immediate keys -> `map_put_raw`
    // Fast path for all `FlatMap` (`<= 32` keys) updates/assocs (immediate AND compound keys!)
    // over fixed stack buffers (`0` `collect_map_pairs` `Vec` allocations when result `<= 32`).
    let _ = updates_all_imm;
    if !is_hamt {
        let atoms_ref = env.atoms;
        enum FlatUpdateRes {
            Unchanged,
            BadKey(RawWord),
            Updated(RawWord),
            BadMap,
        }
        let Some((res, ov)) = env.heap.with_heap_mut(|h| {
            let Some(tail) = h.object_tail(src_map, TAG_BOXED) else {
                return FlatUpdateRes::BadMap;
            };
            let Some(&hdr_w) = tail.first() else {
                return FlatUpdateRes::BadMap;
            };
            if (hdr_w.0 & HDR_SUBTAG_MASK) != HDR_FLATMAP {
                return FlatUpdateRes::BadMap;
            }
            let arity = RawWord::header_payload(hdr_w.0);
            if arity > MAX_FLATMAP_ARITY {
                return FlatUpdateRes::BadMap;
            }
            let Some(map_words) = tail.get(..2 + arity) else {
                return FlatUpdateRes::BadMap;
            };
            let keys_word = map_words[1];
            let mut pairs = [(RawWord::nil(), RawWord::nil()); MAX_FLATMAP_ARITY];
            let mut extra: Vec<(RawWord, RawWord)> = Vec::new();
            let mut len = arity;
            if arity > 0 {
                let Some(kt_tail) = h.object_tail(keys_word, TAG_TUPLE) else {
                    return FlatUpdateRes::BadMap;
                };
                let Some(ks) = kt_tail.get(1..1 + arity) else {
                    return FlatUpdateRes::BadMap;
                };
                let vs = &map_words[2..2 + arity];
                for i in 0..arity {
                    pairs[i] = (ks[i], vs[i]);
                }
            }

            let mut added_key = false;
            let mut changed_value = false;
            for &(uk, uv) in &updates {
                let pos_inline = pairs[..len].iter().position(|&(k, _)| {
                    if ((k.0 | uk.0) & 0b110) == 0 {
                        k == uk
                    } else {
                        beam_eq_exact_in_heap(h, atoms_ref, k, uk)
                    }
                });
                if let Some(pos) = pos_inline {
                    changed_value |= pairs[pos].1 != uv;
                    pairs[pos].1 = uv;
                } else if let Some(pos_ext) = extra.iter().position(|&(k, _)| {
                    if ((k.0 | uk.0) & 0b110) == 0 {
                        k == uk
                    } else {
                        beam_eq_exact_in_heap(h, atoms_ref, k, uk)
                    }
                }) {
                    changed_value |= extra[pos_ext].1 != uv;
                    extra[pos_ext].1 = uv;
                } else if is_exact {
                    return FlatUpdateRes::BadKey(uk);
                } else {
                    added_key = true;
                    if len < MAX_FLATMAP_ARITY {
                        pairs[len] = (uk, uv);
                        len += 1;
                    } else {
                        extra.push((uk, uv));
                    }
                }
            }

            if !added_key && !changed_value {
                return FlatUpdateRes::Unchanged;
            }
            if !added_key {
                let mut vals = [RawWord::nil(); MAX_FLATMAP_ARITY];
                for i in 0..len {
                    vals[i] = pairs[i].1;
                }
                return match alloc_flatmap_sharing_keys(h, src_map, &vals[..len]) {
                    Ok(m) => FlatUpdateRes::Updated(m),
                    Err(_) => FlatUpdateRes::BadMap,
                };
            }
            if extra.is_empty() {
                let slice = &mut pairs[..len];
                if slice.iter().all(|(k, _)| k.is_atom()) {
                    slice.sort_unstable_by_key(|(k, _)| k.0);
                } else {
                    slice.sort_by(|(ka, _), (kb, _)| {
                        dreamvm_core_heap::compare::beam_cmp_in_heap(h, atoms_ref, *ka, *kb, true)
                    });
                }
                let mut keys = [RawWord::nil(); MAX_FLATMAP_ARITY];
                let mut vals = [RawWord::nil(); MAX_FLATMAP_ARITY];
                for i in 0..len {
                    keys[i] = slice[i].0;
                    vals[i] = slice[i].1;
                }
                let flags = compute_flatmap_flags(&keys[..len]);
                let kt_word = match (arity == 0).then_some(lit_key_tuple).flatten() {
                    Some(lkt)
                        if h.object_tail(lkt, TAG_TUPLE).is_some_and(|t| {
                            t.first().is_some_and(|hdr| {
                                (hdr.0 & HDR_SUBTAG_MASK) == HDR_TUPLE
                                    && RawWord::header_payload(hdr.0) == len
                            }) && t.get(1..1 + len) == Some(&keys[..len])
                        }) =>
                    {
                        lkt
                    }
                    _ => alloc_flatmap_keys(h, &keys[..len]),
                };
                return match alloc_flatmap_with_descriptor_raw(h, flags, kt_word, &vals[..len]) {
                    Ok(m) => FlatUpdateRes::Updated(m),
                    Err(_) => FlatUpdateRes::BadMap,
                };
            }
            let mut all = Vec::with_capacity(len + extra.len());
            all.extend_from_slice(&pairs[..len]);
            all.extend_from_slice(&extra);
            FlatUpdateRes::Updated(alloc_hamt_from_pairs(h, atoms_ref, &all))
        }) else {
            return Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_MAP_GET));
        };
        match res {
            FlatUpdateRes::Unchanged => {
                write_reg16(env.regs, env.saved_words, dst, src_map);
                return Ok(pc + 1);
            }
            FlatUpdateRes::Updated(new_map) => {
                write_reg16(env.regs, env.saved_words, dst, new_map);
                if let Some(overflow) = ov {
                    gc_turn_roots(env, Some(&overflow), 0);
                }
                return Ok(pc + 1);
            }
            FlatUpdateRes::BadKey(bad_k) => {
                if fail_pc != NO_FAIL_PC {
                    return Ok(fail_pc as usize);
                }
                let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADKEY), bad_k]);
                return raise_beam_error(env, pc, reds, ATOM_ERROR, reason);
            }
            FlatUpdateRes::BadMap => {
                return Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_MAP_GET));
            }
        }
    }
    Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_MAP_GET))
}

pub fn exec_get_map_elements(
    env: &mut InterpTurnEnv<'_, '_>,
    src_op: Op16,
    desc: &MapOpDesc,
) -> Option<usize> {
    // OTP reads the source map and keys once at opcode entry, so a destination that aliases
    // the source does not change later lookups.
    let map_word = read_op16(env.regs, env.saved_words, env.module, src_op);
    let n = desc.entries.len();
    if n <= 8 {
        let mut keys = [(RawWord::nil(), Reg16(0), 0u32); 8];
        for (slot, &(k_op, dst_u16, ic_idx)) in keys.iter_mut().zip(desc.entries.iter()) {
            *slot = (
                read_op16(env.regs, env.saved_words, env.module, k_op),
                Reg16(dst_u16),
                ic_idx,
            );
        }
        let atoms_ref = env.atoms;
        let ic_slice = &mut *env.ic_table;
        let (found, found_len, all_found) = env
            .heap
            .with_turn_read(map_word, |read, _| {
                let mut found = [(Reg16(0), RawWord::nil()); 8];
                let mut count = 0usize;
                for &(kw, dst_reg, ic_idx) in &keys[..n] {
                    let ic_opt = ic_slice.get_mut(ic_idx as usize);
                    match map_get_general(read, atoms_ref, map_word, kw, ic_opt) {
                        Ok(Some(val)) => {
                            found[count] = (dst_reg, val);
                            count += 1;
                        }
                        _ => return (found, count, false),
                    }
                }
                (found, count, true)
            })
            .unwrap_or(([(Reg16(0), RawWord::nil()); 8], 0, false));
        // Like OTP (`beam_jit_get_map_elements`, `i_get_map_elements` in `map_instrs.tab`), each
        // key found before the first missing one has already written its destination when the
        // instruction branches to the fail label.
        for &(dst_reg, val) in &found[..found_len] {
            write_reg16(env.regs, env.saved_words, dst_reg, val);
        }
        return if all_found {
            Some(usize::MAX) // sentinel for `pc + 1`
        } else {
            Some(desc.fail_pc as usize)
        };
    }

    let mut keys: Vec<(RawWord, Reg16, u32)> = Vec::with_capacity(n);
    for &(k_op, dst_u16, ic_idx) in &*desc.entries {
        let kw = read_op16(env.regs, env.saved_words, env.module, k_op);
        keys.push((kw, Reg16(dst_u16), ic_idx));
    }
    let atoms_ref = env.atoms;
    let ic_slice = &mut *env.ic_table;
    let (found, all_found) = env
        .heap
        .with_turn_read(map_word, |read, _| {
            let mut found = Vec::with_capacity(keys.len());
            for &(kw, dst_reg, ic_idx) in &keys {
                let ic_opt = ic_slice.get_mut(ic_idx as usize);
                match map_get_general(read, atoms_ref, map_word, kw, ic_opt) {
                    Ok(Some(val)) => found.push((dst_reg, val)),
                    _ => return (found, false),
                }
            }
            (found, true)
        })
        .unwrap_or_default();
    // Like OTP (`beam_jit_get_map_elements`, `i_get_map_elements` in `map_instrs.tab`), each
    // key found before the first missing one has already written its destination when the
    // instruction branches to the fail label.
    for (dst_reg, val) in found {
        write_reg16(env.regs, env.saved_words, dst_reg, val);
    }
    if all_found {
        Some(usize::MAX) // sentinel for `pc + 1`
    } else {
        Some(desc.fail_pc as usize)
    }
}

pub fn exec_has_map_fields(
    env: &mut InterpTurnEnv<'_, '_>,
    src_op: Op16,
    desc: &MapOpDesc,
) -> bool {
    let map_word = read_op16(env.regs, env.saved_words, env.module, src_op);
    let n = desc.entries.len();
    if n <= 8 {
        let mut keys = [(RawWord::nil(), 0u32); 8];
        for (slot, &(k_op, _, ic_idx)) in keys.iter_mut().zip(desc.entries.iter()) {
            *slot = (
                read_op16(env.regs, env.saved_words, env.module, k_op),
                ic_idx,
            );
        }
        let atoms_ref = env.atoms;
        let ic_slice = &mut *env.ic_table;
        return env
            .heap
            .with_turn_read(map_word, |read, _| {
                for &(kw, ic_idx) in &keys[..n] {
                    let ic_opt = ic_slice.get_mut(ic_idx as usize);
                    if !matches!(
                        map_get_general(read, atoms_ref, map_word, kw, ic_opt),
                        Ok(Some(_))
                    ) {
                        return false;
                    }
                }
                true
            })
            .unwrap_or(false);
    }

    let mut keys: Vec<(RawWord, u32)> = Vec::with_capacity(n);
    for &(k_op, _, ic_idx) in &*desc.entries {
        keys.push((
            read_op16(env.regs, env.saved_words, env.module, k_op),
            ic_idx,
        ));
    }
    let atoms_ref = env.atoms;
    let ic_slice = &mut *env.ic_table;
    env.heap
        .with_turn_read(map_word, |read, _| {
            for &(kw, ic_idx) in &keys {
                let ic_opt = ic_slice.get_mut(ic_idx as usize);
                if !matches!(
                    map_get_general(read, atoms_ref, map_word, kw, ic_opt),
                    Ok(Some(_))
                ) {
                    return false;
                }
            }
            true
        })
        .unwrap_or(false)
}

const _: fn(&mut dreamvm_core_heap::HeapMut<'_>) -> RawWord = alloc_empty_hamt_raw;

// ============================================================================
// OTP 29 Zero-`ColdSlot` Bit-Syntax Matching Execution (`BBsStartMatch4..=BBsGeneral`)
// ============================================================================

#[inline]
pub fn read_mctx_fields(heap: &RegionOwner, mctx: RawWord) -> Option<(RawWord, u64, u64)> {
    if mctx.tag() != TAG_BOXED {
        return None;
    }
    let idx = mctx.ptr_index();
    let slice = match mctx.ptr_space() {
        SPACE_YOUNG => heap.young.get(..heap.young_top)?,
        dreamvm_core_word::SPACE_OLD => heap.old.as_slice(),
        _ => return None,
    };
    let mc = slice.get(idx..)?.first_chunk::<4>()?;
    if mc[0].0 != dreamvm_core_word::HDR_MATCH_CTX {
        return None;
    }
    Some((mc[1], mc[2].0, mc[3].0))
}

#[inline]
pub fn write_mctx_bit_offset(heap: &mut RegionOwner, mctx: RawWord, new_bit_off: u64) -> bool {
    if mctx.tag() != TAG_BOXED {
        return false;
    }
    let idx = mctx.ptr_index();
    match mctx.ptr_space() {
        SPACE_YOUNG => {
            let Some(slot) = heap.young.get_mut(idx + 2) else {
                return false;
            };
            *slot = RawWord(new_bit_off);
            true
        }
        dreamvm_core_word::SPACE_OLD => {
            heap.old
                .write_word(heap.old_top, idx + 2, RawWord(new_bit_off))
        }
        _ => false,
    }
}

pub fn exec_beam_bs_start_match(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    dst: Reg16,
    src_op: Op16,
    pc24: u32,
) -> Result<usize, TurnOutcome> {
    let src = read_op16(env.regs, env.saved_words, env.module, src_op);
    if pc24 == BS_START_PC24_RESUME {
        if read_mctx_fields(env.heap, src).is_none() {
            return Err(TurnOutcome::fault(FAULT_BAD_BS_MATCH));
        }
        write_reg16(env.regs, env.saved_words, dst, src);
        return Ok(pc + 1);
    }
    match env.heap.with_heap_mut(|h| bs_start_match_raw(h, src)) {
        Some((Ok(mc), ov)) => {
            write_reg16(env.regs, env.saved_words, dst, mc);
            if ov.is_some() {
                gc_turn_roots(env, ov.as_ref(), 8);
            }
            Ok(pc + 1)
        }
        _ => {
            if pc24 == BS_START_PC24_NO_FAIL {
                Err(TurnOutcome::fault(FAULT_BAD_BS_MATCH))
            } else {
                Ok(pc24 as usize)
            }
        }
    }
}

pub fn exec_beam_bs_get_pos(env: &mut InterpTurnEnv<'_, '_>, dst: Reg16, ctx_op: Op16) -> bool {
    let mctx = read_op16(env.regs, env.saved_words, env.module, ctx_op);
    let Some((_, bit_off, _)) = read_mctx_fields(env.heap, mctx) else {
        return false;
    };
    write_reg16(
        env.regs,
        env.saved_words,
        dst,
        RawWord::small(bit_off as i64),
    );
    true
}

pub fn exec_beam_bs_set_pos(env: &mut InterpTurnEnv<'_, '_>, ctx_op: Op16, pos_op: Op16) -> bool {
    let mctx = read_op16(env.regs, env.saved_words, env.module, ctx_op);
    let pos = read_op16(env.regs, env.saved_words, env.module, pos_op);
    let Some(bit_off) = pos.as_small().filter(|&v| v >= 0) else {
        return false;
    };
    write_mctx_bit_offset(env.heap, mctx, bit_off as u64)
}

pub fn exec_beam_bs_get_fast_int(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    dst: Reg16,
    ctx_op: Op16,
    width_bits: u32,
    fail_pc: u32,
) -> usize {
    let mctx = read_op16(env.regs, env.saved_words, env.module, ctx_op);
    let res = env.heap.with_heap_mut(|h| match width_bits {
        8 => bs_get_u8_raw(h, mctx),
        16 => bs_get_u16_be_raw(h, mctx),
        _ => bs_get_u32_be_raw(h, mctx),
    });
    match res {
        Some((Ok(val), _)) => {
            write_reg16(env.regs, env.saved_words, dst, val);
            pc + 1
        }
        _ => fail_pc as usize,
    }
}

pub fn exec_beam_bs_test_tail(
    env: &InterpTurnEnv<'_, '_>,
    pc: usize,
    desc_idx: usize,
) -> Result<usize, TurnOutcome> {
    let Some(&desc) = env.module.bs_tails.get(desc_idx) else {
        return Err(TurnOutcome::fault(FAULT_BAD_INSN));
    };
    let mctx = read_op16(env.regs, env.saved_words, env.module, desc.ctx);
    let Some((_, bit_off, bit_lim)) = read_mctx_fields(env.heap, mctx) else {
        return Ok(desc.fail_pc as usize);
    };
    let rem = bit_lim.saturating_sub(bit_off);
    let ok = if desc.exact {
        rem == desc.bits
    } else {
        rem >= desc.bits && ((rem - desc.bits) % (desc.unit.max(1) as u64) == 0)
    };
    Ok(if ok { pc + 1 } else { desc.fail_pc as usize })
}

pub fn exec_beam_bs_get_binary(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    desc_idx: usize,
) -> Result<usize, TurnOutcome> {
    let Some(&desc) = env.module.bs_binaries.get(desc_idx) else {
        return Err(TurnOutcome::fault(FAULT_BAD_INSN));
    };
    let mctx = read_op16(env.regs, env.saved_words, env.module, desc.ctx);
    let Some((orig, bit_off, bit_lim)) = read_mctx_fields(env.heap, mctx) else {
        return if desc.fail_pc != NO_FAIL_PC {
            Ok(desc.fail_pc as usize)
        } else {
            Err(TurnOutcome::fault(FAULT_BAD_BS_MATCH))
        };
    };
    let rem = bit_lim.saturating_sub(bit_off);
    let bits_needed = if desc.size_all {
        if desc.unit > 1 && (rem % (desc.unit as u64)) != 0 {
            return Ok(desc.fail_pc as usize);
        }
        rem
    } else {
        let sz_w = read_op16(env.regs, env.saved_words, env.module, desc.size);
        let Some(sz) = sz_w.as_small().filter(|&n| n >= 0) else {
            return if desc.fail_pc != NO_FAIL_PC {
                Ok(desc.fail_pc as usize)
            } else {
                raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG))
            };
        };
        let Some(bits) = (sz as u64).checked_mul(desc.unit as u64) else {
            return Ok(desc.fail_pc as usize);
        };
        if rem < bits {
            return Ok(desc.fail_pc as usize);
        }
        bits
    };

    match env.heap.with_heap_mut(|h| {
        extract_otp_bitstring_raw(h, orig, bit_off as usize, bits_needed as usize)
    }) {
        Some((Ok(sub), ov)) => {
            if !desc.preserve_pos {
                let _ = write_mctx_bit_offset(env.heap, mctx, bit_off + bits_needed);
            }
            write_reg16(env.regs, env.saved_words, desc.dst, sub);
            if ov.is_some() {
                gc_turn_roots(env, ov.as_ref(), 16);
            }
            Ok(pc + 1)
        }
        _ => {
            if desc.fail_pc != NO_FAIL_PC {
                Ok(desc.fail_pc as usize)
            } else {
                Err(TurnOutcome::fault(FAULT_BAD_BS_MATCH))
            }
        }
    }
}

pub fn exec_beam_bs_general(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    desc_idx: usize,
) -> Result<usize, TurnOutcome> {
    let Some(desc) = env.module.bs_generals.get(desc_idx) else {
        return Err(TurnOutcome::fault(FAULT_BAD_INSN));
    };
    let fail_pc = desc.fail_pc;
    match &desc.op {
        BsGeneralOp::NeverMatches => Ok(fail_pc as usize),
        BsGeneralOp::Skip {
            ctx,
            size_units,
            unit,
        } => {
            let mctx = read_op16(env.regs, env.saved_words, env.module, *ctx);
            let sz_w = read_op16(env.regs, env.saved_words, env.module, *size_units);
            let Some((_, bit_off, bit_lim)) = read_mctx_fields(env.heap, mctx) else {
                return Ok(fail_pc as usize);
            };
            let Some(sz) = sz_w.as_small().filter(|&n| n >= 0) else {
                return if fail_pc != NO_FAIL_PC {
                    Ok(fail_pc as usize)
                } else {
                    raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG))
                };
            };
            let Some(skip_bits) = (sz as u64).checked_mul(*unit as u64) else {
                return Ok(fail_pc as usize);
            };
            if bit_lim.saturating_sub(bit_off) < skip_bits {
                return Ok(fail_pc as usize);
            }
            let _ = write_mctx_bit_offset(env.heap, mctx, bit_off + skip_bits);
            Ok(pc + 1)
        }
        BsGeneralOp::Int {
            ctx,
            size_units,
            unit,
            signed,
            little,
            dst,
        } => {
            let mctx = read_op16(env.regs, env.saved_words, env.module, *ctx);
            let sz_w = read_op16(env.regs, env.saved_words, env.module, *size_units);
            let Some((orig, bit_off, bit_lim)) = read_mctx_fields(env.heap, mctx) else {
                return Ok(fail_pc as usize);
            };
            let Some(sz) = sz_w.as_small().filter(|&n| n >= 0) else {
                return if fail_pc != NO_FAIL_PC {
                    Ok(fail_pc as usize)
                } else {
                    raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG))
                };
            };
            let Some(nbits) = (sz as u64).checked_mul(*unit as u64) else {
                return Ok(fail_pc as usize);
            };
            if bit_lim.saturating_sub(bit_off) < nbits {
                return Ok(fail_pc as usize);
            }
            if nbits == 0 {
                write_reg16(env.regs, env.saved_words, *dst, RawWord::small(0));
                return Ok(pc + 1);
            }
            // A field wider than 59 bits may hold a value past OTP's small range
            // (an unsigned 60-bit field reaches 2^60 - 1), so it takes the bignum path.
            if nbits > 59 {
                let ctx_op = *ctx;
                let dst_reg = *dst;
                let is_signed = *signed;
                let is_little = *little;
                let val_w = match extract_wide_int_word(
                    env,
                    orig,
                    bit_off as usize,
                    nbits as usize,
                    is_signed,
                    is_little,
                ) {
                    Ok(v) => v,
                    Err(WideIntErr::SystemLimit) => {
                        return if fail_pc != NO_FAIL_PC {
                            Ok(fail_pc as usize)
                        } else {
                            let reason = RawWord::atom(system_limit_atom(env));
                            raise_beam_error(env, pc, reds, ATOM_ERROR, reason)
                        };
                    }
                    Err(WideIntErr::NoMatch) => {
                        return if fail_pc != NO_FAIL_PC {
                            Ok(fail_pc as usize)
                        } else {
                            raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG))
                        };
                    }
                };
                let mctx_post = read_op16(env.regs, env.saved_words, env.module, ctx_op);
                let _ = write_mctx_bit_offset(env.heap, mctx_post, bit_off + nbits);
                write_reg16(env.regs, env.saved_words, dst_reg, val_w);
                return Ok(pc + 1);
            }
            let Some(raw_bits) = read_n_bits(env.heap, orig, bit_off as usize, nbits as usize)
            else {
                return Ok(fail_pc as usize);
            };
            let ordered_u64 = if *little {
                let full_bytes = (nbits >> 3) as usize;
                let rem_bits = (nbits & 7) as usize;
                let body = raw_bits >> rem_bits;
                let mut acc = 0u64;
                for b_idx in 0..full_bytes {
                    let b = (body >> ((full_bytes - 1 - b_idx) * 8)) & 0xFF;
                    acc |= b << (b_idx * 8);
                }
                if rem_bits != 0 {
                    let tail = raw_bits & ((1u64 << rem_bits) - 1);
                    acc |= tail << (full_bytes * 8);
                }
                acc
            } else {
                raw_bits
            };
            let final_i64 = if *signed {
                let shift = 64 - nbits;
                ((ordered_u64 << shift) as i64) >> shift
            } else {
                ordered_u64 as i64
            };
            let Some(val_w) = RawWord::try_from_i64(final_i64) else {
                return Err(TurnOutcome::fault(FAULT_BAD_BS_MATCH));
            };
            let _ = write_mctx_bit_offset(env.heap, mctx, bit_off + nbits);
            write_reg16(env.regs, env.saved_words, *dst, val_w);
            Ok(pc + 1)
        }
        BsGeneralOp::EqBits { ctx, bits, value } => {
            let mctx = read_op16(env.regs, env.saved_words, env.module, *ctx);
            let Some((orig, bit_off, bit_lim)) = read_mctx_fields(env.heap, mctx) else {
                return Ok(fail_pc as usize);
            };
            if bit_lim.saturating_sub(bit_off) < *bits || *bits > 64 {
                return Ok(fail_pc as usize);
            }
            if *bits == 0 {
                return Ok(if *value == 0 {
                    pc + 1
                } else {
                    fail_pc as usize
                });
            }
            let Some(got) = read_n_bits(env.heap, orig, bit_off as usize, *bits as usize) else {
                return Ok(fail_pc as usize);
            };
            let mask = if *bits == 64 {
                u64::MAX
            } else {
                (1u64 << *bits) - 1
            };
            if got == ((*value as u64) & mask) {
                let _ = write_mctx_bit_offset(env.heap, mctx, bit_off + *bits);
                Ok(pc + 1)
            } else {
                Ok(fail_pc as usize)
            }
        }
        BsGeneralOp::MatchString { ctx, bits, bytes } => {
            let mctx = read_op16(env.regs, env.saved_words, env.module, *ctx);
            let Some((orig, bit_off, bit_lim)) = read_mctx_fields(env.heap, mctx) else {
                return Ok(fail_pc as usize);
            };
            let nbits = *bits as u64;
            if bit_lim.saturating_sub(bit_off) < nbits {
                return Ok(fail_pc as usize);
            }
            for k in 0..(*bits as usize) {
                let Some(actual_bit) = read_n_bits(env.heap, orig, (bit_off as usize) + k, 1)
                else {
                    return Ok(fail_pc as usize);
                };
                let exp_bit = ((bytes[k >> 3] >> (7 - (k & 7))) & 1) as u64;
                if actual_bit != exp_bit {
                    return Ok(fail_pc as usize);
                }
            }
            let _ = write_mctx_bit_offset(env.heap, mctx, bit_off + nbits);
            Ok(pc + 1)
        }
        BsGeneralOp::Float {
            ctx,
            size_units,
            unit,
            little,
            dst,
        } => {
            let mctx = read_op16(env.regs, env.saved_words, env.module, *ctx);
            let sz_w = read_op16(env.regs, env.saved_words, env.module, *size_units);
            let Some((orig, bit_off, bit_lim)) = read_mctx_fields(env.heap, mctx) else {
                return Ok(fail_pc as usize);
            };
            let Some(sz) = sz_w.as_small().filter(|&n| n >= 0) else {
                return Ok(fail_pc as usize);
            };
            let Some(nbits) = (sz as u64).checked_mul(*unit as u64) else {
                return Ok(fail_pc as usize);
            };
            if !matches!(nbits, 16 | 32 | 64) || bit_lim.saturating_sub(bit_off) < nbits {
                return Ok(fail_pc as usize);
            }
            let Some(raw_bits) = read_n_bits(env.heap, orig, bit_off as usize, nbits as usize)
            else {
                return Ok(fail_pc as usize);
            };
            let is_little = *little;
            let dst_reg = *dst;
            let f_val = match nbits {
                16 => {
                    let u = if is_little {
                        (raw_bits as u16).swap_bytes()
                    } else {
                        raw_bits as u16
                    };
                    let sign = (u >> 15) & 1;
                    let exp = (u >> 10) & 0x1F;
                    let mant = u & 0x3FF;
                    if exp == 0x1F {
                        f64::NAN
                    } else if exp == 0 {
                        if mant == 0 {
                            if sign == 1 { -0.0 } else { 0.0 }
                        } else {
                            let mag = (mant as f64) * f64::from_bits(0x3E70_0000_0000_0000);
                            if sign == 1 { -mag } else { mag }
                        }
                    } else {
                        let bits64 = ((sign as u64) << 63)
                            | (((exp as u64 + 1023 - 15) & 0x7FF) << 52)
                            | ((mant as u64) << 42);
                        f64::from_bits(bits64)
                    }
                }
                32 => {
                    let u = if is_little {
                        (raw_bits as u32).swap_bytes()
                    } else {
                        raw_bits as u32
                    };
                    f32::from_bits(u) as f64
                }
                _ => {
                    let u = if is_little {
                        raw_bits.swap_bytes()
                    } else {
                        raw_bits
                    };
                    f64::from_bits(u)
                }
            };
            if !f_val.is_finite() {
                return Ok(fail_pc as usize);
            }
            let _ = write_mctx_bit_offset(env.heap, mctx, bit_off + nbits);
            let boxed = alloc_float_gc(env, f_val);
            write_reg16(env.regs, env.saved_words, dst_reg, boxed);
            Ok(pc + 1)
        }
        BsGeneralOp::Utf8 { ctx, dst } => {
            let mctx = read_op16(env.regs, env.saved_words, env.module, *ctx);
            let dst_opt = *dst;
            let Some((orig, bit_off, bit_lim)) = read_mctx_fields(env.heap, mctx) else {
                return Ok(fail_pc as usize);
            };
            let rem = bit_lim.saturating_sub(bit_off);
            if rem < 8 {
                return Ok(fail_pc as usize);
            }
            let Some(b0) = read_n_bits(env.heap, orig, bit_off as usize, 8).map(|v| v as u8) else {
                return Ok(fail_pc as usize);
            };
            let (cp, nbits): (u32, u64) = if b0 < 0x80 {
                (b0 as u32, 8)
            } else if (0xC2..=0xDF).contains(&b0) {
                if rem < 16 {
                    return Ok(fail_pc as usize);
                }
                let b1 = read_n_bits(env.heap, orig, (bit_off + 8) as usize, 8).unwrap_or(0) as u8;
                if (b1 & 0xC0) != 0x80 {
                    return Ok(fail_pc as usize);
                }
                ((((b0 & 0x1F) as u32) << 6) | ((b1 & 0x3F) as u32), 16)
            } else if (0xE0..=0xEF).contains(&b0) {
                if rem < 24 {
                    return Ok(fail_pc as usize);
                }
                let b12 =
                    read_n_bits(env.heap, orig, (bit_off + 8) as usize, 16).unwrap_or(0) as u16;
                let b1 = (b12 >> 8) as u8;
                let b2 = b12 as u8;
                if (b1 & 0xC0) != 0x80 || (b2 & 0xC0) != 0x80 {
                    return Ok(fail_pc as usize);
                }
                let c = (((b0 & 0x0F) as u32) << 12)
                    | (((b1 & 0x3F) as u32) << 6)
                    | ((b2 & 0x3F) as u32);
                if c < 0x800 || (0xD800..=0xDFFF).contains(&c) {
                    return Ok(fail_pc as usize);
                }
                (c, 24)
            } else if (0xF0..=0xF4).contains(&b0) {
                if rem < 32 {
                    return Ok(fail_pc as usize);
                }
                let b123 =
                    read_n_bits(env.heap, orig, (bit_off + 8) as usize, 24).unwrap_or(0) as u32;
                let b1 = ((b123 >> 16) & 0xFF) as u8;
                let b2 = ((b123 >> 8) & 0xFF) as u8;
                let b3 = (b123 & 0xFF) as u8;
                if (b1 & 0xC0) != 0x80 || (b2 & 0xC0) != 0x80 || (b3 & 0xC0) != 0x80 {
                    return Ok(fail_pc as usize);
                }
                let c = (((b0 & 0x07) as u32) << 18)
                    | (((b1 & 0x3F) as u32) << 12)
                    | (((b2 & 0x3F) as u32) << 6)
                    | ((b3 & 0x3F) as u32);
                if !(0x10000..=0x10FFFF).contains(&c) {
                    return Ok(fail_pc as usize);
                }
                (c, 32)
            } else {
                return Ok(fail_pc as usize);
            };
            let _ = write_mctx_bit_offset(env.heap, mctx, bit_off + nbits);
            if let Some(d) = dst_opt {
                write_reg16(env.regs, env.saved_words, d, RawWord::small(cp as i64));
            }
            Ok(pc + 1)
        }
        BsGeneralOp::Utf16 { ctx, little, dst } => {
            let mctx = read_op16(env.regs, env.saved_words, env.module, *ctx);
            let is_little = *little;
            let dst_opt = *dst;
            let Some((orig, bit_off, bit_lim)) = read_mctx_fields(env.heap, mctx) else {
                return Ok(fail_pc as usize);
            };
            let rem = bit_lim.saturating_sub(bit_off);
            if rem < 16 {
                return Ok(fail_pc as usize);
            }
            let Some(raw1) = read_n_bits(env.heap, orig, bit_off as usize, 16) else {
                return Ok(fail_pc as usize);
            };
            let w1 = if is_little {
                (raw1 as u16).swap_bytes()
            } else {
                raw1 as u16
            };
            let (cp, nbits): (u32, u64) = if (0xD800..=0xDBFF).contains(&w1) {
                if rem < 32 {
                    return Ok(fail_pc as usize);
                }
                let Some(raw2) = read_n_bits(env.heap, orig, (bit_off + 16) as usize, 16) else {
                    return Ok(fail_pc as usize);
                };
                let w2 = if is_little {
                    (raw2 as u16).swap_bytes()
                } else {
                    raw2 as u16
                };
                if !(0xDC00..=0xDFFF).contains(&w2) {
                    return Ok(fail_pc as usize);
                }
                let c = 0x10000 + (((w1 - 0xD800) as u32) << 10) + ((w2 - 0xDC00) as u32);
                (c, 32)
            } else if (0xDC00..=0xDFFF).contains(&w1) {
                return Ok(fail_pc as usize);
            } else {
                (w1 as u32, 16)
            };
            let _ = write_mctx_bit_offset(env.heap, mctx, bit_off + nbits);
            if let Some(d) = dst_opt {
                write_reg16(env.regs, env.saved_words, d, RawWord::small(cp as i64));
            }
            Ok(pc + 1)
        }
        BsGeneralOp::Utf32 { ctx, little, dst } => {
            let mctx = read_op16(env.regs, env.saved_words, env.module, *ctx);
            let is_little = *little;
            let dst_opt = *dst;
            let Some((orig, bit_off, bit_lim)) = read_mctx_fields(env.heap, mctx) else {
                return Ok(fail_pc as usize);
            };
            if bit_lim.saturating_sub(bit_off) < 32 {
                return Ok(fail_pc as usize);
            }
            let Some(raw) = read_n_bits(env.heap, orig, bit_off as usize, 32) else {
                return Ok(fail_pc as usize);
            };
            let cp = if is_little {
                (raw as u32).swap_bytes()
            } else {
                raw as u32
            };
            if cp > 0x10FFFF || (0xD800..=0xDFFF).contains(&cp) {
                return Ok(fail_pc as usize);
            }
            let _ = write_mctx_bit_offset(env.heap, mctx, bit_off + 32);
            if let Some(d) = dst_opt {
                write_reg16(env.regs, env.saved_words, d, RawWord::small(cp as i64));
            }
            Ok(pc + 1)
        }
    }
}

fn read_n_bits(heap: &RegionOwner, orig: RawWord, bit_pos: usize, bit_count: usize) -> Option<u64> {
    heap.with_turn_read(orig, |read, _| {
        let s = read.space_slice(orig.0);
        let idx = orig.ptr_index();
        let hdr = s.get(idx)?.0;
        let mut acc = 0u64;
        match hdr & HDR_SUBTAG_MASK {
            HDR_REFC_BIN => {
                let total_len = RawWord::header_payload(hdr);
                let bin_id = s.get(idx + 1)?.0 as u32;
                let slice = read.bins().get_slice(bin_id, total_len)?;
                for k in 0..bit_count {
                    let abs = bit_pos + k;
                    let byte = *slice.get(abs >> 3)?;
                    let bit = (byte >> (7 - (abs & 7))) & 1;
                    acc = (acc << 1) | (bit as u64);
                }
                Some(acc)
            }
            HDR_HEAP_BIN => {
                let total_len = RawWord::header_payload(hdr);
                if bit_pos.checked_add(bit_count)? > total_len.saturating_mul(8) {
                    return None;
                }
                let data_words = total_len.div_ceil(8);
                let words = s.get(idx + 1..idx + 1 + data_words)?;
                for k in 0..bit_count {
                    let abs = bit_pos + k;
                    let byte_idx = abs >> 3;
                    let w = words.get(byte_idx >> 3)?.0;
                    let byte = ((w >> ((byte_idx & 7) * 8)) & 0xFF) as u8;
                    let bit = (byte >> (7 - (abs & 7))) & 1;
                    acc = (acc << 1) | (bit as u64);
                }
                Some(acc)
            }
            _ => None,
        }
    })
    .flatten()
}

// Matches `dreamvm_core_heap::bigint`'s `MAX_BIGINT_BITS` / `MAX_BIGINT_LIMBS`
// (OTP's `BIG_ARITY_MAX` in `erl_term.h`).
const BS_MAX_BIGINT_BITS: usize = if cfg!(target_pointer_width = "64") {
    65_535 * 64
} else {
    131_071 * 32
};
const BS_MAX_BIGINT_LIMBS: usize = BS_MAX_BIGINT_BITS.div_ceil(64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WideIntErr {
    NoMatch,
    SystemLimit,
}

fn check_bs_bigint_magnitude(limbs: &[u64]) -> Result<&[u64], HeapErr> {
    let mut len = limbs.len();
    while len > 0 && limbs[len - 1] == 0 {
        len -= 1;
    }
    let trimmed = &limbs[..len];
    if len > BS_MAX_BIGINT_LIMBS
        || (len == BS_MAX_BIGINT_LIMBS
            && (trimmed[len - 1].leading_zeros() as usize)
                < BS_MAX_BIGINT_LIMBS * 64 - BS_MAX_BIGINT_BITS)
    {
        return Err(HeapErr::SystemLimit);
    }
    Ok(trimmed)
}

enum WideIntScan {
    Immediate(RawWord),
    Big { is_neg: bool, limbs: Vec<u64> },
}

fn extract_wide_int_word(
    env: &mut InterpTurnEnv<'_, '_>,
    orig: RawWord,
    bit_pos: usize,
    nbits: usize,
    signed: bool,
    little: bool,
) -> Result<RawWord, WideIntErr> {
    if nbits == 0 {
        return Ok(RawWord::small(0));
    }
    let scanned = env
        .heap
        .with_turn_read(orig, |read, _| {
            let s = read.space_slice(orig.0);
            let idx = orig.ptr_index();
            let hdr = s.get(idx)?.0;
            enum BinSource<'a> {
                Refc(&'a [u8]),
                Heap {
                    words: &'a [RawWord],
                    total_bytes: usize,
                },
            }
            impl BinSource<'_> {
                #[inline(always)]
                fn total_bits(&self) -> usize {
                    match *self {
                        Self::Refc(slice) => slice.len().saturating_mul(8),
                        Self::Heap { total_bytes, .. } => total_bytes.saturating_mul(8),
                    }
                }
                #[inline(always)]
                fn byte_at(&self, byte_idx: usize) -> Option<u8> {
                    match *self {
                        Self::Refc(slice) => slice.get(byte_idx).copied(),
                        Self::Heap { words, total_bytes } => {
                            if byte_idx >= total_bytes {
                                return None;
                            }
                            let w = words.get(byte_idx >> 3)?.0;
                            Some(((w >> ((byte_idx & 7) * 8)) & 0xFF) as u8)
                        }
                    }
                }
                #[inline(always)]
                fn bit_at(&self, abs_bit: usize) -> Option<u8> {
                    let byte = self.byte_at(abs_bit >> 3)?;
                    Some((byte >> (7 - (abs_bit & 7))) & 1)
                }
            }
            let src = match hdr & HDR_SUBTAG_MASK {
                HDR_REFC_BIN => {
                    let total_len = RawWord::header_payload(hdr);
                    let bin_id = s.get(idx + 1)?.0 as u32;
                    BinSource::Refc(read.bins().get_slice(bin_id, total_len)?)
                }
                HDR_HEAP_BIN => {
                    let total_len = RawWord::header_payload(hdr);
                    let data_words = total_len.div_ceil(8);
                    let words = s.get(idx + 1..idx + 1 + data_words)?;
                    BinSource::Heap {
                        words,
                        total_bytes: total_len,
                    }
                }
                _ => return None,
            };
            if bit_pos.checked_add(nbits)? > src.total_bits() {
                return None;
            }
            let total_bytes = nbits.div_ceil(8);
            let rem_bits = nbits & 7;
            let logical_abs_bit = |sig_idx: usize| -> usize {
                if !little {
                    bit_pos + (nbits - 1 - sig_idx)
                } else {
                    let byte_i = sig_idx >> 3;
                    let bit_in_byte = sig_idx & 7;
                    let width = if byte_i + 1 == total_bytes && rem_bits != 0 {
                        rem_bits
                    } else {
                        8
                    };
                    bit_pos + byte_i * 8 + (width - 1 - bit_in_byte)
                }
            };
            let logical_bit =
                |sig_idx: usize| -> Option<u8> { src.bit_at(logical_abs_bit(sig_idx)) };

            let is_neg = signed && logical_bit(nbits - 1)? != 0;
            let sign_fill = u8::from(is_neg);
            let fill_byte = if is_neg { 0xFFu8 } else { 0x00u8 };

            // Find the most-significant bit differing from `sign_fill`, fast-skipping
            // byte-aligned fill bytes so large leading-zero/sign-extended fields do not
            // allocate or walk bit-by-bit across full bytes.
            let mut first_diff: Option<usize> = None;
            let mut sig = nbits;
            while sig > 0 {
                if !little && (bit_pos + (nbits - sig)).is_multiple_of(8) && sig >= 8 {
                    let byte_idx = (bit_pos + (nbits - sig)) >> 3;
                    if src.byte_at(byte_idx)? == fill_byte {
                        sig -= 8;
                        continue;
                    }
                } else if little && bit_pos.is_multiple_of(8) && sig.is_multiple_of(8) && sig >= 8 {
                    let byte_idx = (bit_pos >> 3) + ((sig - 1) >> 3);
                    if src.byte_at(byte_idx)? == fill_byte {
                        sig -= 8;
                        continue;
                    }
                }
                sig -= 1;
                if logical_bit(sig)? != sign_fill {
                    first_diff = Some(sig);
                    break;
                }
            }

            let Some(p) = first_diff else {
                return Some(Ok(WideIntScan::Immediate(RawWord::small(if is_neg {
                    -1
                } else {
                    0
                }))));
            };

            if !is_neg {
                let mag_bits = p + 1;
                if mag_bits > BS_MAX_BIGINT_BITS {
                    return Some(Err(WideIntErr::SystemLimit));
                }
                let mut limbs = vec![0u64; mag_bits.div_ceil(64)];
                for s_idx in 0..mag_bits {
                    if logical_bit(s_idx)? != 0 {
                        limbs[s_idx >> 6] |= 1u64 << (s_idx & 63);
                    }
                }
                return Some(Ok(WideIntScan::Big {
                    is_neg: false,
                    limbs,
                }));
            }

            // Negative two's complement: `~bits` has its highest `1` bit at `p`.
            // Adding `1` carries past `p` iff every bit in `0..p` is `0`.
            if p + 1 > BS_MAX_BIGINT_BITS {
                return Some(Err(WideIntErr::SystemLimit));
            }
            if p + 1 == BS_MAX_BIGINT_BITS {
                let mut any_lower_one = false;
                let mut k = 0usize;
                while k < p {
                    if !little && k + 8 <= p {
                        // In big-endian, bits `k..k+8` occupy one full byte when `k` sits at
                        // bit index 7 of its byte (`end_abs & 7 == 7`).
                        let end_abs = bit_pos + (nbits - 1 - k);
                        if (end_abs & 7) == 7 {
                            if src.byte_at(end_abs >> 3)? != 0 {
                                any_lower_one = true;
                                break;
                            }
                            k += 8;
                            continue;
                        }
                    } else if little
                        && bit_pos.is_multiple_of(8)
                        && k.is_multiple_of(8)
                        && k + 8 <= p
                    {
                        let byte_idx = (bit_pos >> 3) + (k >> 3);
                        if src.byte_at(byte_idx)? != 0 {
                            any_lower_one = true;
                            break;
                        }
                        k += 8;
                        continue;
                    }
                    if logical_bit(k)? != 0 {
                        any_lower_one = true;
                        break;
                    }
                    k += 1;
                }
                if !any_lower_one {
                    return Some(Err(WideIntErr::SystemLimit));
                }
            }

            let inv_bits = p + 1;
            let mut limbs = vec![0u64; inv_bits.div_ceil(64)];
            for s_idx in 0..inv_bits {
                if logical_bit(s_idx)? == 0 {
                    limbs[s_idx >> 6] |= 1u64 << (s_idx & 63);
                }
            }
            let mut carry = 1u64;
            for limb in &mut limbs {
                let (next, c) = limb.overflowing_add(carry);
                *limb = next;
                carry = u64::from(c);
                if carry == 0 {
                    break;
                }
            }
            if carry != 0 {
                limbs.push(carry);
            }
            Some(Ok(WideIntScan::Big {
                is_neg: true,
                limbs,
            }))
        })
        .flatten()
        .ok_or(WideIntErr::NoMatch)??;

    match scanned {
        WideIntScan::Immediate(w) => Ok(w),
        WideIntScan::Big { is_neg, limbs } => {
            let sys_lim = system_limit_atom(env);
            eval_heap_bigint_op(
                env,
                |h| {
                    let trimmed = check_bs_bigint_magnitude(&limbs)?;
                    Ok(from_sign_and_limbs(h, is_neg, trimmed))
                },
                ATOM_BADARG,
            )
            .map_err(|err_atom| {
                if err_atom == sys_lim {
                    WideIntErr::SystemLimit
                } else {
                    WideIntErr::NoMatch
                }
            })
        }
    }
}

pub fn exec_beam_bs_init_writable(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
) -> Result<usize, TurnOutcome> {
    // `erts_bs_init_writable`: a non-negative small hint is the size, anything
    // else 1024 bytes. A hint past DREAM's binary bound takes the default too.
    let size = match env.regs[0].as_small() {
        Some(n) if (0..=MAX_BS_CREATE_BYTES as i64).contains(&n) => n as usize,
        _ => 1024,
    };
    let Some((mut bin_w, ov)) = env.heap.with_heap_mut(|h| alloc_init_writable_raw(h, size)) else {
        return Err(TurnOutcome::fault(FAULT_BAD_INSN));
    };
    if let Some(ov_ref) = ov {
        env.saved_words.push(bin_w);
        gc_turn_roots(env, Some(&ov_ref), 0);
        bin_w = env.saved_words.pop().unwrap_or(bin_w);
    }
    env.regs[0] = bin_w;
    Ok(pc + 1)
}

/// `bs_create_bin`. Copying binary data charges `reds` as OTP's `BUMP_REDS` does.
pub fn exec_beam_bs_create_bin(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    desc_idx: usize,
) -> Result<usize, TurnOutcome> {
    let Some(desc) = env.module.bs_creates.get(desc_idx) else {
        return Err(TurnOutcome::fault(FAULT_BAD_INSN));
    };
    let fail_pc = desc.fail_pc;
    let dst = desc.dst;
    if desc.alloc_words > 0
        && env.heap.young_top + (desc.alloc_words as usize) > env.heap.young.len()
    {
        gc_turn_roots(env, None, desc.alloc_words as usize);
        if crate::interp::has_isolate_quota_refusal(env) {
            return crate::interp::handle_isolate_quota_refusal(env, pc, *reds);
        }
        let Some(re_desc) = env.module.bs_creates.get(desc_idx) else {
            return Err(TurnOutcome::fault(FAULT_BAD_INSN));
        };
        return finish_bs_create_bin(env, pc, reds, fail_pc, dst, &re_desc.segs);
    }
    finish_bs_create_bin(env, pc, reds, fail_pc, dst, &desc.segs)
}

fn resolve_bs_create_segs<'a>(
    env: &InterpTurnEnv<'_, '_>,
    seg_ops: &'a [BsCreateSegOp],
) -> Vec<BsCreateSeg<'a>> {
    let mut segs: Vec<BsCreateSeg<'a>> = Vec::with_capacity(seg_ops.len());
    for op in seg_ops {
        let resolved = match op {
            BsCreateSegOp::Integer {
                seg,
                flags,
                unit,
                size,
                value,
            } => BsCreateSeg::Integer {
                seg: *seg,
                flags: *flags,
                unit: *unit,
                size: read_op16(env.regs, env.saved_words, env.module, *size),
                value: read_op16(env.regs, env.saved_words, env.module, *value),
            },
            BsCreateSegOp::Float {
                seg,
                flags,
                unit,
                size,
                value,
            } => BsCreateSeg::Float {
                seg: *seg,
                flags: *flags,
                unit: *unit,
                size: read_op16(env.regs, env.saved_words, env.module, *size),
                value: read_op16(env.regs, env.saved_words, env.module, *value),
            },
            BsCreateSegOp::Utf8 { seg, value } => BsCreateSeg::Utf8 {
                seg: *seg,
                value: read_op16(env.regs, env.saved_words, env.module, *value),
            },
            BsCreateSegOp::Utf16 { seg, flags, value } => BsCreateSeg::Utf16 {
                seg: *seg,
                flags: *flags,
                value: read_op16(env.regs, env.saved_words, env.module, *value),
            },
            BsCreateSegOp::Utf32 { seg, flags, value } => BsCreateSeg::Utf32 {
                seg: *seg,
                flags: *flags,
                value: read_op16(env.regs, env.saved_words, env.module, *value),
            },
            BsCreateSegOp::Binary {
                seg,
                unit,
                size,
                value,
            } => BsCreateSeg::Binary {
                seg: *seg,
                unit: *unit,
                size: size.map(|s| read_op16(env.regs, env.saved_words, env.module, s)),
                value: read_op16(env.regs, env.saved_words, env.module, *value),
            },
            BsCreateSegOp::String { seg, bytes } => BsCreateSeg::String {
                seg: *seg,
                bytes: bytes.as_ref(),
            },
            BsCreateSegOp::Append {
                seg,
                unit,
                private,
                value,
            } => BsCreateSeg::Append {
                seg: *seg,
                unit: *unit,
                private: *private,
                value: read_op16(env.regs, env.saved_words, env.module, *value),
            },
        };
        segs.push(resolved);
    }
    segs
}

fn finish_bs_create_bin(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    fail_pc: u32,
    dst: Reg16,
    seg_ops: &[BsCreateSegOp],
) -> Result<usize, TurnOutcome> {
    let segs = resolve_bs_create_segs(env, seg_ops);
    let mut copy_reductions = 0u64;
    let (ret, ov) = if dreamvm_core_heap::quota::has_active_isolate_quota() {
        let (first, tripped, _) = dreamvm_core_heap::quota::with_provisional_quota_check(|| {
            env.heap
                .with_heap_mut(|h| bs_create_bin_raw(h, &segs, &mut copy_reductions))
        });
        drop(segs);
        let Some((ret1, ov1)) = first else {
            return Err(TurnOutcome::fault(FAULT_BAD_INSN));
        };
        if tripped && matches!(ret1, Err(e) if e.kind == BsCreateErrKind::SystemLimit) {
            if let Some(ov_ref) = ov1 {
                gc_turn_roots(env, Some(&ov_ref), 0);
            }
            gc_turn_roots_full(env, 0, true);
            let _ = crate::interp::take_isolate_quota_refusal(env);
            copy_reductions = 0;
            let retry_segs = resolve_bs_create_segs(env, seg_ops);
            let Some((ret2, ov2)) = env
                .heap
                .with_heap_mut(|h| bs_create_bin_raw(h, &retry_segs, &mut copy_reductions))
            else {
                return Err(TurnOutcome::fault(FAULT_BAD_INSN));
            };
            drop(retry_segs);
            (ret2, ov2)
        } else {
            (ret1, ov1)
        }
    } else {
        let Some(pair) = env
            .heap
            .with_heap_mut(|h| bs_create_bin_raw(h, &segs, &mut copy_reductions))
        else {
            return Err(TurnOutcome::fault(FAULT_BAD_INSN));
        };
        drop(segs);
        pair
    };
    charge_reductions(env, reds, copy_reductions);
    match ret {
        Ok(mut out_bin) => {
            if let Some(ov_ref) = ov {
                env.saved_words.push(out_bin);
                gc_turn_roots(env, Some(&ov_ref), 0);
                out_bin = env.saved_words.pop().unwrap_or(out_bin);
                if crate::interp::has_isolate_quota_refusal(env) {
                    return crate::interp::handle_isolate_quota_refusal(env, pc, *reds);
                }
            }
            write_reg16(env.regs, env.saved_words, dst, out_bin);
            Ok(pc + 1)
        }
        Err(bs_err) => {
            if let Some(ov_ref) = ov {
                gc_turn_roots(env, Some(&ov_ref), 0);
                let _ = crate::interp::take_isolate_quota_refusal(env);
            }
            if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                *env.pc = pc as u32;
                *env.reductions_left = 0;
                return Err(TurnOutcome::YIELD);
            }
            if fail_pc != NO_FAIL_PC {
                Ok(fail_pc as usize)
            } else {
                let reason_atom = match bs_err.kind {
                    BsCreateErrKind::SystemLimit => system_limit_atom(env),
                    BsCreateErrKind::BadArg => ATOM_BADARG,
                };
                let cause = bs_fail_cause(env, seg_ops, bs_err);
                let trace = build_bs_create_eep54_trace(env, pc, cause);
                raise_or_unwind(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(reason_atom),
                    Some(trace),
                )
            }
        }
    }
}

/// OTP's `{Segment, Type, Kind, Value}` cause for a failed construction
/// (`erts_prepare_bs_construct_fail_info`, `beam_emu.c`). The value is read from
/// the failed segment's operand again, as the error path may have collected.
fn bs_fail_cause(
    env: &mut InterpTurnEnv<'_, '_>,
    seg_ops: &[BsCreateSegOp],
    err: BsCreateErr,
) -> RawWord {
    let Some(atoms) = env.atoms else {
        return RawWord::nil();
    };
    let op = seg_ops.iter().find(|op| op.seg() == err.segment_1based);
    let (type_name, size_op, value_op) = match op {
        Some(BsCreateSegOp::Integer { size, value, .. }) => ("integer", Some(*size), Some(*value)),
        Some(BsCreateSegOp::Float { size, value, .. }) => ("float", Some(*size), Some(*value)),
        Some(BsCreateSegOp::Binary { size, value, .. }) => ("binary", *size, Some(*value)),
        Some(BsCreateSegOp::Append { value, .. }) => ("binary", None, Some(*value)),
        Some(BsCreateSegOp::Utf8 { value, .. }) => ("utf8", None, Some(*value)),
        Some(BsCreateSegOp::Utf16 { value, .. }) => ("utf16", None, Some(*value)),
        Some(BsCreateSegOp::Utf32 { value, .. }) => ("utf32", None, Some(*value)),
        Some(BsCreateSegOp::String { .. }) => ("string", None, None),
        None => ("none", None, None),
    };
    let read = |env: &InterpTurnEnv<'_, '_>, op: Option<Op16>| {
        op.map_or(RawWord::nil(), |op| {
            read_op16(env.regs, env.saved_words, env.module, op)
        })
    };
    let value = match err.value {
        BsFailValue::Source => read(env, value_op),
        BsFailValue::Size => read(env, size_op),
        BsFailValue::Bits(bits) => alloc_i64_gc(env, i64::try_from(bits).unwrap_or(i64::MAX)),
    };
    env.saved_words.push(value);
    let type_atom = RawWord::atom(atoms.intern(type_name));
    let kind_atom = RawWord::atom(atoms.intern(err.info.atom_name()));
    let value = env.saved_words.pop().unwrap_or(value);
    alloc_tuple_gc(
        env,
        &[
            RawWord::small(i64::from(err.segment_1based)),
            type_atom,
            kind_atom,
            value,
        ],
    )
}

/// The raise trace for a failed construction: the top frame carries
/// `{error_info, #{cause => Cause, function => format_bs_fail, module => erl_erts_errors}}`,
/// as `erts_prepare_bs_construct_fail_info` attaches it.
fn build_bs_create_eep54_trace(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    cause: RawWord,
) -> RawWord {
    env.saved_words.push(cause);
    let depth = backtrace_depth(env).max(1);
    let frames = build_symbolic_trace(env, Some(pc), depth);
    let cause = env.saved_words.pop().unwrap_or(cause);
    let Some(atoms) = env.atoms else {
        return alloc_tuple_gc(
            env,
            &[RawWord::CATCH_VAL, RawWord::atom(ATOM_ERROR), frames],
        );
    };
    // The top frame's words and the entries of its location (`file`, `line`), which the
    // error info follows.
    let head_tail = env
        .heap
        .with_turn_read(frames, |read, bw| {
            let (h, t) = read.as_cons(bw)?;
            let m = read.tuple_element_1based(h, 1)?.raw();
            let f = read.tuple_element_1based(h, 2)?.raw();
            let a = read.tuple_element_1based(h, 3)?.raw();
            let mut location = Vec::new();
            let mut cursor = read.tuple_element_1based(h, 4)?;
            while let Some((entry, rest)) = read.as_cons(cursor) {
                location.push(entry.raw());
                cursor = rest;
            }
            Some(([m, f, a, t.raw()], location))
        })
        .flatten();
    let Some((frame_words, location)) = head_tail else {
        return alloc_tuple_gc(
            env,
            &[RawWord::CATCH_VAL, RawWord::atom(ATOM_ERROR), frames],
        );
    };

    let keys = [
        RawWord::atom(atoms.intern("cause")),
        RawWord::atom(atoms.intern("function")),
        RawWord::atom(atoms.intern("module")),
    ];
    let format_bs_fail = RawWord::atom(atoms.intern("format_bs_fail"));
    let erl_erts_errors = RawWord::atom(atoms.intern("erl_erts_errors"));
    let error_info_atom = RawWord::atom(atoms.intern("error_info"));

    // Rooted across the allocations below: the frame's words, the cause, then the
    // location entries.
    let base = env.saved_words.len();
    env.saved_words.extend_from_slice(&frame_words);
    env.saved_words.push(cause);
    env.saved_words.extend_from_slice(&location);
    let map_opt = env.heap.with_heap_mut(|h| {
        dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
            h,
            &[
                (keys[0], cause),
                (keys[1], format_bs_fail),
                (keys[2], erl_erts_errors),
            ],
        )
    });
    let info_map = match map_opt {
        Some((Ok(mut m_w), ov)) => {
            if let Some(ov_ref) = ov {
                env.saved_words.push(m_w);
                gc_turn_roots(env, Some(&ov_ref), 0);
                m_w = env.saved_words.pop().unwrap_or(m_w);
            }
            m_w
        }
        _ => RawWord::nil(),
    };
    let info_tup = alloc_tuple_gc(env, &[error_info_atom, info_map]);
    let mut info_list = alloc_cons_gc(env, info_tup, RawWord::nil());
    for i in (0..location.len()).rev() {
        let entry = env.saved_words[base + 5 + i];
        info_list = alloc_cons_gc(env, entry, info_list);
    }
    let [m, f, a] = [
        env.saved_words[base],
        env.saved_words[base + 1],
        env.saved_words[base + 2],
    ];
    let top_frame = alloc_tuple_gc(env, &[m, f, a, info_list]);
    let rest = env.saved_words[base + 3];
    let new_frames = alloc_cons_gc(env, top_frame, rest);
    env.saved_words.truncate(base);
    alloc_tuple_gc(
        env,
        &[RawWord::CATCH_VAL, RawWord::atom(ATOM_ERROR), new_frames],
    )
}

/// Result of executing an exported `.beam` function to completion on a standalone `Actor`.
pub enum BeamExecResult {
    Ok {
        actor: Actor,
        value: RawWord,
    },
    Exception {
        actor: Actor,
        class: RawWord,
        reason: RawWord,
    },
    Fault {
        actor: Actor,
        code: u32,
    },
}

impl core::fmt::Debug for BeamExecResult {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Ok { value, .. } => f.debug_struct("Ok").field("value", value).finish(),
            Self::Exception { class, reason, .. } => f
                .debug_struct("Exception")
                .field("class", class)
                .field("reason", reason)
                .finish(),
            Self::Fault { code, .. } => f.debug_struct("Fault").field("code", code).finish(),
        }
    }
}

/// Runs `module:fun_name(args...)` to completion on `dreamvm-core-exec` across multi-turn
/// preemption (128 reductions per turn, at most 100,000 turns) and optional tight `Young`
/// heap capacities. `None` when the export does not exist (an arity above 255 included)
/// or the turn bound runs out.
pub fn execute_beam_mfa(
    code_server: &CodeServer,
    atoms: &AtomTable,
    mod_name: &str,
    fun_name: &str,
    args: &[RawWord],
    young_cap: usize,
    old_cap: usize,
) -> Option<BeamExecResult> {
    let mod_atom = atoms.intern(mod_name);
    let fun_atom = atoms.intern(fun_name);
    let arity = u8::try_from(args.len()).ok()?;
    let (mod_id, entry_pc) = code_server.resolve_export(mod_atom, fun_atom, arity)?;
    let module_arc = code_server.get_arc_by_id(mod_id)?.clone();

    let mut actor = Actor::new_beam(RawWord::pid(1, 1), module_arc, young_cap, old_cap);
    // A tight young capacity is this process's `min_heap_size`, as `spawn_opt` sets it.
    actor
        .exec
        .cold_suspended
        .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty)
        .min_heap_size = young_cap as u64;
    actor
        .exec
        .heap
        .adopt_literals(&code_server.global_literals());
    if let dreamvm_core_actor::ExecutionHome::Beam(beam) = &mut actor.exec.home {
        beam.active_mod_id = mod_id;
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
        actor.hot.reds = 128;
        let outcome = {
            let dreamvm_core_actor::ExecutionHome::Beam(beam) = &mut actor.exec.home else {
                unreachable!()
            };
            let x_window = xregs.load(&actor.hot.x, &actor.exec.x_ext);

            let active_mod: &CodeModule = code_server
                .get_by_id(beam.active_mod_id)
                .unwrap_or(&beam.module);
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
            let out = run_turn(&mut env);
            let x_window = env.x_window;
            beam.active_mod_id = active_id;
            xregs.save(x_window, &mut actor.hot.x, &mut actor.exec.x_ext);
            actor.hot.y_top = beam.saved_words.len() as u32;
            out
        };
        match outcome.view() {
            TurnOutcomeView::Completed(val) => {
                let _ = ATOM_ERROR;
                return Some(BeamExecResult::Ok { actor, value: val });
            }
            TurnOutcomeView::Yield | TurnOutcomeView::Trap => continue,
            TurnOutcomeView::Fault(FAULT_UNCAUGHT_EXCEPTION) => {
                let class = actor.reg(0);
                let reason = actor.reg(1);
                return Some(BeamExecResult::Exception {
                    actor,
                    class,
                    reason,
                });
            }
            TurnOutcomeView::Fault(code) => {
                return Some(BeamExecResult::Fault { actor, code });
            }
            TurnOutcomeView::WaitingRecv
            | TurnOutcomeView::WaitingTimer(_)
            | TurnOutcomeView::WaitingNative
            | TurnOutcomeView::EnterNative => {
                return Some(BeamExecResult::Fault { actor, code: 999 });
            }
        }
    }
    None
}

// ============================================================================
// OTP 29 Selective Receive Markers (`BRecvMarker`) & Native Records (`BNativeRecord`)
// ============================================================================

#[inline]
pub fn read_local_ref_parts(heap: &RegionOwner, w: RawWord) -> Option<(u32, u64)> {
    dreamvm_core_actor::read_local_ref_parts(heap, w)
}

pub fn exec_recv_marker(env: &mut InterpTurnEnv<'_, '_>, insn: Insn) {
    match insn.flags_u8() {
        0 => {
            let slot = env.mailbox.reserve_marker();
            write_reg16(
                env.regs,
                env.saved_words,
                insn.reg_a16(),
                RawWord::small(slot as i64),
            );
        }
        1 => {
            let m_w = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            let r_w = read_op16(env.regs, env.saved_words, env.module, insn.op_b16());
            if let (Some(slot), Some(ref_parts)) =
                (m_w.as_small(), read_local_ref_parts(env.heap, r_w))
                && slot >= 0
            {
                env.mailbox.bind_marker(slot as usize, ref_parts);
            }
        }
        2 => {
            let r_w = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            if let Some(ref_parts) = read_local_ref_parts(env.heap, r_w) {
                env.mailbox
                    .use_marker_by_ref(ref_parts, *env.msg_head, env.save_cursor);
            }
        }
        _ => {
            let r_w = read_op16(env.regs, env.saved_words, env.module, insn.op_a16());
            if let Some(ref_parts) = read_local_ref_parts(env.heap, r_w) {
                env.mailbox.clear_marker_by_ref(ref_parts, env.msg_head);
            }
        }
    }
}

/// Returns `(def_mod_atom, rec_name_atom, is_exported, field_count)` for an `HDR_NATIVE_REC` boxed term.
pub fn read_native_rec_meta(heap: &RegionOwner, w: RawWord) -> Option<(u32, u32, bool, usize)> {
    if w.tag() != TAG_BOXED {
        return None;
    }
    heap.with_turn_read(w, |read, _| {
        let s = read.space_slice(w.0);
        let idx = w.ptr_index();
        let hdr = s.get(idx)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_NATIVE_REC {
            return None;
        }
        let packed = s.get(idx + 1)?.0;
        let mod_atom = (packed >> 32) as u32;
        let rec_atom = packed as u32;
        let is_exp = RawWord::native_rec_is_exported(hdr);
        let len = RawWord::header_payload(hdr);
        Some((mod_atom, rec_atom, is_exp, len))
    })
    .flatten()
}

type DecodedNativeRec = (u32, u32, bool, RawWord, Vec<u32>, Vec<RawWord>);

fn read_native_rec_full(heap: &RegionOwner, w: RawWord) -> Option<DecodedNativeRec> {
    if w.tag() != TAG_BOXED {
        return None;
    }
    heap.with_turn_read(w, |read, _| {
        let s = read.space_slice(w.0);
        let idx = w.ptr_index();
        let hdr = s.get(idx)?.0;
        if (hdr & HDR_SUBTAG_MASK) != HDR_NATIVE_REC {
            return None;
        }
        let len = RawWord::header_payload(hdr);
        let is_exp = RawWord::native_rec_is_exported(hdr);
        let packed = s.get(idx + 1)?.0;
        let kt_w = *s.get(idx + 2)?;
        let vals = s.get(idx + 3..idx + 3 + len)?.to_vec();
        let mut field_atoms = Vec::with_capacity(len);
        if len > 0 {
            let ks_s = read.space_slice(kt_w.0);
            let kt_idx = kt_w.ptr_index();
            for kw in ks_s.get(kt_idx + 1..kt_idx + 1 + len)? {
                field_atoms.push(kw.as_atom()?);
            }
        }
        Some((
            (packed >> 32) as u32,
            packed as u32,
            is_exp,
            kt_w,
            field_atoms,
            vals,
        ))
    })
    .flatten()
}

fn parse_record_id(env: &InterpTurnEnv<'_, '_>, id_w: RawWord) -> Option<(u32, u32)> {
    if let Some(rec_atom) = id_w.as_atom() {
        return Some((env.module.name_atom, rec_atom));
    }
    if id_w.tag() == TAG_TUPLE {
        return env
            .heap
            .with_turn_read(id_w, |read, bw| {
                if read.tuple_arity(bw)? != 2 {
                    return None;
                }
                let m = read.tuple_element_1based(bw, 1)?.as_atom()?;
                let n = read.tuple_element_1based(bw, 2)?.as_atom()?;
                Some((m, n))
            })
            .flatten();
    }
    None
}

fn lookup_record_def<'code>(
    env: &InterpTurnEnv<'_, 'code>,
    def_mod_atom: u32,
    rec_name_atom: u32,
) -> Option<&'code RecordDefDesc> {
    if def_mod_atom == env.module.name_atom {
        return env.module.find_record_def(rec_name_atom);
    }
    let ext_mod = env.code_server.and_then(|cs| cs.get_active(def_mod_atom))?;
    let def = if def_mod_atom == env.module.name_atom {
        env.module.find_record_def(rec_name_atom)
    } else {
        ext_mod
            .record_defs
            .iter()
            .find(|r| r.name_atom == rec_name_atom)
    }?;
    // Note: unsafe lifetime extension is forbidden (`#![forbid(unsafe_code)]`)!
    // Use `cs.active_id_of(def_mod_atom).and_then(|id| cs.get_by_id(id))` which borrows `&'code CodeServer`!
    let _ = def;
    env.code_server
        .and_then(|cs| cs.active_id_of(def_mod_atom))
        .and_then(|id| env.code_server?.get_by_id(id))
        .and_then(|m| m.find_record_def(rec_name_atom))
}

fn alloc_native_rec_gc(
    env: &mut InterpTurnEnv<'_, '_>,
    mod_atom: u32,
    rec_atom: u32,
    is_exported: bool,
    keys_word: RawWord,
    vals: &[RawWord],
) -> RawWord {
    let need = 3 + vals.len();
    let packed = ((mod_atom as u64) << 32) | (rec_atom as u64);
    if env.heap.young_top + need <= env.heap.young.len() {
        let top = env.heap.young_top;
        env.heap.young[top] = RawWord::native_rec_header(vals.len(), is_exported);
        env.heap.young[top + 1] = RawWord(packed);
        env.heap.young[top + 2] = keys_word;
        env.heap.young[top + 3..top + need].copy_from_slice(vals);
        env.heap.young_top = top + need;
        return RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);
    }
    let base = env.saved_words.len();
    env.saved_words.push(keys_word);
    env.saved_words.extend_from_slice(vals);
    gc_turn_roots(env, None, need);
    let top = env.heap.young_top;
    env.heap.young[top] = RawWord::native_rec_header(vals.len(), is_exported);
    env.heap.young[top + 1] = RawWord(packed);
    env.heap.young[top + 2] = env.saved_words[base];
    env.heap.young[top + 3..top + need].copy_from_slice(&env.saved_words[base + 1..]);
    env.saved_words.truncate(base);
    env.heap.young_top = top + need;
    RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
}

pub fn exec_native_record(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    desc_idx: usize,
) -> Result<usize, TurnOutcome> {
    let Some(op) = env.module.native_record_ops.get(desc_idx) else {
        return Err(TurnOutcome::fault(FAULT_BAD_INSN));
    };
    let caller_mod = env.module.name_atom;
    match op {
        NativeRecordOp::IsNativeRecord {
            fail_pc,
            src,
            target,
        } => {
            let val = read_op16(env.regs, env.saved_words, env.module, *src);
            let ok = match (read_native_rec_meta(env.heap, val), *target) {
                (Some(_), None) => true,
                (Some((m, n, _, _)), Some((tm, tn))) => m == tm && n == tn,
                _ => false,
            };
            Ok(if ok { pc + 1 } else { *fail_pc as usize })
        }
        NativeRecordOp::IsAccessible {
            fail_pc,
            src,
            external_only,
        } => {
            let val = read_op16(env.regs, env.saved_words, env.module, *src);
            let ok = match read_native_rec_meta(env.heap, val) {
                Some((m, _, is_exp, _)) => {
                    if *external_only {
                        is_exp
                    } else {
                        is_exp || m == caller_mod
                    }
                }
                None => false,
            };
            Ok(if ok { pc + 1 } else { *fail_pc as usize })
        }
        NativeRecordOp::GetElements {
            fail_pc,
            src,
            elems,
        } => {
            let val = read_op16(env.regs, env.saved_words, env.module, *src);
            let Some((_, _, _, _, field_atoms, field_vals)) = read_native_rec_full(env.heap, val)
            else {
                return Ok(*fail_pc as usize);
            };
            let mut pairs = Vec::with_capacity(elems.len());
            for &(f_atom, dst_reg) in &**elems {
                let Some(pos) = field_atoms.iter().position(|&fa| fa == f_atom) else {
                    return Ok(*fail_pc as usize);
                };
                pairs.push((dst_reg, field_vals[pos]));
            }
            for (dst_reg, fv) in pairs {
                write_reg16(env.regs, env.saved_words, dst_reg, fv);
            }
            Ok(pc + 1)
        }
        NativeRecordOp::GetField {
            fail_pc,
            src,
            id,
            field_atom,
            dst,
        } => {
            let fail = *fail_pc;
            let f_atom = *field_atom;
            let dst_reg = *dst;
            let src_val = read_op16(env.regs, env.saved_words, env.module, *src);
            let id_val = read_op16(env.regs, env.saved_words, env.module, *id);
            let Some((rec_m, rec_n, is_exp, _, field_atoms, field_vals)) =
                read_native_rec_full(env.heap, src_val)
            else {
                if fail != NO_FAIL_PC {
                    return Ok(fail as usize);
                }
                let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), src_val]);
                return raise_beam_error(env, pc, reds, ATOM_ERROR, r);
            };
            if !id_val.is_nil() {
                let Some((exp_m, exp_n)) = parse_record_id(env, id_val) else {
                    if fail != NO_FAIL_PC {
                        return Ok(fail as usize);
                    }
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG));
                };
                if rec_m != exp_m || rec_n != exp_n {
                    if fail != NO_FAIL_PC {
                        return Ok(fail as usize);
                    }
                    let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), src_val]);
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, r);
                }
            }
            if !is_exp && rec_m != caller_mod {
                if fail != NO_FAIL_PC {
                    return Ok(fail as usize);
                }
                let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), src_val]);
                return raise_beam_error(env, pc, reds, ATOM_ERROR, r);
            }
            let Some(pos) = field_atoms.iter().position(|&fa| fa == f_atom) else {
                if fail != NO_FAIL_PC {
                    return Ok(fail as usize);
                }
                let badfield = env.atoms.map_or(ATOM_BADARG, |a| a.intern("badfield"));
                let mn = alloc_tuple_gc(env, &[RawWord::atom(rec_m), RawWord::atom(rec_n)]);
                let inner = alloc_tuple_gc(env, &[mn, RawWord::atom(f_atom)]);
                let r = alloc_tuple_gc(env, &[RawWord::atom(badfield), inner]);
                return raise_beam_error(env, pc, reds, ATOM_ERROR, r);
            };
            write_reg16(env.regs, env.saved_words, dst_reg, field_vals[pos]);
            Ok(pc + 1)
        }
        NativeRecordOp::Put {
            fail_pc,
            id,
            src,
            dst,
            updates,
        } => {
            let fail = *fail_pc;
            let dst_reg = *dst;
            let id_val = read_op16(env.regs, env.saved_words, env.module, *id);
            let src_val = read_op16(env.regs, env.saved_words, env.module, *src);
            let mut eval_updates = Vec::with_capacity(updates.len());
            for &(fa, v_op) in &**updates {
                eval_updates.push((fa, read_op16(env.regs, env.saved_words, env.module, v_op)));
            }

            if src_val.is_nil() {
                // Record creation (`#m:r{...}` or `#r{...}`):
                let Some((def_m, def_n)) = parse_record_id(env, id_val) else {
                    if fail != NO_FAIL_PC {
                        return Ok(fail as usize);
                    }
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG));
                };
                let Some(rdef) = lookup_record_def(env, def_m, def_n) else {
                    if fail != NO_FAIL_PC {
                        return Ok(fail as usize);
                    }
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_UNDEF));
                };
                if !rdef.is_exported && def_m != caller_mod {
                    if fail != NO_FAIL_PC {
                        return Ok(fail as usize);
                    }
                    let badrec = alloc_tuple_gc(env, &[RawWord::atom(def_m), RawWord::atom(def_n)]);
                    let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), badrec]);
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, r);
                }
                let is_exp = rdef.is_exported;
                let keys_w = rdef.keys_lit_word;
                let def_mod_for_defaults = if def_m == caller_mod {
                    env.module
                } else {
                    env.code_server
                        .and_then(|cs| cs.active_id_of(def_m))
                        .and_then(|mid| env.code_server?.get_by_id(mid))
                        .unwrap_or(env.module)
                };
                for &(ufa, _) in &eval_updates {
                    if !rdef.fields.iter().any(|&(dfa, _)| dfa == ufa) {
                        if fail != NO_FAIL_PC {
                            return Ok(fail as usize);
                        }
                        let badfield = env.atoms.map_or(ATOM_BADARG, |a| a.intern("badfield"));
                        let mn = alloc_tuple_gc(env, &[RawWord::atom(def_m), RawWord::atom(def_n)]);
                        let inner = alloc_tuple_gc(env, &[mn, RawWord::atom(ufa)]);
                        let r = alloc_tuple_gc(env, &[RawWord::atom(badfield), inner]);
                        return raise_beam_error(env, pc, reds, ATOM_ERROR, r);
                    }
                }
                let mut vals = Vec::with_capacity(rdef.fields.len());
                for &(dfa, def_opt) in &*rdef.fields {
                    if let Some(&(_, uv)) = eval_updates.iter().find(|&&(ufa, _)| ufa == dfa) {
                        vals.push(uv);
                    } else if let Some(def_op) = def_opt {
                        vals.push(read_op16(
                            env.regs,
                            env.saved_words,
                            def_mod_for_defaults,
                            def_op,
                        ));
                    } else {
                        if fail != NO_FAIL_PC {
                            return Ok(fail as usize);
                        }
                        let novalue = env.atoms.map_or(ATOM_BADARG, |a| a.intern("novalue"));
                        let mn = alloc_tuple_gc(env, &[RawWord::atom(def_m), RawWord::atom(def_n)]);
                        let inner = alloc_tuple_gc(env, &[mn, RawWord::atom(dfa)]);
                        let r = alloc_tuple_gc(env, &[RawWord::atom(novalue), inner]);
                        return raise_beam_error(env, pc, reds, ATOM_ERROR, r);
                    }
                }
                let rec_w = alloc_native_rec_gc(env, def_m, def_n, is_exp, keys_w, &vals);
                if crate::interp::has_isolate_quota_refusal(env) {
                    return crate::interp::handle_isolate_quota_refusal(env, pc, reds);
                }
                write_reg16(env.regs, env.saved_words, dst_reg, rec_w);
                Ok(pc + 1)
            } else {
                // Record update (`Src#m:r{...}` or `Src#_ { ... }`):
                let Some((rec_m, rec_n, is_exp, keys_w, field_atoms, mut vals)) =
                    read_native_rec_full(env.heap, src_val)
                else {
                    if fail != NO_FAIL_PC {
                        return Ok(fail as usize);
                    }
                    let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), src_val]);
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, r);
                };
                if !id_val.is_nil() {
                    let Some((exp_m, exp_n)) = parse_record_id(env, id_val) else {
                        if fail != NO_FAIL_PC {
                            return Ok(fail as usize);
                        }
                        return raise_beam_error(
                            env,
                            pc,
                            reds,
                            ATOM_ERROR,
                            RawWord::atom(ATOM_BADARG),
                        );
                    };
                    if rec_m != exp_m || rec_n != exp_n {
                        if fail != NO_FAIL_PC {
                            return Ok(fail as usize);
                        }
                        let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), src_val]);
                        return raise_beam_error(env, pc, reds, ATOM_ERROR, r);
                    }
                }
                if !is_exp && rec_m != caller_mod {
                    if fail != NO_FAIL_PC {
                        return Ok(fail as usize);
                    }
                    let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), src_val]);
                    return raise_beam_error(env, pc, reds, ATOM_ERROR, r);
                }
                for &(ufa, uv) in &eval_updates {
                    let Some(pos) = field_atoms.iter().position(|&fa| fa == ufa) else {
                        if fail != NO_FAIL_PC {
                            return Ok(fail as usize);
                        }
                        let badfield = env.atoms.map_or(ATOM_BADARG, |a| a.intern("badfield"));
                        let mn = alloc_tuple_gc(env, &[RawWord::atom(rec_m), RawWord::atom(rec_n)]);
                        let inner = alloc_tuple_gc(env, &[mn, RawWord::atom(ufa)]);
                        let r = alloc_tuple_gc(env, &[RawWord::atom(badfield), inner]);
                        return raise_beam_error(env, pc, reds, ATOM_ERROR, r);
                    };
                    vals[pos] = uv;
                }
                let rec_w = alloc_native_rec_gc(env, rec_m, rec_n, is_exp, keys_w, &vals);
                if crate::interp::has_isolate_quota_refusal(env) {
                    return crate::interp::handle_isolate_quota_refusal(env, pc, reds);
                }
                write_reg16(env.regs, env.saved_words, dst_reg, rec_w);
                Ok(pc + 1)
            }
        }
    }
}

fn read_heap_bin_16(heap: &RegionOwner, w: RawWord) -> Option<[u8; 16]> {
    if w.tag() != TAG_BOXED {
        return None;
    }
    heap.with_turn_read(w, |read, _| {
        let bv = dreamvm_core_heap::binary::read_binary(read, read.brand(w))?;
        bv.as_slice().try_into().ok()
    })
    .flatten()
}

/// The node slot of a boxed external identity given from its header word on, in
/// either reference layout. `None` for a malformed or truncated record.
fn external_id_node_slot(words: &[RawWord]) -> Option<dreamvm_core_word::NodeSlot> {
    let hdr = words.first()?.0;
    if (hdr & HDR_SUBTAG_MASK) != dreamvm_core_word::HDR_EXTERNAL_ID {
        return None;
    }
    if dreamvm_core_word::HeaderWord(hdr).flags() & 0b11
        == dreamvm_core_word::erly_bridge::EXT_ID_KIND_REF
    {
        return dreamvm_core_word::erly_bridge::external_ref_parts(words).map(|(slot, ..)| slot);
    }
    let slot = u32::try_from(RawWord::header_payload(hdr) as u64).ok()?;
    Some(dreamvm_core_word::NodeSlot(slot))
}

fn resolve_external_id_node_atom(env: &InterpTurnEnv<'_, '_>, w: RawWord) -> Option<u32> {
    if w.tag() != TAG_BOXED {
        return None;
    }
    let (cs, atoms) = (env.code_server?, env.atoms?);
    let slot = env
        .heap
        .with_turn_read(w, |read, _| {
            let s = read.space_slice(w.0);
            let hdr = s.get(w.ptr_index())?.0;
            let len = dreamvm_core_word::erly_bridge::external_id_words(hdr);
            external_id_node_slot(s.get(w.ptr_index()..w.ptr_index() + len)?)
        })
        .flatten()?;
    let (node_name, _) = cs.nodes.resolve(slot)?;
    Some(atoms.intern(&node_name))
}

fn parse_core_term_to_binary_opts(
    heap: &RegionOwner,
    atoms: &AtomTable,
    opts_w: RawWord,
    local_hash_seed: u32,
) -> Option<dreamvm_etf::core_wire::CoreTermToBinaryOpts> {
    use dreamvm_etf::core_wire::{CoreMinorVersion, CoreTermToBinaryOpts};
    let items = unpack_proper_list(heap, opts_w)?;
    let mut opts = CoreTermToBinaryOpts {
        local_hash_seed,
        ..CoreTermToBinaryOpts::default()
    };
    for item in items {
        if let Some(a_name) = item.as_atom().and_then(|id| atoms.resolve(id)) {
            match a_name.as_str() {
                "compressed" => opts.compressed = Some(6),
                "deterministic" => opts.deterministic = true,
                "local" => opts.local = true,
                _ => return None,
            }
            continue;
        }
        let kv = heap
            .with_turn_read(item, |read, bw| {
                if read.tuple_arity(bw)? != 2 {
                    return None;
                }
                Some((
                    read.tuple_element_1based(bw, 1)?.raw(),
                    read.tuple_element_1based(bw, 2)?.raw(),
                ))
            })
            .flatten()?;
        let k_name = kv.0.as_atom().and_then(|id| atoms.resolve(id))?;
        match k_name.as_str() {
            "compressed" => {
                let lvl = kv.1.as_small()?;
                if !(0..=9).contains(&lvl) {
                    return None;
                }
                opts.compressed = Some(lvl as u8);
            }
            "minor_version" => match kv.1.as_small()? {
                0 => opts.minor_version = CoreMinorVersion::V0,
                1 => opts.minor_version = CoreMinorVersion::V1,
                2 => opts.minor_version = CoreMinorVersion::V2,
                _ => return None,
            },
            _ => return None,
        }
    }
    if opts.deterministic && opts.local {
        return None;
    }
    Some(opts)
}

/// `pid_to_list/1`, `port_to_list/1` and `ref_to_list/1` of a remote identity, as the
/// term printer spells it. Returns `None` for local identities and for a mismatched
/// argument, which keep the registry implementation and its `badarg`.
fn format_external_identity(
    env: &InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    fun_atom: u32,
    arg: RawWord,
) -> Option<String> {
    let want = match atoms.resolve(fun_atom)?.as_str() {
        "pid_to_list" => dreamvm_core_word::erly_bridge::EXT_ID_KIND_PID,
        "port_to_list" => dreamvm_core_word::erly_bridge::EXT_ID_KIND_PORT,
        _ => dreamvm_core_word::erly_bridge::EXT_ID_KIND_REF,
    };
    if external_id_kind(env.heap, arg)? != want {
        return None;
    }
    env.heap
        .with_turn_read(arg, |read, _| {
            let words = read.space_slice(arg.0).get(arg.ptr_index()..)?;
            dreamvm_core_heap::term_printer::external_identity_text(
                &env.code_server?.nodes,
                atoms,
                words,
            )
        })
        .flatten()
}

/// Encodes `args_raw[0]` with the options in `args_raw[1]` (when `arity == 2`) as
/// `erlang:term_to_binary/1,2` does, under the VM's node identity.
///
/// The local funs `term_to_binary/1,2` writes: the calling turn's modules and
/// this VM's `init` process as creator.
struct TurnLocalFuns<F> {
    lambda: F,
    creator: RawWord,
}

impl<F: Fn(u8, u64) -> Option<LocalFunWireMeta>> LocalFunEncoder for TurnLocalFuns<F> {
    fn lambda(&self, flags: u8, packed: u64) -> Option<LocalFunWireMeta> {
        (self.lambda)(flags, packed)
    }

    fn creator(&self) -> Option<RawWord> {
        Some(self.creator)
    }
}

/// `term_to_binary/1` of a detached trace message, the bytes `erl_tracer`
/// writes to a tracer port (`erl_tracer_nif.c`). A fun in the message is
/// encoded from the module that defines it, as for any other process.
pub(crate) fn encode_trace_message(
    code_server: &CodeServer,
    atoms: &AtomTable,
    payload: &dreamvm_core_actor::kernel::DetachedTerm,
    tracee: RawWord,
) -> Option<Vec<u8>> {
    let mut scratch = RegionOwner::with_capacity(16, 4);
    let root = payload.materialize_into(&mut scratch);
    let mut local_vm_id = code_server.local_vm_identity();
    if local_vm_id.node_atom_id == 0 {
        local_vm_id.node_atom_id = atoms.intern(&local_vm_id.node_name);
    }
    let opts = dreamvm_etf::core_wire::CoreTermToBinaryOpts {
        local_hash_seed: local_vm_id.creation ^ 0x2905_D2EA,
        ..dreamvm_etf::core_wire::CoreTermToBinaryOpts::default()
    };
    let lambda = |flags: u8, packed: u64| -> Option<LocalFunWireMeta> {
        let lam_idx = (packed >> 32) as usize;
        let code = if (flags & CLOSURE_FLAG_HAS_MOD_ID) != 0 {
            code_server.fun_code(packed as u32)?
        } else {
            dreamvm_core_code::FunCode::Loaded(
                code_server.get_by_id(code_server.active_id_of(packed as u32)?)?,
            )
        };
        let lam = code.lambdas().get(lam_idx)?;
        Some(LocalFunWireMeta {
            mod_atom: code.module(),
            arity: lam.arity,
            uniq: code.md5(),
            index: lam.index,
            old_index: lam.old_index as i32,
            old_uniq: lam.old_uniq as i32,
        })
    };
    let resolver = TurnLocalFuns {
        lambda,
        creator: code_server.boot_init.get().copied().unwrap_or(tracee),
    };
    scratch
        .with_turn_read(root, |read, _| {
            let etf_ctx = dreamvm_core_heap::etf_wire::EtfContext {
                atoms,
                nodes: &code_server.nodes,
                local_id: &local_vm_id,
                cold_table: None,
            };
            dreamvm_etf::core_wire::term_to_binary_with_funs(
                read,
                root,
                etf_ctx,
                opts,
                Some(&resolver),
            )
        })?
        .ok()
}

/// `measure_only` is `erlang:external_size/1,2`: the size is that of the
/// uncompressed form, so a `compressed` option is validated and then ignored.
/// `iovec` also reports the payloads `term_to_iovec` references.
fn encode_term_bytes(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    arity: u8,
    args_raw: &[RawWord],
    measure_only: bool,
    iovec: bool,
) -> Result<dreamvm_etf::core_wire::CoreIovecEncoding, (BifErr, RawWord)> {
    let cur_mod = env.module;
    let cs_opt = env.code_server;
    let fallback_nodes = dreamvm_core_word::NodeIdentityTable::new();
    let (nodes_ref, mut local_vm_id) = match cs_opt {
        Some(cs) => (cs.nodes.as_ref(), cs.local_vm_identity()),
        None => (
            &fallback_nodes,
            dreamvm_core_heap::etf_wire::VmIdentity::new(atoms, "nonode@nohost", 0),
        ),
    };
    if local_vm_id.node_atom_id == 0 {
        local_vm_id.node_atom_id = atoms.intern(&local_vm_id.node_name);
    }
    let local_seed = dreamvm_etf::core_wire::local_hash_seed(local_vm_id.creation);
    let term = args_raw.first().copied().unwrap_or(RawWord::nil());
    let opts = if arity == 2 {
        let opts_w = args_raw.get(1).copied().unwrap_or(RawWord::nil());
        let Some(parsed) = parse_core_term_to_binary_opts(env.heap, atoms, opts_w, local_seed)
        else {
            return Err((BifErr::BadArg, RawWord::nil()));
        };
        parsed
    } else {
        dreamvm_etf::core_wire::CoreTermToBinaryOpts {
            local_hash_seed: local_seed,
            ..dreamvm_etf::core_wire::CoreTermToBinaryOpts::default()
        }
    };
    let opts = dreamvm_etf::core_wire::CoreTermToBinaryOpts {
        compressed: opts.compressed.filter(|_| !measure_only),
        ..opts
    };

    let lambda = |flags: u8, packed: u64| -> Option<LocalFunWireMeta> {
        let code = local_fun_code(cs_opt, cur_mod, flags, packed)?;
        let lam = code.lambdas().get((packed >> 32) as usize).copied()?;
        Some(LocalFunWireMeta {
            mod_atom: code.module(),
            arity: lam.arity,
            uniq: code.md5(),
            index: lam.index,
            old_index: lam.old_index as i32,
            old_uniq: lam.old_uniq as i32,
        })
    };
    let resolver = TurnLocalFuns {
        lambda,
        creator: fun_info_init_pid(env),
    };

    let encoded_res = env.heap.with_turn_read(term, |read, _| {
        let etf_ctx = dreamvm_core_heap::etf_wire::EtfContext {
            atoms,
            nodes: nodes_ref,
            local_id: &local_vm_id,
            cold_table: None,
        };
        if iovec {
            dreamvm_etf::core_wire::term_to_iovec_with_funs(
                read,
                term,
                etf_ctx,
                opts,
                Some(&resolver),
            )
        } else {
            dreamvm_etf::core_wire::term_to_binary_with_funs(
                read,
                term,
                etf_ctx,
                opts,
                Some(&resolver),
            )
            .map(|bytes| dreamvm_etf::core_wire::CoreIovecEncoding {
                bytes,
                referenced: Vec::new(),
                prefix_len: 0,
            })
        }
    });
    match encoded_res {
        Some(Ok(encoding)) => Ok(encoding),
        Some(Err(dreamvm_etf::core_wire::CoreEtfErr::SystemLimit)) => {
            Err((BifErr::SystemLimit, RawWord::nil()))
        }
        _ => Err((BifErr::BadArg, RawWord::nil())),
    }
}

/// `erlang:external_size/1,2`: the byte size `term_to_binary/1,2` would produce
/// without compression.
fn eval_external_size(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    arity: u8,
    args_raw: &[RawWord],
) -> Result<RawWord, (BifErr, RawWord)> {
    let bytes = encode_term_bytes(env, atoms, arity, args_raw, true, false)?.bytes;
    i64::try_from(bytes.len())
        .ok()
        .filter(|size| *size <= dreamvm_core_word::SMALL_MAX)
        .map(RawWord::small)
        .ok_or((BifErr::SystemLimit, RawWord::nil()))
}

/// Inline byte threshold for single-pass `term_to_binary` / `term_to_iovec` (`128 KiB`).
const T2B_INLINE_BYTES: usize = 131_072;
/// Inline node threshold for single-pass `term_to_binary` / `term_to_iovec`.
const T2B_INLINE_NODES: usize = 32_768;

/// Materializes a finished [`CoreIovecEncoding`] as an iolist of binaries on `heap`.
fn materialize_iovec_in_heap(
    heap: &mut dreamvm_core_heap::region::HeapMut<'_>,
    encoding: &dreamvm_etf::core_wire::CoreIovecEncoding,
) -> Result<RawWord, dreamvm_core_heap::region::HeapErr> {
    use dreamvm_core_heap::binary::{alloc_shared_refc_bin_raw, alloc_sub_bin_raw};

    let bytes = &encoding.bytes;
    enum Piece {
        Copy(usize, usize),
        Reference(RawWord),
    }
    let mut pieces = Vec::new();
    let mut at = 0;
    if encoding.prefix_len > 0 {
        pieces.push(Piece::Copy(0, encoding.prefix_len));
        at = encoding.prefix_len;
    }
    for mark in &encoding.referenced {
        if mark.start > at {
            pieces.push(Piece::Copy(at, mark.start));
        }
        pieces.push(Piece::Reference(mark.source));
        at = mark.start + mark.len;
    }
    if at < bytes.len() {
        pieces.push(Piece::Copy(at, bytes.len()));
    }

    let copied: Vec<u8> = pieces
        .iter()
        .filter_map(|piece| match piece {
            Piece::Copy(start, end) => Some(&bytes[*start..*end]),
            Piece::Reference(_) => None,
        })
        .flatten()
        .copied()
        .collect();

    if !copied.is_empty() {
        dreamvm_core_heap::binary::check_offheap_binary_quota(copied.len())?;
    }
    let backing = (!copied.is_empty()).then(|| {
        alloc_shared_refc_bin_raw(
            heap,
            std::sync::Arc::new(dreamvm_core_heap::region::alloc_tracked_bin_box(&copied)),
        )
    });
    let mut elements = Vec::with_capacity(pieces.len());
    let mut offset = 0;
    for piece in &pieces {
        elements.push(match piece {
            Piece::Reference(source) => *source,
            Piece::Copy(start, end) => {
                let len = end - start;
                let word = match backing {
                    Some(backing) => {
                        alloc_sub_bin_raw(heap, 0, 0, backing, offset, len).unwrap_or(backing)
                    }
                    None => {
                        dreamvm_core_heap::binary::try_alloc_binary_raw(heap, &bytes[*start..*end])?
                    }
                };
                offset += len;
                word
            }
        });
    }
    let mut list = RawWord::nil();
    for element in elements.into_iter().rev() {
        list = heap.alloc_cons(element, list);
    }
    Ok(list)
}

/// Genuine mid-stream resumable continuation for large (`> 128 KiB` / `> 32K` nodes)
/// `erlang:term_to_binary/1,2` and `erlang:term_to_iovec/1,2` calls.
struct YieldingTermToBinary {
    encoder: dreamvm_etf::core_wire::CoreTermEncoder,
    iovec: bool,
    nodes: std::sync::Arc<dreamvm_core_word::NodeIdentityTable>,
    local_id: dreamvm_core_heap::etf_wire::VmIdentity,
}

impl dreamvm_core_bif::yielding::CoreYieldingBif for YieldingTermToBinary {
    fn step(
        &mut self,
        ctx: &mut dreamvm_core_bif::BifCtx<'_>,
        atoms: &AtomTable,
        resources: &mut dreamvm_core_heap::cold_resources::ColdResourceTable,
        roots: &mut dreamvm_core_heap::ProcWordVec,
        reductions_budget: u32,
    ) -> dreamvm_core_bif::yielding::CoreYieldStep {
        let _ = (ctx, atoms, resources, roots, reductions_budget);
        dreamvm_core_bif::yielding::CoreYieldStep::Failed {
            err: BifErr::BadArg,
            culprit: RawWord::nil(),
            reductions: 1,
        }
    }

    fn step_with_exports(
        &mut self,
        ctx: &mut dreamvm_core_bif::BifCtx<'_>,
        atoms: &AtomTable,
        _resources: &mut dreamvm_core_heap::cold_resources::ColdResourceTable,
        _roots: &mut dreamvm_core_heap::ProcWordVec,
        reductions_budget: u32,
        exports: dreamvm_core_bif::yielding::LiveExports<'_>,
    ) -> dreamvm_core_bif::yielding::CoreYieldStep {
        use dreamvm_core_bif::yielding::CoreYieldStep;
        use dreamvm_etf::core_wire::{CoreEncodeStep, CoreEtfErr};

        let enc = &mut self.encoder;
        let max_bytes = (reductions_budget.max(1) as usize).saturating_mul(256);
        let max_nodes = (reductions_budget.max(1) as usize).saturating_mul(64);
        let step_res = {
            let read = dreamvm_core_heap::region::TurnRead::new(
                [
                    &ctx.heap.young[..ctx.heap.young_top],
                    ctx.heap.old,
                    ctx.heap.lit,
                    &[],
                ],
                ctx.heap.bins,
            );
            let etf_ctx = dreamvm_core_heap::etf_wire::EtfContext {
                atoms,
                nodes: &self.nodes,
                local_id: &self.local_id,
                cold_table: None,
            };
            enc.step_chunk(
                &read,
                etf_ctx,
                exports.local_fun_encoder,
                max_bytes,
                max_nodes,
            )
        };
        let (reds, encoding) = match step_res {
            Ok((CoreEncodeStep::Paused, _, _)) => {
                return CoreYieldStep::BudgetExhausted {
                    reductions: reductions_budget,
                };
            }
            Ok((CoreEncodeStep::Done, bytes_delta, nodes_delta)) => {
                (t2b_reductions(bytes_delta, nodes_delta), enc.finish())
            }
            Err(err) => (0, Err(err)),
        };
        let built = encoding.and_then(|encoding| {
            if self.iovec {
                materialize_iovec_in_heap(&mut ctx.heap, &encoding)
            } else {
                dreamvm_core_heap::binary::try_alloc_binary_raw(&mut ctx.heap, &encoding.bytes)
            }
            .map_err(|_| CoreEtfErr::SystemLimit)
        });
        match built {
            Ok(result) => CoreYieldStep::Complete {
                result,
                reductions: reds,
            },
            Err(err) => CoreYieldStep::Failed {
                err: match err {
                    CoreEtfErr::SystemLimit => BifErr::SystemLimit,
                    _ => BifErr::BadArg,
                },
                culprit: RawWord::nil(),
                reductions: reds.max(1),
            },
        }
    }

    fn visit_roots(&mut self, visit: &mut dyn FnMut(&mut RawWord)) {
        self.encoder.visit_roots(visit);
    }
}

/// Reductions for encoding work: one per 256 bytes or 64 nodes, whichever is more.
fn t2b_reductions(bytes: usize, nodes: usize) -> u32 {
    u32::try_from((bytes >> 8).max(nodes >> 6)).unwrap_or(u32::MAX)
}

/// Single-pass `erlang:term_to_binary/1,2` and `erlang:term_to_iovec/1,2`.
///
/// Terms finishing within `128 KiB` / `32,768` nodes complete inline in Slice 0
/// with zero continuation allocation and charge [`t2b_reductions`] for their work,
/// hashing and compression included.
/// Larger terms suspend the live [`dreamvm_etf::core_wire::CoreTermEncoder`]
/// workstack across turns, reporting the real public MFA.
fn eval_term_to_binary_or_iovec(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    arity: u8,
    args_raw: &mut [RawWord],
    iovec: bool,
) -> Result<RawWord, CoreBifFailure> {
    use dreamvm_etf::core_wire::{CoreEncodeStep, CoreEtfErr, CoreTermEncoder};

    let map_err = |err: CoreEtfErr| match err {
        CoreEtfErr::SystemLimit => CoreBifFailure::Fast(BifErr::SystemLimit, RawWord::nil()),
        _ => CoreBifFailure::Fast(BifErr::BadArg, RawWord::nil()),
    };

    let cur_mod = env.module;
    let cs_opt = env.code_server;
    let (nodes, mut local_vm_id) = match cs_opt {
        Some(cs) => (std::sync::Arc::clone(&cs.nodes), cs.local_vm_identity()),
        None => (
            std::sync::Arc::new(dreamvm_core_word::NodeIdentityTable::new()),
            dreamvm_core_heap::etf_wire::VmIdentity::new(atoms, "nonode@nohost", 0),
        ),
    };
    if local_vm_id.node_atom_id == 0 {
        local_vm_id.node_atom_id = atoms.intern(&local_vm_id.node_name);
    }
    let local_seed = dreamvm_etf::core_wire::local_hash_seed(local_vm_id.creation);
    let term = args_raw.first().copied().unwrap_or(RawWord::nil());
    let opts = if arity == 2 {
        let opts_w = args_raw.get(1).copied().unwrap_or(RawWord::nil());
        let Some(parsed) = parse_core_term_to_binary_opts(env.heap, atoms, opts_w, local_seed)
        else {
            return Err(CoreBifFailure::Fast(BifErr::BadArg, RawWord::nil()));
        };
        parsed
    } else {
        dreamvm_etf::core_wire::CoreTermToBinaryOpts {
            local_hash_seed: local_seed,
            ..dreamvm_etf::core_wire::CoreTermToBinaryOpts::default()
        }
    };

    let mut encoder = CoreTermEncoder::new(term, opts, iovec).map_err(map_err)?;
    let lambda = |flags: u8, packed: u64| -> Option<LocalFunWireMeta> {
        let code = local_fun_code(cs_opt, cur_mod, flags, packed)?;
        let lam = code.lambdas().get((packed >> 32) as usize).copied()?;
        Some(LocalFunWireMeta {
            mod_atom: code.module(),
            arity: lam.arity,
            uniq: code.md5(),
            index: lam.index,
            old_index: lam.old_index as i32,
            old_uniq: lam.old_uniq as i32,
        })
    };
    let resolver = TurnLocalFuns {
        lambda,
        creator: fun_info_init_pid(env),
    };

    let step_res = env.heap.with_turn_read(term, |read, _| {
        let etf_ctx = dreamvm_core_heap::etf_wire::EtfContext {
            atoms,
            nodes: &nodes,
            local_id: &local_vm_id,
            cold_table: None,
        };
        encoder.step_chunk(
            read,
            etf_ctx,
            Some(&resolver),
            T2B_INLINE_BYTES,
            T2B_INLINE_NODES,
        )
    });
    let (step, bytes_delta, nodes_delta) = match step_res {
        Some(Ok(tuple)) => tuple,
        Some(Err(err)) => return Err(map_err(err)),
        None => return Err(CoreBifFailure::Fast(BifErr::BadArg, RawWord::nil())),
    };

    match step {
        CoreEncodeStep::Done => {
            let mut encoding = encoder.finish().map_err(map_err)?;
            let extra = t2b_reductions(bytes_delta, nodes_delta);
            if extra > 0 {
                set_pending_bif_extra_reductions(extra);
            }
            if dreamvm_core_heap::quota::has_active_isolate_quota() {
                let needed_bin = if iovec {
                    let ref_sum: usize = encoding.referenced.iter().map(|m| m.len).sum();
                    encoding.bytes.len().saturating_sub(ref_sum)
                } else if encoding.bytes.len() > dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT {
                    encoding.bytes.len()
                } else {
                    0
                };
                if needed_bin > 0 {
                    let fits = dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
                        acct.would_fit_binary_bytes(needed_bin)
                    })
                    .unwrap_or(true);
                    if !fits {
                        let base = env.saved_words.len();
                        env.saved_words.extend_from_slice(args_raw);
                        let refs_base = env.saved_words.len();
                        for mark in &encoding.referenced {
                            env.saved_words.push(mark.source);
                        }
                        gc_turn_roots_full(env, 0, true);
                        let _ = crate::interp::take_isolate_quota_refusal(env);
                        for (i, mark) in encoding.referenced.iter_mut().enumerate() {
                            mark.source = env.saved_words[refs_base + i];
                        }
                        args_raw.copy_from_slice(&env.saved_words[base..refs_base]);
                        env.saved_words.truncate(base);
                    }
                }
            }
            let built = env.heap.with_heap_mut(|h| {
                if iovec {
                    materialize_iovec_in_heap(h, &encoding)
                } else {
                    dreamvm_core_heap::binary::try_alloc_binary_raw(h, &encoding.bytes)
                }
            });
            let Some((res_val, overflow)) = built else {
                return Err(CoreBifFailure::Fast(BifErr::BadArg, RawWord::nil()));
            };
            match res_val {
                Ok(mut val) => {
                    if let Some(ov) = overflow {
                        let base = env.saved_words.len();
                        env.saved_words.extend_from_slice(args_raw);
                        env.saved_words.push(val);
                        gc_turn_roots(env, Some(&ov), 0);
                        val = env.saved_words.pop().unwrap_or(val);
                        args_raw.copy_from_slice(&env.saved_words[base..]);
                        env.saved_words.truncate(base);
                        if crate::interp::take_isolate_quota_refusal(env) {
                            let _ = val;
                            let base = env.saved_words.len();
                            env.saved_words.extend_from_slice(args_raw);
                            gc_turn_roots_full(env, 0, true);
                            args_raw.copy_from_slice(&env.saved_words[base..]);
                            env.saved_words.truncate(base);
                            let _ = crate::interp::take_isolate_quota_refusal(env);
                            return Err(CoreBifFailure::Fast(BifErr::SystemLimit, RawWord::nil()));
                        }
                    }
                    let _ = val;
                    Ok(val)
                }
                Err(_) => {
                    if let Some(ov) = overflow {
                        let base = env.saved_words.len();
                        env.saved_words.extend_from_slice(args_raw);
                        gc_turn_roots(env, Some(&ov), 0);
                        args_raw.copy_from_slice(&env.saved_words[base..]);
                        env.saved_words.truncate(base);
                        let _ = crate::interp::take_isolate_quota_refusal(env);
                    }
                    Err(CoreBifFailure::Fast(BifErr::SystemLimit, RawWord::nil()))
                }
            }
        }
        CoreEncodeStep::Paused => {
            let extra = t2b_reductions(bytes_delta, nodes_delta);
            if extra > 0 {
                set_pending_bif_extra_reductions(extra);
            }
            let mut args = dreamvm_core_heap::ProcWordVec::with_capacity_in(
                args_raw.len(),
                dreamvm_core_heap::OriginAlloc::new(),
            );
            args.extend_from_slice(args_raw);
            Err(CoreBifFailure::Yield(Box::new(YieldingBif {
                work: Box::new(YieldingTermToBinary {
                    encoder,
                    iovec,
                    nodes,
                    local_id: local_vm_id,
                }),
                args,
                roots: dreamvm_core_heap::ProcWordVec::new_in(dreamvm_core_heap::OriginAlloc::new()),
            })))
        }
    }
}

/// Decodes a fun of a known module generation as that generation's local fun, so
/// `binary_to_term(term_to_binary(F)) =:= F`, as ERTS resolves the term to the same fun entry.
struct CodeServerFuns<'a>(&'a CodeServer);

impl dreamvm_core_heap::etf_wire::LocalFunDecoder for CodeServerFuns<'_> {
    fn local_fun(
        &self,
        module: u32,
        index: u32,
        arity: u8,
        uniq: &[u8; 16],
        _old_uniq: u32,
        num_free: usize,
    ) -> Option<(u8, u64)> {
        self.0
            .local_fun_closure(module, index, arity, uniq, num_free)
    }
}

/// Whether `M:F/A` is an active export entry (loaded code's export, a BIF or
/// an activated stub), which `safe` decoding requires of an `EXPORT_EXT`
/// (`erts_active_export_entry`).
fn active_export(
    code_server: Option<&dreamvm_core_code::CodeServer>,
    atoms: &AtomTable,
    m: u32,
    f: u32,
    arity: u32,
) -> bool {
    u8::try_from(arity).is_ok_and(|arity| {
        if code_server.is_some_and(|cs| !cs.is_sandbox_trusted())
            && !sandbox_allows_mfa(code_server, atoms, m, f, arity)
        {
            return false;
        }
        let include_dev = code_server.is_some_and(|cs| cs.is_dev_reload_enabled());
        code_server.is_some_and(|cs| cs.export_entry_active(m, f, arity))
            || CoreBifRegistry::resolve_atoms_checked(atoms, m, f, arity, include_dev).is_some()
    })
}

/// Finds or makes the export entry a trusted decode of `M:F/A` needs
/// (`erts_export_get_or_make_stub`); a BIF already has one.
fn make_export_stub(
    code_server: Option<&dreamvm_core_code::CodeServer>,
    atoms: &AtomTable,
    m: u32,
    f: u32,
    arity: u32,
) {
    if let (Some(cs), Ok(arity)) = (code_server, u8::try_from(arity))
        && CoreBifRegistry::resolve_atoms_checked(atoms, m, f, arity, cs.is_dev_reload_enabled())
            .is_none()
        && sandbox_allows_mfa(Some(cs), atoms, m, f, arity)
    {
        cs.make_export_stub(m, f, arity);
    }
}

/// `erlang:binary_to_term/1,2`. A binary whose decode could cost more than
/// [`yielding_b2t::INLINE_DECODE_UNITS`] decodes in slices across the
/// caller's turns, as OTP's trapping `binary_to_term` does.
fn eval_binary_to_term_core(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    arity: u8,
    args_raw: &mut [RawWord],
) -> Result<RawWord, CoreBifFailure> {
    use crate::yielding_b2t;
    let bad_arg = || CoreBifFailure::Fast(BifErr::BadArg, RawWord::nil());
    let bin_w = args_raw.first().copied().unwrap_or(RawWord::nil());
    let (nodes, mut local_vm_id) = match env.code_server {
        Some(cs) => (std::sync::Arc::clone(&cs.nodes), cs.local_vm_identity()),
        None => (
            std::sync::Arc::new(dreamvm_core_word::NodeIdentityTable::new()),
            dreamvm_core_heap::etf_wire::VmIdentity::new(atoms, "nonode@nohost", 0),
        ),
    };
    if local_vm_id.node_atom_id == 0 {
        local_vm_id.node_atom_id = atoms.intern(&local_vm_id.node_name);
    }
    let local_seed = dreamvm_etf::core_wire::local_hash_seed(local_vm_id.creation);
    let mut opts = dreamvm_etf::core_wire::CoreBinaryToTermOpts {
        local_hash_seed: Some(local_seed),
        ..dreamvm_etf::core_wire::CoreBinaryToTermOpts::default()
    };
    if env
        .code_server
        .is_some_and(|cs| cs.sandbox_surface().forces_safe_binary_to_term())
    {
        opts.safe = true;
    }
    if arity == 2 {
        let opts_w = args_raw.get(1).copied().unwrap_or(RawWord::nil());
        let Some(items) = unpack_proper_list(env.heap, opts_w) else {
            return Err(bad_arg());
        };
        for item in items {
            let Some(a_name) = item.as_atom().and_then(|id| atoms.resolve(id)) else {
                return Err(bad_arg());
            };
            match a_name.as_str() {
                "safe" => opts.safe = true,
                "used" => opts.used = true,
                _ => return Err(bad_arg()),
            }
        }
    }
    let fail = |err: &dreamvm_etf::core_wire::CoreEtfErr| {
        CoreBifFailure::Fast(yielding_b2t::decode_failure(err), RawWord::nil())
    };
    // Preparing reads the binary in place and keeps only the bytes the decode
    // needs, never a suffix after a term longer than the decoder accepts.
    let prepared = env
        .heap
        .with_turn_read(bin_w, |read, bw| {
            use dreamvm_core_heap::binary::{BinView, read_binary, read_binary_bytes_any_offset};
            let view = read_binary(read, bw)
                .or_else(|| read_binary_bytes_any_offset(read, bw).map(BinView::Owned))?;
            Some(
                dreamvm_etf::core_wire::prepare_binary_to_term(view.as_slice(), atoms, opts)
                    .map(dreamvm_etf::core_wire::PreparedBinaryToTerm::into_owned),
            )
        })
        .flatten()
        .ok_or_else(bad_arg)?
        .map_err(|e| fail(&e))?;
    if prepared.v131().len() > yielding_b2t::INLINE_DECODE_BYTES {
        let mut args = dreamvm_core_heap::ProcWordVec::with_capacity_in(
            args_raw.len(),
            dreamvm_core_heap::OriginAlloc::new(),
        );
        args.extend_from_slice(args_raw);
        return Err(CoreBifFailure::Yield(Box::new(YieldingBif {
            work: Box::new(yielding_b2t::BinaryToTerm::new(
                prepared,
                opts.used,
                opts.safe,
                nodes,
                local_vm_id,
                env.code_server.map(|cs| cs.resources.clone()),
            )),
            args,
            roots: yielding_b2t::BinaryToTerm::roots(),
        })));
    }
    let local_funs = env.code_server.map(CodeServerFuns);
    let (decoded_res, overflow) = env
        .heap
        .with_heap_mut(|h| {
            let etf_ctx = dreamvm_core_heap::etf_wire::EtfContext {
                atoms,
                nodes: &nodes,
                local_id: &local_vm_id,
                cold_table: env.code_server.map(|cs| &cs.resources),
            };
            let active_export =
                |m: u32, f: u32, arity: u32| active_export(env.code_server, atoms, m, f, arity);
            let make_stub =
                |m: u32, f: u32, arity: u32| make_export_stub(env.code_server, atoms, m, f, arity);
            let exports = if opts.safe {
                dreamvm_core_heap::etf_wire::ExportEntries::Active(&active_export)
            } else {
                dreamvm_core_heap::etf_wire::ExportEntries::MakeStub(&make_stub)
            };
            dreamvm_etf::core_wire::decode_prepared_to_heap(
                &prepared,
                h,
                etf_ctx,
                opts.local_hash_seed,
                opts.used,
                Some(exports),
                local_funs
                    .as_ref()
                    .map(|funs| funs as &dyn dreamvm_core_heap::etf_wire::LocalFunDecoder),
            )
        })
        .ok_or_else(bad_arg)?;
    if decoded_res.is_ok() {
        let extra = u32::try_from(prepared.v131().len() >> 8).unwrap_or(u32::MAX);
        if extra > 0 {
            set_pending_bif_extra_reductions(extra);
        }
    }
    match decoded_res {
        Ok((dec, _)) => {
            let mut root = dec.root;
            if let Some(ov) = overflow {
                let base = env.saved_words.len();
                env.saved_words.extend_from_slice(args_raw);
                env.saved_words.push(root);
                gc_turn_roots(env, Some(&ov), 0);
                root = env.saved_words.pop().unwrap_or(root);
                args_raw.copy_from_slice(&env.saved_words[base..]);
                env.saved_words.truncate(base);
                if crate::interp::take_isolate_quota_refusal(env) {
                    let _ = root;
                    let base = env.saved_words.len();
                    env.saved_words.extend_from_slice(args_raw);
                    gc_turn_roots_full(env, 0, true);
                    args_raw.copy_from_slice(&env.saved_words[base..]);
                    env.saved_words.truncate(base);
                    let _ = crate::interp::take_isolate_quota_refusal(env);
                    return Err(CoreBifFailure::Fast(BifErr::SystemLimit, RawWord::nil()));
                }
            }
            Ok(root)
        }
        Err(err) => {
            if let Some(ov) = overflow {
                let base = env.saved_words.len();
                env.saved_words.extend_from_slice(args_raw);
                gc_turn_roots(env, Some(&ov), 0);
                args_raw.copy_from_slice(&env.saved_words[base..]);
                env.saved_words.truncate(base);
                let _ = crate::interp::take_isolate_quota_refusal(env);
            }
            Err(fail(&err))
        }
    }
}

fn alloc_ascii_charlist_gc(env: &mut InterpTurnEnv<'_, '_>, s: &str) -> RawWord {
    alloc_byte_list_gc(env, s.as_bytes())
}

fn alloc_byte_list_gc(env: &mut InterpTurnEnv<'_, '_>, bytes: &[u8]) -> RawWord {
    let mut list = RawWord::nil();
    for &b in bytes.iter().rev() {
        list = alloc_cons_gc(env, RawWord::small(i64::from(b)), list);
    }
    list
}

fn decode_nif_path_list(heap: &RegionOwner, w: RawWord) -> Option<String> {
    let items = unpack_proper_list(heap, w)?;
    let mut out = String::with_capacity(items.len());
    for x in items {
        let cp = x.as_small()?;
        let ch = u32::try_from(cp).ok().and_then(char::from_u32)?;
        out.push(ch);
    }
    Some(out)
}

fn nif_path_basename(path: &str) -> &str {
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
    file.strip_suffix(".so")
        .or_else(|| file.strip_suffix(".dll"))
        .or_else(|| file.strip_suffix(".dylib"))
        .unwrap_or(file)
}

fn eval_load_nif(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    is_direct_call: bool,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    if !is_direct_call {
        let msg = alloc_ascii_charlist_gc(
            env,
            "load_nif/2 must be explicitly called from the NIF module. It cannot be called through apply/3.",
        );
        let bad_lib = RawWord::atom(atoms.intern("bad_lib"));
        let inner = alloc_tuple_gc(env, &[bad_lib, msg]);
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), inner]));
    }
    let path_w = env.regs[0];
    let Some(path_str) = decode_nif_path_list(env.heap, path_w) else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let basename = nif_path_basename(&path_str);
    if basename == "prim_tty" {
        let reload = RawWord::atom(atoms.intern("reload"));
        let ptty = RawWord::atom(atoms.intern("prim_tty"));
        let inner = alloc_tuple_gc(env, &[reload, ptty]);
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), inner]));
    }
    // A library belongs to one module instance. While `on_load` runs, the
    // pending instance is the target and the current (or else old) instance is
    // its predecessor (`erl_nif.c` `erts_load_nif`).
    let name_atom = env.module.name_atom;
    let this_module: &CodeModule = match env.code_server.and_then(|cs| cs.get_pending(name_atom)) {
        Some(pending) if !env.module.is_on_load_pending() => pending,
        _ => env.module,
    };
    if this_module.has_nif_loaded() {
        let msg = alloc_ascii_charlist_gc(
            env,
            "NIF library already loaded (reload disallowed since OTP 20).",
        );
        let reload = RawWord::atom(atoms.intern("reload"));
        let inner = alloc_tuple_gc(env, &[reload, msg]);
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), inner]));
    }
    let predecessor_has_nif = env.code_server.is_some_and(|cs| {
        let predecessor = if this_module.is_on_load_pending() {
            cs.get_active(name_atom).or_else(|| cs.get_old(name_atom))
        } else {
            cs.get_old(name_atom)
        };
        predecessor.is_some_and(|module| module.has_nif_loaded())
    });
    let cur_mod_name = atoms.resolve(name_atom);
    if let Some(cs) = env.code_server
        && cs.is_dynamic_nif_denied()
    {
        cs.note_nif_load_rejected(cur_mod_name.as_deref().unwrap_or("<unknown>"), &path_str);
        let denied = RawWord::atom(atoms.intern("capability_denied"));
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), denied]));
    }
    if let (Some(cs), Some(mname)) = (env.code_server, cur_mod_name.as_deref()) {
        let load_info = env.regs[1];
        if cs.is_dev_reload_enabled()
            && let Some(dev_res) = cs.run_dev_nif_loader(
                mname,
                &path_str,
                env.self_pid,
                env.heap,
                load_info,
                predecessor_has_nif,
            )
        {
            return match dev_res {
                Ok(()) => {
                    this_module.mark_nif_loaded();
                    Ok(RawWord::atom(dreamvm_core_word::ATOM_OK))
                }
                Err(err_tuple) => Ok(err_tuple),
            };
        }
        if let Some(hook_res) = cs.run_nif_on_load(
            mname,
            env.self_pid,
            env.heap,
            load_info,
            predecessor_has_nif,
        ) {
            return match hook_res {
                Ok(()) => {
                    this_module.mark_nif_loaded();
                    Ok(RawWord::atom(dreamvm_core_word::ATOM_OK))
                }
                Err(err_tuple) => Ok(err_tuple),
            };
        }
    }
    let intercepted = matches!(
        basename,
        "crypto"
            | "zstd"
            | "zlib"
            | "asn1rt_nif"
            | "bcrypt_nif"
            | "argon2_nif"
            | "liblazy_html"
            | "jiffy"
            | "os_mon"
            | "net"
            | "prim_socket"
            | "erl_tracer"
    ) || cur_mod_name.as_deref().is_some_and(|name| {
        let dev_reload = env.code_server.is_some_and(|cs| cs.is_dev_reload_enabled());
        CoreBifRegistry::has_module_nifs(name, dev_reload)
    });
    if intercepted {
        // The atoms a static NIF library creates as it loads are already in the boot atom
        // table, at OTP's indices.
        let interception =
            dreamvm_core_code::nif_interception::by_basename(basename).or_else(|| {
                cur_mod_name
                    .as_deref()
                    .and_then(dreamvm_core_code::nif_interception::by_module)
            });
        if let (Some(interception), Some(cs)) = (interception, env.code_server) {
            cs.observe_nif_interception(interception);
        }
        this_module.mark_nif_loaded();
        return Ok(RawWord::atom(dreamvm_core_word::ATOM_OK));
    }
    let detail = alloc_ascii_charlist_gc(env, "Failed to load NIF library: file not found");
    let load_failed = RawWord::atom(atoms.intern("load_failed"));
    let inner = alloc_tuple_gc(env, &[load_failed, detail]);
    Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), inner]))
}

#[inline]
pub(crate) fn host_io_error_to_posix_atom(err: &std::io::Error) -> &'static str {
    #[cfg(unix)]
    if let Some(raw) = err.raw_os_error() {
        use rustix::io::Errno;
        match Errno::from_raw_os_error(raw) {
            Errno::PERM => return "eperm",
            Errno::NOENT => return "enoent",
            Errno::INTR => return "eintr",
            Errno::IO => return "eio",
            Errno::NXIO => return "enxio",
            Errno::BADF => return "ebadf",
            Errno::AGAIN => return "eagain",
            Errno::ACCESS => return "eacces",
            Errno::FAULT => return "efault",
            Errno::INVAL => return "einval",
            Errno::NOTTY => return "enotty",
            Errno::PIPE => return "epipe",
            Errno::NOSPC => return "enospc",
            Errno::FBIG => return "efbig",
            Errno::ROFS => return "erofs",
            Errno::NODEV => return "enodev",
            _ => {}
        }
    }
    match err.kind() {
        std::io::ErrorKind::BrokenPipe => "epipe",
        std::io::ErrorKind::PermissionDenied => "eacces",
        std::io::ErrorKind::NotFound => "enoent",
        std::io::ErrorKind::InvalidInput => "einval",
        std::io::ErrorKind::Interrupted => "eintr",
        std::io::ErrorKind::WouldBlock => "eagain",
        _ => "eio",
    }
}

fn is_preloaded_module_name(name: &str) -> bool {
    dreamvm_core_code::OTP_PRELOADED_MODULES.contains(&name)
}

/// Whether `module:function/arity` is an `erlang` export that the runtime
/// evaluates natively when `erlang.beam` is not loaded (such as standalone
/// SDK VMs), while `erlang:is_builtin/3` remains `false` (OTP `erlang.erl`).
#[must_use]
pub fn is_standalone_erlang_export(module: &str, function: &str, arity: usize) -> bool {
    module == "erlang" && function == "is_alive" && arity == 0
}

/// Whether `m:f/arity` is a BIF rather than a function with Erlang code.
pub(crate) fn is_bif_export(atoms: &AtomTable, m: u32, f: u32, arity: u8) -> bool {
    let (Some(m_str), Some(f_str)) = (atoms.resolve(m), atoms.resolve(f)) else {
        return false;
    };
    CoreBifRegistry::resolve_by_names(&m_str, &f_str, arity).is_some()
        || (m_str == "erlang" && is_erlang_runtime_builtin_export(&f_str, arity))
}

/// The `erlang` functions the runtime answers itself, as `(name, lowest arity, highest arity)`.
/// `function_exported/3` and the preloaded `erlang` module's `exports` and `functions` share
/// this one list, so the two cannot disagree.
const ERLANG_RUNTIME_EXPORTS: &[(&str, u8, u8)] = &[
    ("apply", 2, 3),
    ("error", 1, 3),
    ("nif_error", 1, 2),
    ("raise", 3, 3),
    ("throw", 1, 1),
    ("exit", 1, 3),
    ("exit_signal", 2, 3),
    ("put", 2, 2),
    ("get", 0, 1),
    ("get_keys", 0, 1),
    ("erase", 0, 1),
    ("garbage_collect", 0, 1),
    ("load_nif", 2, 2),
    ("system_info", 1, 1),
    ("statistics", 1, 1),
    ("memory", 0, 1),
    ("fun_info", 1, 2),
    ("fun_to_list", 1, 1),
    ("fun_info_mfa", 1, 1),
    ("dt_spread_tag", 1, 1),
    ("dt_restore_tag", 1, 1),
    ("dt_put_tag", 1, 1),
    ("dt_prepend_vm_tag_data", 1, 1),
    ("dt_append_vm_tag_data", 1, 1),
    ("dt_get_tag", 0, 0),
    ("dt_get_tag_data", 0, 0),
    ("bump_reductions", 1, 1),
    ("loaded", 0, 0),
    ("pre_loaded", 0, 0),
    ("module_loaded", 1, 1),
    ("function_exported", 3, 3),
    ("get_module_info", 1, 2),
    ("self", 0, 0),
    ("node", 0, 1),
    ("nodes", 0, 2),
    ("spawn", 1, 1),
    ("spawn", 3, 3),
    ("spawn_link", 1, 1),
    ("spawn_link", 3, 3),
    ("spawn_monitor", 1, 1),
    ("spawn_monitor", 3, 3),
    ("spawn_opt", 2, 2),
    ("spawn_opt", 4, 4),
    ("link", 1, 2),
    ("unlink", 1, 1),
    ("resume_process", 1, 1),
    ("trace_delivered", 1, 1),
    ("system_profile", 0, 0),
    ("system_profile", 2, 2),
    ("monitor", 2, 3),
    ("demonitor", 1, 2),
    ("alias", 0, 1),
    ("unalias", 1, 1),
    ("register", 2, 2),
    ("unregister", 1, 1),
    ("whereis", 1, 1),
    ("registered", 0, 0),
    ("processes", 0, 0),
    ("is_process_alive", 1, 1),
    ("process_info", 1, 2),
    ("process_flag", 2, 3),
    ("group_leader", 0, 0),
    ("group_leader", 2, 2),
    ("send", 2, 3),
    ("send_after", 3, 4),
    ("start_timer", 3, 4),
    ("cancel_timer", 1, 2),
    ("read_timer", 1, 2),
    ("make_ref", 0, 0),
    ("yield", 0, 0),
    ("hibernate", 3, 3),
    ("halt", 0, 2),
    ("is_integer", 1, 1),
    ("is_integer", 3, 3),
    ("is_float", 1, 1),
    ("is_number", 1, 1),
    ("is_atom", 1, 1),
    ("is_boolean", 1, 1),
    ("is_binary", 1, 1),
    ("is_bitstring", 1, 1),
    ("is_list", 1, 1),
    ("is_tuple", 1, 1),
    ("is_map", 1, 1),
    ("is_pid", 1, 1),
    ("is_port", 1, 1),
    ("is_reference", 1, 1),
    ("is_function", 1, 2),
    ("is_record", 1, 3),
    ("abs", 1, 1),
    ("trunc", 1, 1),
    ("round", 1, 1),
    ("floor", 1, 1),
    ("ceil", 1, 1),
    ("float", 1, 1),
    ("hd", 1, 1),
    ("tl", 1, 1),
    ("length", 1, 1),
    ("size", 1, 1),
    ("tuple_size", 1, 1),
    ("byte_size", 1, 1),
    ("bit_size", 1, 1),
    ("map_size", 1, 1),
    ("map_get", 2, 2),
    ("is_map_key", 2, 2),
    ("element", 2, 2),
    ("setelement", 3, 3),
    ("make_tuple", 2, 3),
    ("append_element", 2, 2),
    ("insert_element", 3, 3),
    ("delete_element", 2, 2),
    ("tuple_to_list", 1, 1),
    ("list_to_tuple", 1, 1),
    ("max", 2, 2),
    ("min", 2, 2),
    ("not", 1, 1),
    ("and", 2, 2),
    ("or", 2, 2),
    ("xor", 2, 2),
    ("+", 1, 2),
    ("-", 1, 2),
    ("*", 2, 2),
    ("/", 2, 2),
    ("div", 2, 2),
    ("rem", 2, 2),
    ("band", 2, 2),
    ("bor", 2, 2),
    ("bxor", 2, 2),
    ("bsl", 2, 2),
    ("bsr", 2, 2),
    ("bnot", 1, 1),
    ("==", 2, 2),
    ("/=", 2, 2),
    ("=:=", 2, 2),
    ("=/=", 2, 2),
    ("<", 2, 2),
    ("=<", 2, 2),
    (">", 2, 2),
    (">=", 2, 2),
    ("++", 2, 2),
    ("!", 2, 2),
    ("term_to_binary", 1, 2),
    ("display", 1, 1),
    ("external_size", 1, 2),
    ("term_to_iovec", 1, 2),
    ("binary_to_term", 1, 2),
    ("binary_to_atom", 1, 1),
    ("binary_to_existing_atom", 1, 1),
    ("pid_to_list", 1, 1),
    ("port_to_list", 1, 1),
    ("ref_to_list", 1, 1),
];

fn is_erlang_runtime_builtin_export(fname: &str, arity: u8) -> bool {
    ERLANG_RUNTIME_EXPORTS
        .iter()
        .any(|&(name, lo, hi)| name == fname && (lo..=hi).contains(&arity))
}

fn is_pure_native_bif_module(cs: Option<&CodeServer>, m_atom: u32, m_name: &str) -> bool {
    let include_dev = cs.is_some_and(|c| c.is_dev_reload_enabled());
    !cs.is_some_and(|c| c.get_active(m_atom).is_some() || c.may_have_code(m_atom))
        && !CoreBifRegistry::public_exports_for_module_checked(m_name, include_dev).is_empty()
}

fn eval_module_loaded(env: &InterpTurnEnv<'_, '_>, mod_w: RawWord) -> Result<RawWord, u32> {
    let Some(m_atom) = mod_w.as_atom() else {
        return Err(ATOM_BADARG);
    };
    if let Some(cs) = env.code_server
        && !cs.is_sandbox_trusted()
        && let Some(atoms) = env.atoms
        && !cs.is_module_allowed_for_introspection(atoms, m_atom)
    {
        return Ok(bool_word(false));
    }
    let loaded = m_atom == env.module.name_atom
        || env
            .code_server
            .is_some_and(|cs| cs.get_active(m_atom).is_some())
        || env.atoms.and_then(|a| a.resolve(m_atom)).is_some_and(|s| {
            is_preloaded_module_name(&s) || is_pure_native_bif_module(env.code_server, m_atom, &s)
        });
    Ok(bool_word(loaded))
}

fn eval_function_exported(
    env: &InterpTurnEnv<'_, '_>,
    mod_w: RawWord,
    fun_w: RawWord,
    arity_w: RawWord,
) -> Result<RawWord, u32> {
    let (Some(m_atom), Some(f_atom), Some(ar_i)) =
        (mod_w.as_atom(), fun_w.as_atom(), arity_w.as_small())
    else {
        return Err(ATOM_BADARG);
    };
    if !(0..=255).contains(&ar_i) {
        return Ok(bool_word(false));
    }
    let ar = ar_i as u8;
    let Some(atoms) = env.atoms else {
        return Ok(bool_word(false));
    };
    let Some(m_str) = atoms.resolve(m_atom) else {
        return Ok(bool_word(false));
    };
    let Some(f_str) = atoms.resolve(f_atom) else {
        return Ok(bool_word(false));
    };
    let include_dev = env.code_server.is_some_and(|cs| cs.is_dev_reload_enabled());
    if let Some(cs) = env.code_server
        && !cs.is_sandbox_trusted()
    {
        if !cs.is_module_allowed_for_introspection(atoms, m_atom) {
            return Ok(bool_word(false));
        }
        if (dreamvm_core_bif::required_surface_for_mfa(&m_str, &f_str, ar) as u8)
            > (cs.sandbox_surface() as u8)
        {
            return Ok(bool_word(false));
        }
        if let Some(slot) =
            CoreBifRegistry::resolve_by_names_checked(&m_str, &f_str, ar, include_dev)
            && (!cs.is_bif_slot_allowed(slot) || !slot_reentrant_allowed(cs, slot, include_dev))
        {
            return Ok(bool_word(false));
        }
        if let Some(slot) =
            CoreBifRegistry::resolve_nif_stub_by_names_checked(&m_str, &f_str, ar, include_dev)
            && (!cs.is_bif_slot_allowed(slot) || !slot_reentrant_allowed(cs, slot, include_dev))
        {
            return Ok(bool_word(false));
        }
    }
    let yes = CoreBifRegistry::resolve_by_names_checked(&m_str, &f_str, ar, include_dev).is_some()
        || (m_str == "erlang" && is_erlang_runtime_builtin_export(&f_str, ar))
        || is_standalone_erlang_export(&m_str, &f_str, usize::from(ar))
        || (m_atom == env.module.name_atom && env.module.find_export(f_atom, ar).is_some())
        || env
            .code_server
            .is_some_and(|cs| cs.resolve_export(m_atom, f_atom, ar).is_some());
    Ok(bool_word(yes))
}

fn eval_erlang_loaded(env: &mut InterpTurnEnv<'_, '_>) -> RawWord {
    let Some(atoms) = env.atoms else {
        return RawWord::nil();
    };
    let mut mod_atoms: Vec<u32> = env
        .code_server
        .map_or_else(|| vec![env.module.name_atom], |cs| cs.modules_with_code());
    for &pre in dreamvm_core_code::OTP_PRELOADED_MODULES {
        let a = atoms.intern(pre);
        if !mod_atoms.contains(&a) {
            mod_atoms.push(a);
        }
    }
    if let Some(cs) = env.code_server
        && !cs.is_sandbox_trusted()
    {
        mod_atoms.retain(|&ma| cs.is_module_allowed_for_introspection(atoms, ma));
    }
    let mut list = RawWord::nil();
    for ma in mod_atoms.into_iter().rev() {
        list = alloc_cons_gc(env, RawWord::atom(ma), list);
    }
    list
}

fn alloc_bytes_bin_gc(env: &mut InterpTurnEnv<'_, '_>, bytes: &[u8]) -> RawWord {
    let Some((mut bw, ov)) = env
        .heap
        .with_heap_mut(|h| dreamvm_core_heap::binary::alloc_binary_raw(h, bytes))
    else {
        return RawWord::nil();
    };
    if let Some(ov_ref) = ov {
        env.saved_words.push(bw);
        gc_turn_roots(env, Some(&ov_ref), 0);
        bw = env.saved_words.pop().unwrap_or(bw);
    }
    bw
}

fn eval_get_module_info(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    mod_atom_bif: u32,
    fun_atom_bif: u32,
    arity: u8,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let r0 = env.regs[0];
    let r1 = env.regs[1];
    let badarg_args: &[RawWord] = if arity == 1 { &[r0] } else { &[r0, r1] };
    let Some(atoms) = env.atoms else {
        return Err(raise_bif_error_with_frame(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            mod_atom_bif,
            fun_atom_bif,
            badarg_args,
            Some("erl_erts_errors"),
        ));
    };
    let Some(target_m_atom) = r0.as_atom() else {
        return Err(raise_bif_error_with_frame(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            mod_atom_bif,
            fun_atom_bif,
            badarg_args,
            Some("erl_erts_errors"),
        ));
    };
    let Some(target_m_str) = atoms.resolve(target_m_atom) else {
        return Err(raise_bif_error_with_frame(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            mod_atom_bif,
            fun_atom_bif,
            badarg_args,
            Some("erl_erts_errors"),
        ));
    };
    if let Some(cs) = env.code_server
        && !cs.is_sandbox_trusted()
        && !cs.is_module_allowed_for_info(atoms, env.module.name_atom, target_m_atom)
    {
        return Err(raise_bif_error_with_frame(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            mod_atom_bif,
            fun_atom_bif,
            badarg_args,
            Some("erl_erts_errors"),
        ));
    }
    let is_preloaded = is_preloaded_module_name(&target_m_str)
        || is_pure_native_bif_module(env.code_server, target_m_atom, &target_m_str);
    let loaded_mod_opt = if target_m_atom == env.module.name_atom {
        Some((
            env.module.md5,
            env.module.attributes_lit,
            env.module.compile_info_lit,
            env.module
                .exports_table
                .iter()
                .map(|e| (e.fun_atom, e.arity))
                .collect::<Vec<_>>(),
            env.module
                .functions
                .iter()
                .map(|f| (f.fun_atom, u32::from(f.arity)))
                .collect::<Vec<_>>(),
        ))
    } else {
        env.code_server
            .and_then(|cs| cs.get_active(target_m_atom))
            .map(|m| {
                (
                    m.md5,
                    m.attributes_lit,
                    m.compile_info_lit,
                    m.exports_table
                        .iter()
                        .map(|e| (e.fun_atom, e.arity))
                        .collect::<Vec<_>>(),
                    m.functions
                        .iter()
                        .map(|f| (f.fun_atom, u32::from(f.arity)))
                        .collect::<Vec<_>>(),
                )
            })
    };

    if loaded_mod_opt.is_none() && !is_preloaded {
        return Err(raise_bif_error_with_frame(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            mod_atom_bif,
            fun_atom_bif,
            badarg_args,
            Some("erl_erts_errors"),
        ));
    }

    let keys: Vec<(u32, String)> = if arity == 1 {
        ["module", "exports", "attributes", "compile", "md5"]
            .into_iter()
            .map(|k| (atoms.intern(k), k.to_owned()))
            .collect()
    } else {
        let Some(ka) = r1.as_atom() else {
            return Err(raise_bif_error_with_frame(
                env,
                pc,
                reds,
                RawWord::atom(ATOM_BADARG),
                mod_atom_bif,
                fun_atom_bif,
                badarg_args,
                Some("erl_erts_errors"),
            ));
        };
        let Some(ks) = atoms.resolve(ka) else {
            return Err(raise_bif_error_with_frame(
                env,
                pc,
                reds,
                RawWord::atom(ATOM_BADARG),
                mod_atom_bif,
                fun_atom_bif,
                badarg_args,
                Some("erl_erts_errors"),
            ));
        };
        if !matches!(
            ks.as_str(),
            "module"
                | "exports"
                | "attributes"
                | "compile"
                | "md5"
                | "functions"
                | "nifs"
                | "native"
                | "native_addresses"
        ) {
            return Err(raise_bif_error_with_frame(
                env,
                pc,
                reds,
                RawWord::atom(ATOM_BADARG),
                mod_atom_bif,
                fun_atom_bif,
                badarg_args,
                Some("erl_erts_errors"),
            ));
        }
        vec![(ka, ks)]
    };

    let build_fa_list = |env: &mut InterpTurnEnv<'_, '_>,
                         saved_prefix: &[RawWord],
                         items: &[(u32, u32)]|
     -> (RawWord, Vec<RawWord>) {
        let base = env.saved_words.len();
        env.saved_words.extend_from_slice(saved_prefix);
        let mut list = RawWord::nil();
        for &(fa, ar) in items.iter().rev() {
            env.saved_words.push(list);
            let tup = alloc_tuple_gc(env, &[RawWord::atom(fa), RawWord::small(i64::from(ar))]);
            let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
            env.saved_words.push(tail);
            env.saved_words.push(tup);
            let t2 = env.saved_words.pop().unwrap_or(tup);
            let tl2 = env.saved_words.pop().unwrap_or(tail);
            list = alloc_cons_gc(env, t2, tl2);
        }
        let restored = env.saved_words[base..].to_vec();
        env.saved_words.truncate(base);
        (list, restored)
    };

    let preloaded_exports: Vec<(u32, u32)> = if loaded_mod_opt.is_none() {
        let include_dev = env.code_server.is_some_and(|cs| cs.is_dev_reload_enabled());
        let mut v: Vec<(u32, u32)> =
            CoreBifRegistry::public_exports_for_module_checked(&target_m_str, include_dev)
                .into_iter()
                .map(|(fn_name, ar)| (atoms.intern(fn_name), u32::from(ar)))
                .collect();
        if target_m_str == "erlang" {
            for &(fn_name, lo, hi) in ERLANG_RUNTIME_EXPORTS {
                for ar in lo..=hi {
                    let pair = (atoms.intern(fn_name), u32::from(ar));
                    if !v.contains(&pair) {
                        v.push(pair);
                    }
                }
            }
        }
        v
    } else {
        Vec::new()
    };

    let mut built_pairs: Vec<RawWord> = Vec::with_capacity(keys.len());
    for (ka, ks) in &keys {
        let val = match ks.as_str() {
            "module" => RawWord::atom(target_m_atom),
            "native" => bool_word(false),
            // No module has native code, so `native_addresses` is `[]` as in OTP.
            "nifs" | "native_addresses" => RawWord::nil(),
            "attributes" => {
                if is_preloaded {
                    RawWord::nil()
                } else {
                    loaded_mod_opt.as_ref().map_or(RawWord::nil(), |m| m.1)
                }
            }
            "compile" => {
                if is_preloaded {
                    RawWord::nil()
                } else {
                    loaded_mod_opt.as_ref().map_or(RawWord::nil(), |m| m.2)
                }
            }
            "md5" => {
                let md5 = loaded_mod_opt.as_ref().map_or([0u8; 16], |m| m.0);
                let base = env.saved_words.len();
                env.saved_words.extend_from_slice(&built_pairs);
                let bw = alloc_bytes_bin_gc(env, &md5);
                built_pairs.copy_from_slice(&env.saved_words[base..]);
                env.saved_words.truncate(base);
                bw
            }
            "exports" => {
                let items = loaded_mod_opt
                    .as_ref()
                    .map_or(preloaded_exports.as_slice(), |m| m.3.as_slice());
                let (lw, restored) = build_fa_list(env, &built_pairs, items);
                built_pairs = restored;
                lw
            }
            "functions" => {
                let items = loaded_mod_opt
                    .as_ref()
                    .map_or(preloaded_exports.as_slice(), |m| m.4.as_slice());
                let (lw, restored) = build_fa_list(env, &built_pairs, items);
                built_pairs = restored;
                lw
            }
            _ => RawWord::nil(),
        };
        if arity == 2 {
            return Ok(val);
        }
        let base = env.saved_words.len();
        env.saved_words.extend_from_slice(&built_pairs);
        let pair = alloc_tuple_gc(env, &[RawWord::atom(*ka), val]);
        built_pairs.copy_from_slice(&env.saved_words[base..]);
        env.saved_words.truncate(base);
        built_pairs.push(pair);
    }

    let base = env.saved_words.len();
    env.saved_words.extend_from_slice(&built_pairs);
    let mut out = RawWord::nil();
    for i in (0..built_pairs.len()).rev() {
        env.saved_words.push(out);
        let p = env.saved_words[base + i];
        let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
        out = alloc_cons_gc(env, p, tail);
    }
    env.saved_words.truncate(base);
    Ok(out)
}

pub(crate) fn materialize_cpu_shape(
    env: &mut InterpTurnEnv<'_, '_>,
    shape: &dreamvm_core_code::cpu_topology::CpuTermShape,
) -> RawWord {
    use dreamvm_core_code::cpu_topology::CpuTermShape;
    let Some(atoms) = env.atoms else {
        return RawWord::atom(ATOM_UNDEFINED);
    };
    match shape {
        CpuTermShape::Undefined => RawWord::atom(ATOM_UNDEFINED),
        CpuTermShape::Logical(id) => {
            let tag = RawWord::atom(atoms.intern("logical"));
            alloc_tuple_gc(env, &[tag, RawWord::small(i64::from(*id))])
        }
        CpuTermShape::Tagged(tag_str, child) => {
            let tag = RawWord::atom(atoms.intern(tag_str));
            let c_word = materialize_cpu_shape(env, child);
            alloc_tuple_gc(env, &[tag, c_word])
        }
        CpuTermShape::List(items) => {
            let mut list = RawWord::nil();
            for item in items.iter().rev() {
                env.saved_words.push(list);
                let head = materialize_cpu_shape(env, item);
                let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
                list = alloc_cons_gc(env, head, tail);
            }
            list
        }
    }
}

pub(crate) fn materialize_internal_cpu_topology(
    env: &mut InterpTurnEnv<'_, '_>,
    topo: &dreamvm_core_code::cpu_topology::CpuTopology,
) -> RawWord {
    let Some(atoms) = env.atoms else {
        return RawWord::atom(ATOM_UNDEFINED);
    };
    if topo.coords().is_empty() {
        return RawWord::atom(ATOM_UNDEFINED);
    }
    let cpu_atom = RawWord::atom(atoms.intern("cpu"));
    let mut list = RawWord::nil();
    for coord in topo.coords().iter().rev() {
        env.saved_words.push(list);
        let tup = alloc_tuple_gc(
            env,
            &[
                cpu_atom,
                RawWord::small(i64::from(coord.node)),
                RawWord::small(i64::from(coord.processor)),
                RawWord::small(i64::from(coord.processor_node)),
                RawWord::small(i64::from(coord.core)),
                RawWord::small(i64::from(coord.thread)),
                RawWord::small(i64::from(coord.logical)),
            ],
        );
        let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, tup, tail);
    }
    list
}

fn eval_system_info(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&KernelTurnCtx<'_>>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let narrow_sys_info = env
        .code_server
        .is_some_and(|cs| cs.sandbox_surface().narrows_system_info());
    let arg0 = env.regs[0];
    if narrow_sys_info {
        if tuple_arity_of(env.heap, arg0) == Some(2) {
            let tup_pair = env
                .heap
                .with_turn_read(arg0, |read, bw| {
                    Some((
                        read.tuple_element_1based(bw, 1)?.raw(),
                        read.tuple_element_1based(bw, 2)?.raw(),
                    ))
                })
                .flatten();
            if let Some((k0, k1)) = tup_pair
                && let (Some(s0), Some(s1)) = (
                    k0.as_atom().and_then(|a| atoms.resolve(a)),
                    k1.as_atom().and_then(|a| atoms.resolve(a)),
                )
                && matches!(
                    (s0.as_str(), s1.as_str()),
                    ("wordsize", "internal" | "external")
                )
            {
                return Ok(RawWord::small(8));
            }
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        }
        let Some(key_str) = arg0.as_atom().and_then(|a| atoms.resolve(a)) else {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        };
        return match key_str.as_str() {
            "wordsize" => Ok(RawWord::small(8)),
            "endian" => Ok(RawWord::atom(atoms.intern("little"))),
            "otp_release" => Ok(alloc_ascii_charlist_gc(env, "29")),
            "version" => Ok(alloc_ascii_charlist_gc(env, "17.1.1")),
            _ => Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            )),
        };
    }
    if tuple_arity_of(env.heap, arg0) == Some(2) {
        let tup_pair = env
            .heap
            .with_turn_read(arg0, |read, bw| {
                Some((
                    read.tuple_element_1based(bw, 1)?.raw(),
                    read.tuple_element_1based(bw, 2)?.raw(),
                ))
            })
            .flatten();
        if let Some((k0, k1)) = tup_pair
            && matches!(
                k0.as_atom().and_then(|a| atoms.resolve(a)).as_deref(),
                Some("allocator_sizes" | "allocator")
            )
        {
            return match allocator_info_gc(env, atoms, k1) {
                Some(val) => Ok(val),
                None => Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )),
            };
        }
        if let Some((k0, k1)) = tup_pair
            && let (Some(s0), Some(s1)) = (
                k0.as_atom().and_then(|a| atoms.resolve(a)),
                k1.as_atom().and_then(|a| atoms.resolve(a)),
            )
        {
            match (s0.as_str(), s1.as_str()) {
                ("wordsize", "internal" | "external") => return Ok(RawWord::small(8)),
                ("cpu_topology" | "internal_cpu_topology", "defined" | "detected" | "used") => {
                    let selected = match s1.as_str() {
                        "defined" => defined_cpu_topology(env),
                        "detected" => {
                            dreamvm_core_code::cpu_topology::detected_cpu_topology().cloned()
                        }
                        _ => used_cpu_topology(env),
                    };
                    return Ok(match selected {
                        None => RawWord::atom(ATOM_UNDEFINED),
                        Some(topo) if s0.as_str() == "internal_cpu_topology" => {
                            materialize_internal_cpu_topology(env, &topo)
                        }
                        Some(topo) => materialize_cpu_shape(env, &topo.to_term_shape()),
                    });
                }
                ("memory_checker", "test_leak") => {
                    return Ok(RawWord::atom(dreamvm_core_word::ATOM_OK));
                }
                ("memory_checker", "test_overflow") => return Ok(RawWord::small(0)),
                _ => {}
            }
        }
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    }
    let Some(key_str) = arg0.as_atom().and_then(|a| atoms.resolve(a)) else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let val = match key_str.as_str() {
        "context_reductions" => RawWord::small(i64::from(kctx.map_or(
            dreamvm_core_actor::CONTEXT_REDS,
            |k| {
                k.dir
                    .context_reductions
                    .load(core::sync::atomic::Ordering::Relaxed)
            },
        ))),
        "wordsize" => RawWord::small(8),
        "otp_release" => alloc_ascii_charlist_gc(env, "29"),
        "version" => alloc_ascii_charlist_gc(env, "17.1.1"),
        // The scheduler fields use the counts `schedulers`, `schedulers_online`
        // and the dirty scheduler keys report (`erts_system_version`, erl_bif_info.c).
        "system_version" => {
            let [total, online, dirty_cpu, dirty_cpu_online, dirty_io] =
                kctx.map_or([2, 2, 2, 2, 10], |k| {
                    [
                        k.dir.num_schedulers(),
                        k.dir.online_schedulers(),
                        k.dir.dirty_cpu_schedulers(),
                        k.dir.dirty_cpu_schedulers_online(),
                        k.dir.dirty_io_schedulers(),
                    ]
                });
            let text = format!(
                "Erlang/OTP 29 [erts-17.1.1] [64-bit] [smp:{total}:{online}] \
                 [ds:{dirty_cpu}:{dirty_cpu_online}:{dirty_io}]\n"
            );
            alloc_ascii_charlist_gc(env, &text)
        }
        "machine" => alloc_ascii_charlist_gc(env, "BEAM"),
        "nif_version" => alloc_ascii_charlist_gc(env, "2.18"),
        "driver_version" => alloc_ascii_charlist_gc(env, "3.3"),
        "system_architecture" => alloc_ascii_charlist_gc(env, &system_architecture()),
        "compat_rel" => RawWord::small(29),
        "emu_flavor" => RawWord::atom(atoms.intern(
            if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
                "jit"
            } else {
                "emu"
            },
        )),
        "emu_type" | "build_type" => RawWord::atom(atoms.intern(if cfg!(debug_assertions) {
            "debug"
        } else {
            "opt"
        })),
        "endian" => RawWord::atom(atoms.intern("little")),
        "os_type" => {
            let u = RawWord::atom(atoms.intern("unix"));
            let l = RawWord::atom(atoms.intern("linux"));
            alloc_tuple_gc(env, &[u, l])
        }
        "os_version" => alloc_tuple_gc(
            env,
            &[RawWord::small(6), RawWord::small(0), RawWord::small(0)],
        ),
        "c_compiler_used" => {
            let gnuc = RawWord::atom(atoms.intern("gnuc"));
            let ver = alloc_tuple_gc(
                env,
                &[RawWord::small(13), RawWord::small(0), RawWord::small(0)],
            );
            alloc_tuple_gc(env, &[gnuc, ver])
        }
        "schedulers" | "schedulers_total" | "run_queues" => {
            RawWord::small(kctx.map_or(2, |k| k.dir.num_schedulers() as i64))
        }
        "schedulers_online" | "schedulers_active" => {
            RawWord::small(kctx.map_or(2, |k| k.dir.online_schedulers() as i64))
        }
        "logical_processors" | "logical_processors_available" | "logical_processors_online" => {
            RawWord::small(std::thread::available_parallelism().map_or(2, |n| n.get() as i64))
        }
        // One dirty CPU scheduler per scheduler by default (`+SDcpu` / `DREAMVM_DIRTY_CPU_SCHEDULERS` / `[vm] dirty_cpu_schedulers`).
        "dirty_cpu_schedulers" => {
            RawWord::small(kctx.map_or(2, |k| k.dir.dirty_cpu_schedulers() as i64))
        }
        "dirty_cpu_schedulers_online" => {
            RawWord::small(kctx.map_or(2, |k| k.dir.dirty_cpu_schedulers_online() as i64))
        }
        "dirty_io_schedulers" => {
            RawWord::small(kctx.map_or(10, |k| k.dir.dirty_io_schedulers() as i64))
        }
        // The scheduler running the caller (`esdp->no`, erl_bif_info.c).
        "scheduler_id" => RawWord::small(
            kctx.and_then(|k| k.dir.running_scheduler(env.self_pid))
                .or_else(|| env.self_pid.as_pid().map(|(sched, _, _)| sched))
                .map_or(1, |sched| i64::from(sched) + 1),
        ),
        "thread_pool_size" => RawWord::small(kctx.map_or(1, |k| k.dir.async_threads() as i64)),
        "creation" => RawWord::small(
            env.code_server
                .map_or(0, |cs| i64::from(cs.local_vm_identity().creation)),
        ),
        "port_count" => RawWord::small(
            kctx.and_then(|k| k.dir.subsystems())
                .map_or(0, |s| s.live_ports().len() as i64),
        ),
        "ethread_used_tse" => RawWord::small(0),
        "port_limit" => RawWord::small(
            kctx.and_then(|k| k.dir.configured_port_limit())
                .unwrap_or_else(default_port_limit) as i64,
        ),
        "ets_limit" => RawWord::small(kctx.map_or(65_536, |k| k.dir.ets_limit()) as i64),
        "ets_count" => RawWord::small(env.code_server.map_or(0, |cs| cs.ets.table_count() as i64)),
        "process_count" => RawWord::small(kctx.map_or(1, |k| k.dir.process_count().max(1) as i64)),
        "process_limit" => RawWord::small(i64::from(
            kctx.map_or(dreamvm_core_actor::ProcessLimit::DEFAULT.reported(), |k| {
                k.dir.process_limit().reported()
            }),
        )),
        "atom_limit" => RawWord::small(i64::from(atoms.limit().reported())),
        "outstanding_system_requests_limit" => {
            let set = env.code_server.map_or(0, |cs| {
                cs.outstanding_system_requests_limit
                    .load(core::sync::atomic::Ordering::Acquire)
            });
            let schedulers = kctx.map_or(1, |k| k.dir.num_schedulers());
            RawWord::small(if set == 0 { 2 * schedulers } else { set } as i64)
        }
        "atom_count" => RawWord::small(atoms.count() as i64),
        "dist_buf_busy_limit" => RawWord::small(kctx.map_or(
            dreamvm_core_actor::kernel::DEFAULT_DIST_BUF_BUSY_LIMIT,
            |k| k.dir.dist_buf_busy_limit(),
        ) as i64),
        "backtrace_depth" => RawWord::small(env.code_server.map_or(8, |cs| {
            i64::from(
                cs.backtrace_depth
                    .load(core::sync::atomic::Ordering::Acquire),
            )
        })),
        "delayed_node_table_gc" => RawWord::small(60),
        "smp_support"
        | "threads"
        | "kernel_poll"
        | "constant_pool_support"
        | "beam_jump_table"
        | "literal_test"
        | "port_parallelism"
        | "port_tasks"
        | "thread_progress"
        | "time_correction"
        | "tolerant_timeofday" => bool_word(true),
        "debug_compiled" => bool_word(cfg!(debug_assertions)),
        "lock_checking"
        | "lock_counting"
        | "hipe_architecture"
        | "modified_timing_level"
        | "break_ignored"
        | "eager_check_io"
        | "ets_always_compress"
        | "io_thread"
        | "dynamic_trace"
        | "dynamic_trace_probes" => bool_word(false),
        "trace_control_word" => RawWord::small(i64::from(kctx.map_or(0, |k| {
            k.dir
                .trace_control_word
                .load(core::sync::atomic::Ordering::Relaxed)
        }))),
        // `{sequential_tracer, Tracer | false}` (`erts_get_system_seq_tracer`).
        "sequential_tracer" => {
            let tracer = kctx
                .and_then(|k| k.dir.get_system_seq_tracer())
                .unwrap_or(RawWord::atom(ATOM_FALSE));
            alloc_tuple_gc(
                env,
                &[RawWord::atom(atoms.intern("sequential_tracer")), tracer],
            )
        }
        "alloc_util_allocators" => {
            let mut list = RawWord::nil();
            for name in ALLOC_UTIL_ALLOCATORS.iter().rev() {
                list = alloc_cons_gc(env, RawWord::atom(atoms.intern(name)), list);
            }
            list
        }
        "os_monotonic_time_source" => {
            let now = dreamvm_core_heap::clock::elapsed_monotonic_ns();
            os_time_source_gc(env, atoms, "CLOCK_MONOTONIC", true, now)
        }
        "os_system_time_source" => {
            let now = dreamvm_core_heap::clock::system_time_ns().max(0) as u128;
            os_time_source_gc(env, atoms, "CLOCK_REALTIME", false, now)
        }
        // Erlang monotonic time counts native nanoseconds from the VM's clock
        // epoch, so it starts at zero and ends at the largest native value.
        "start_time" => alloc_i64_gc(env, dreamvm_core_heap::clock::MONOTONIC_START_NS),
        // The last monotonic time the timer clock reaches: `start_time` plus the span
        // from `ERTS_MONOTONIC_BEGIN` to `ERTS_MONOTONIC_END`, in nanoseconds.
        "end_time" => alloc_i64_gc(
            env,
            dreamvm_core_heap::clock::MONOTONIC_START_NS
                + crate::cluster::MONOTONIC_SPAN_MS * 1_000_000,
        ),
        "time_warp_mode" => RawWord::atom(atoms.intern("no_time_warp")),
        "time_offset" => RawWord::atom(atoms.intern("final")),
        "heap_type" => RawWord::atom(atoms.intern("private")),
        "message_queue_data" => RawWord::atom(
            atoms.intern(
                if env
                    .code_server
                    .is_some_and(|cs| cs.default_off_heap_message_queue())
                {
                    "off_heap"
                } else {
                    "on_heap"
                },
            ),
        ),
        "multi_scheduling" => kctx.map_or(RawWord::atom(atoms.intern("enabled")), |k| {
            crate::trace_ops::multi_scheduling_atom(atoms, k.dir.multi_scheduling())
        }),
        "multi_scheduling_blockers" | "normal_multi_scheduling_blockers" => {
            let normal = key_str == "normal_multi_scheduling_blockers";
            // `erl_bif_info.c` answers `[]` on a single-scheduler node.
            let blockers = kctx
                .filter(|k| k.dir.num_schedulers() > 1)
                .map(|k| k.dir.multi_scheduling_blockers(normal))
                .unwrap_or_default();
            let mut list = RawWord::nil();
            for &pid in blockers.iter().rev() {
                list = alloc_cons_gc(env, pid, list);
            }
            list
        }
        "scheduler_bind_type" => crate::trace_ops::scheduler_bind_type_atom(
            atoms,
            env.code_server.map_or(0, |cs| {
                cs.scheduler_bind_type
                    .load(core::sync::atomic::Ordering::Acquire)
            }),
        ),
        "system_logger" => {
            crate::emulator_log::system_logger_setting(env.code_server, atoms.intern("logger"))
        }
        "cpu_topology" => match used_cpu_topology(env) {
            Some(topo) => materialize_cpu_shape(env, &topo.to_term_shape()),
            None => RawWord::atom(ATOM_UNDEFINED),
        },
        "heap_sizes" => {
            let mut list = RawWord::nil();
            for &sz in dreamvm_core_code::otp_heap_sizes().iter().rev() {
                list = alloc_cons_gc(env, RawWord::small(sz as i64), list);
            }
            list
        }
        "min_heap_size" => alloc_tuple_gc(
            env,
            &[
                RawWord::atom(atoms.intern("min_heap_size")),
                RawWord::small(env.code_server.map_or(233, |cs| {
                    cs.min_heap_size.load(core::sync::atomic::Ordering::Acquire) as i64
                })),
            ],
        ),
        "min_bin_vheap_size" => alloc_tuple_gc(
            env,
            &[
                RawWord::atom(atoms.intern("min_bin_vheap_size")),
                RawWord::small(env.code_server.map_or(46_422, |cs| {
                    cs.min_bin_vheap_size
                        .load(core::sync::atomic::Ordering::Acquire) as i64
                })),
            ],
        ),
        "fullsweep_after" => alloc_tuple_gc(
            env,
            &[
                RawWord::atom(atoms.intern("fullsweep_after")),
                RawWord::small(env.code_server.map_or(65_535, |cs| {
                    cs.fullsweep_after
                        .load(core::sync::atomic::Ordering::Acquire) as i64
                })),
            ],
        ),
        "max_heap_size" => alloc_max_heap_size_map(env, atoms, system_max_heap_size(env)),
        "garbage_collection" => {
            // `erl_bif_info.c` builds this list with integer settings only.
            let load = |f: fn(&dreamvm_core_code::CodeServer) -> i64, default: i64| {
                env.code_server.map_or(default, f)
            };
            let entries = [
                ("max_heap_size", system_max_heap_size(env).size as i64),
                (
                    "min_bin_vheap_size",
                    load(
                        |cs| {
                            cs.min_bin_vheap_size
                                .load(core::sync::atomic::Ordering::Acquire)
                                as i64
                        },
                        46_422,
                    ),
                ),
                ("min_heap_size", system_min_heap_size(env) as i64),
                (
                    "fullsweep_after",
                    load(
                        |cs| {
                            cs.fullsweep_after
                                .load(core::sync::atomic::Ordering::Acquire)
                                as i64
                        },
                        65_535,
                    ),
                ),
            ];
            let mut list = RawWord::nil();
            for &(key, value) in entries.iter().rev() {
                env.saved_words.push(list);
                let t = alloc_tuple_gc(
                    env,
                    &[RawWord::atom(atoms.intern(key)), RawWord::small(value)],
                );
                let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
                list = alloc_cons_gc(env, t, tail);
            }
            list
        }
        "snifs" => {
            // `erl_bif_info.c` `am_snifs`: `{M, F, A}` for every `bif.tab` entry
            // (`CANONICAL_BIFS` minus `erts_is_builtin`'s three instruction-only
            // special cases `erlang:apply/2,3` and `erlang:yield/0`).
            let mut list = RawWord::nil();
            for &(m, f, a) in dreamvm_core_bif::canonical_bifs::CANONICAL_BIFS
                .iter()
                .rev()
            {
                if m == "erlang" && matches!((f, a), ("apply", 2 | 3) | ("yield", 0)) {
                    continue;
                }
                env.saved_words.push(list);
                let t = alloc_tuple_gc(
                    env,
                    &[
                        RawWord::atom(atoms.intern(m)),
                        RawWord::atom(atoms.intern(f)),
                        RawWord::small(i64::from(a)),
                    ],
                );
                let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
                list = alloc_cons_gc(env, t, tail);
            }
            list
        }
        "taints" | "emu_args" | "dist_ctrl" | "check_io" | "allocated_areas" | "procs" | "dist" => {
            RawWord::nil()
        }
        _ => {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        }
    };
    Ok(val)
}

/// The `erlang:memory/0` items, in OTP's order, in bytes.
///
/// `erts_memory` (`erl_alloc.c`) sums the categories: `system` is everything
/// outside `processes`, with `atom`, `binary`, `code`, and `ets` as parts of
/// it. `processes` is the memory charged to process heaps and queues plus the
/// process table; `processes_used` leaves out the table's vacant slots, as
/// OTP leaves out its fixed-size pools' free entries. `atom` and `atom_used`
/// are the atom table's [`dreamvm_core_word::AtomMemory`].
#[must_use]
pub fn memory_items(
    dir: &dreamvm_core_actor::PidSlotDirectory,
    atoms: &AtomTable,
) -> [(&'static str, u64); 9] {
    use dreamvm_core_heap::origin_alloc::{AllocCategory as _, Binary, Code, Ets, Processes};
    let bytes = |n: usize| n as u64;
    let (table, table_used) = dir.process_table_bytes();
    let heaps = bytes(Processes::live_bytes());
    let processes = heaps + bytes(table);
    let processes_used = heaps + bytes(table_used);
    let atom = atoms.memory();
    let binary = bytes(Binary::live_bytes());
    let code = bytes(Code::live_bytes());
    let ets = bytes(Ets::live_bytes());
    let system = bytes(atom.allocated) + binary + code + ets;
    [
        ("total", processes + system),
        ("processes", processes),
        ("processes_used", processes_used),
        ("system", system),
        ("atom", bytes(atom.allocated)),
        ("atom_used", bytes(atom.used)),
        ("binary", binary),
        ("code", code),
        ("ets", ets),
    ]
}

/// A list of `{Key, Count}` pairs whose counts are unsigned counters.
fn alloc_u64_kv_list_gc(env: &mut InterpTurnEnv<'_, '_>, pairs: &[(RawWord, u64)]) -> RawWord {
    let mut list = RawWord::nil();
    for &(key, count) in pairs.iter().rev() {
        env.saved_words.push(list);
        let count = alloc_u64_gc(env, count);
        let pair = alloc_tuple_gc(env, &[key, count]);
        list = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, pair, list);
    }
    list
}

/// `erlang:memory/0,1`: every item, one item by name, or a list of items as
/// `{Item, Bytes}` pairs. Anything else, an unknown name included, is
/// `badarg` (`erlang.erl` `memory/1`).
fn eval_memory(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&KernelTurnCtx<'_>>,
    pc: usize,
    reds: u32,
    arity: u8,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let arg = env.regs[0];
    let (Some(atoms), Some(kc)) = (env.atoms, kctx) else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let items = memory_items(kc.dir, atoms);
    let value = |name: u32| {
        let name = atoms.resolve(name)?;
        let &(_, bytes) = items.iter().find(|(item, _)| *item == name)?;
        Some(bytes)
    };
    let pairs: Option<Vec<(RawWord, u64)>> = if arity == 0 {
        Some(
            items
                .iter()
                .map(|&(item, bytes)| (RawWord::atom(atoms.intern(item)), bytes))
                .collect(),
        )
    } else if let Some(name) = arg.as_atom() {
        if let Some(bytes) = value(name) {
            return Ok(alloc_u64_gc(env, bytes));
        }
        None
    } else if arg.is_nil() || arg.tag() == TAG_CONS {
        // `memory_1/2` (erlang.erl) takes each element in turn: an unknown category
        // is `get_memval`'s `badarg`, and a tail that is not a list fails
        // `memory_1`'s clauses with that tail and the `#memory{}` record.
        let mut pairs = Vec::new();
        let mut cur = arg;
        let mut known = true;
        while let Some((head, tail)) = cons_cell(env.heap, cur) {
            match head.as_atom().and_then(value) {
                Some(v) => pairs.push((head, v)),
                None => {
                    known = false;
                    break;
                }
            }
            cur = tail;
        }
        if known && !cur.is_nil() {
            env.saved_words.push(cur);
            let bytes = alloc_u64s_gc(env, items.map(|(_, bytes)| bytes));
            let mut record = vec![RawWord::atom(atoms.intern("memory"))];
            record.extend(bytes);
            let record = alloc_tuple_gc(env, &record);
            let tail = env.saved_words.pop().unwrap_or(cur);
            // The top frame is OTP's; the `memory_1/2` and `memory/1` frames
            // below it in OTP's trace are not reproduced.
            return Err(raise_bif_error_with_info(
                env,
                pc,
                reds,
                RawWord::atom(dreamvm_core_word::ATOM_FUNCTION_CLAUSE),
                atoms.intern("erlang"),
                atoms.intern("memory_1"),
                &[tail, record],
                None,
                None,
            ));
        }
        known.then_some(pairs)
    } else {
        None
    };
    match pairs {
        Some(pairs) => Ok(alloc_u64_kv_list_gc(env, &pairs)),
        None => Err(raise_bif_error_with_info(
            env,
            pc,
            reds,
            RawWord::atom(ATOM_BADARG),
            atoms.intern("erlang"),
            atoms.intern("memory"),
            &[arg],
            Some("erl_erts_errors"),
            None,
        )),
    }
}

fn eval_statistics(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: Option<&KernelTurnCtx<'_>>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let Some(key_str) = env.regs[0].as_atom().and_then(|a| atoms.resolve(a)) else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let val = match key_str.as_str() {
        // VM-wide, as `erts_gc_info` (erl_gc.c) sums every scheduler's counts.
        "garbage_collection" => {
            let (collections, reclaimed) = env
                .code_server
                .map_or((u64::from(env.heap.gc_count), 0), |cs| {
                    cs.garbage_collection_stats()
                });
            let counts = alloc_u64s_gc(env, [collections, reclaimed, 0]);
            alloc_tuple_gc(env, &counts)
        }
        key => match kctx {
            Some(kc) => match statistics_from_kernel(env, kc, atoms, key, reds) {
                Some(val) => val,
                None => {
                    return Err(raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    ));
                }
            },
            None => {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            }
        },
    };
    Ok(val)
}

/// Dirty CPU and dirty IO schedulers `system_info/1` reports. DREAM runs no
/// separate dirty run queues, so their queue lengths and busy time are zero.
fn dirty_scheduler_counts(kc: &KernelTurnCtx<'_>) -> (usize, usize) {
    (kc.dir.dirty_cpu_schedulers(), kc.dir.dirty_io_schedulers())
}

/// `erlang:statistics/1` keys read from the scheduler counters.
fn statistics_from_kernel(
    env: &mut InterpTurnEnv<'_, '_>,
    kc: &KernelTurnCtx<'_>,
    atoms: &AtomTable,
    key: &str,
    reds: u32,
) -> Option<RawWord> {
    let stats = &kc.dir.statistics;
    let shards = &kc.dir.shards;
    let pair = |env: &mut InterpTurnEnv<'_, '_>, (a, b): (u64, u64)| {
        let pair = alloc_u64s_gc(env, [a, b]);
        alloc_tuple_gc(env, &pair)
    };
    let queue_lengths: Vec<u64> = shards.iter().map(|s| s.stats.run_queue_length()).collect();
    let active: Vec<u64> = shards.iter().map(|s| s.stats.active_tasks()).collect();
    Some(match key {
        "reductions" | "exact_reductions" => {
            let finished: u64 = shards.iter().map(|s| s.stats.reductions()).sum();
            let overdraft = env
                .cold_suspended
                .as_ref()
                .map_or(0, |cold| cold.reductions_overdraft);
            let in_turn = u64::from(kc.turn_budget.saturating_sub(reds)) + overdraft;
            pair(env, stats.reductions(finished.saturating_add(in_turn)))
        }
        "wall_clock" => pair(env, stats.wall_clock_ms()),
        "runtime" => pair(env, stats.runtime_ms(process_cpu_ms())),
        "context_switches" => {
            let turns: u64 = shards.iter().map(|s| s.stats.turns()).sum();
            let counts = alloc_u64s_gc(env, [turns.saturating_add(1), 0]);
            alloc_tuple_gc(env, &counts)
        }
        "io" => {
            let (port_in, port_out) = stats.io_bytes();
            let (host_in, host_out) = dreamvm_resources::vm_settings::current_io_accounting()
                .map_or((0, 0), |acc| acc.totals());
            let input = port_in.saturating_add(host_in);
            let output = port_out.saturating_add(host_out);
            let input = alloc_u64_gc(env, input);
            let input = alloc_tuple_gc(env, &[RawWord::atom(atoms.intern("input")), input]);
            env.saved_words.push(input);
            let output = alloc_u64_gc(env, output);
            let output = alloc_tuple_gc(env, &[RawWord::atom(atoms.intern("output")), output]);
            let input = env.saved_words.pop().unwrap_or(RawWord::nil());
            alloc_tuple_gc(env, &[input, output])
        }
        "run_queue" | "total_run_queue_lengths" | "total_run_queue_lengths_all" => {
            alloc_u64_gc(env, queue_lengths.iter().sum())
        }
        "total_active_tasks" | "total_active_tasks_all" => alloc_u64_gc(env, active.iter().sum()),
        "run_queue_lengths" | "active_tasks" | "run_queue_lengths_all" | "active_tasks_all" => {
            let mut values = if key.starts_with("run_queue") {
                queue_lengths
            } else {
                active
            };
            // One dirty CPU queue, plus the dirty IO queue for the `_all` forms.
            values.push(0);
            if key.ends_with("_all") {
                values.push(0);
            }
            alloc_u64_list_gc(env, &values)
        }
        "scheduler_wall_time" | "scheduler_wall_time_all" => {
            if !stats.scheduler_wall_time_enabled() {
                return Some(RawWord::atom(ATOM_UNDEFINED));
            }
            let total = stats.scheduler_wall_time_total_ns();
            let (dirty_cpu, dirty_io) = dirty_scheduler_counts(kc);
            let mut rows: Vec<(u64, u64)> =
                shards.iter().map(|s| (s.stats.busy_ns(), total)).collect();
            rows.extend(std::iter::repeat_n((0, total), dirty_cpu));
            if key.ends_with("_all") {
                rows.extend(std::iter::repeat_n((0, total), dirty_io));
            }
            let mut list = RawWord::nil();
            for (index, (busy, total)) in rows.into_iter().enumerate().rev() {
                env.saved_words.push(list);
                let columns = alloc_u64s_gc(env, [index as u64 + 1, busy, total]);
                let row = alloc_tuple_gc(env, &columns);
                list = env.saved_words.pop().unwrap_or(RawWord::nil());
                list = alloc_cons_gc(env, row, list);
            }
            list
        }
        // One map per scheduler thread, whether accounting is on or off, with
        // OTP's default state set (`erl_msacc.h`). DREAM measures `emulator`,
        // `gc`, and `sleep`; the other states stay 0.
        "microstate_accounting" => {
            let atom = |name: &str| RawWord::atom(atoms.intern(name));
            let mut list = RawWord::nil();
            for (index, shard) in shards.iter().enumerate().rev() {
                let (emulator, gc, sleep) = shard.stats.msacc_ns();
                env.saved_words.push(list);
                let [emulator, gc, sleep] = alloc_u64s_gc(env, [emulator, gc, sleep]);
                let counters = alloc_flatmap_gc(
                    env,
                    &[
                        (atom("aux"), RawWord::small(0)),
                        (atom("check_io"), RawWord::small(0)),
                        (atom("emulator"), emulator),
                        (atom("gc"), gc),
                        (atom("other"), RawWord::small(0)),
                        (atom("port"), RawWord::small(0)),
                        (atom("sleep"), sleep),
                    ],
                );
                let thread = alloc_flatmap_gc(
                    env,
                    &[
                        (atom("counters"), counters),
                        (atom("id"), RawWord::small(index as i64 + 1)),
                        (atom("type"), atom("scheduler")),
                    ],
                );
                list = env.saved_words.pop().unwrap_or(RawWord::nil());
                list = alloc_cons_gc(env, thread, list);
            }
            list
        }
        _ => return None,
    })
}

/// A list of unsigned counters.
fn alloc_u64_list_gc(env: &mut InterpTurnEnv<'_, '_>, values: &[u64]) -> RawWord {
    let mut list = RawWord::nil();
    for &value in values.iter().rev() {
        env.saved_words.push(list);
        let head = alloc_u64_gc(env, value);
        list = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, head, list);
    }
    list
}

/// CPU time this OS process has consumed, in milliseconds, for
/// `statistics(runtime)`.
fn process_cpu_ms() -> u64 {
    #[cfg(unix)]
    {
        let ts = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
        let secs = u64::try_from(ts.tv_sec).unwrap_or(0);
        let nanos = u64::try_from(ts.tv_nsec).unwrap_or(0);
        secs.saturating_mul(1_000).saturating_add(nanos / 1_000_000)
    }
    #[cfg(not(unix))]
    {
        let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
            return 0;
        };
        let Some((_, fields)) = stat.rsplit_once(')') else {
            return 0;
        };
        let mut fields = fields.split_whitespace().skip(11);
        let ticks = |field: Option<&str>| field.and_then(|f| f.parse::<u64>().ok()).unwrap_or(0);
        let user = ticks(fields.next());
        let system = ticks(fields.next());
        user.saturating_add(system).saturating_mul(10)
    }
}

/// `fun_info(F, pid)` of a local fun: this VM's `init` process since OTP 27
/// (`erl_bif_info.c`, `erts_init_process_id`), whoever created the fun. A VM that
/// never booted `init` reports the caller.
fn fun_info_init_pid(env: &InterpTurnEnv<'_, '_>) -> RawWord {
    env.code_server
        .and_then(|cs| cs.boot_init.get().copied())
        .unwrap_or(env.self_pid)
}

fn resolve_native_callable_from_word(
    env: &InterpTurnEnv<'_, '_>,
    handle_opt: Option<RawWord>,
) -> Option<std::sync::Arc<dyn dreamvm_core_heap::cold_resources::NativeCallableObj>> {
    let hw = handle_opt?;
    let cs = env.code_server?;
    let id = env
        .heap
        .with_turn_read(hw, |read, _| {
            dreamvm_core_heap::cold_resources::read_cold_handle(
                read,
                BrandWord::from_raw_unchecked_brand(hw),
            )
        })
        .flatten()?;
    if id.kind != dreamvm_core_heap::cold_resources::ColdKind::NativeCallable {
        return None;
    }
    cs.resources.get_native_callable(id.slot_idx, id.generation)
}

/// The name of the lambda a wire-form fun defines, from the loaded code of `module` with the
/// fun's defining digest `uniq_bin`; `[]` when no such code is loaded, as OTP reports an
/// unloaded fun (`fun_info/2` `name`, `fun_info_mfa/1`).
fn wire_fun_name(
    env: &InterpTurnEnv<'_, '_>,
    module: u32,
    index: u32,
    arity: i64,
    uniq_bin: RawWord,
) -> RawWord {
    read_heap_bin_16(env.heap, uniq_bin)
        .and_then(|uniq| env.code_server?.loaded_wire_fun_code(module, &uniq))
        .and_then(|code| {
            code.lambdas
                .iter()
                .rev()
                .find(|l| l.index == index && i64::from(l.arity) == arity)
                .map(|l| RawWord::atom(l.fun_atom))
        })
        .unwrap_or(RawWord::nil())
}

fn eval_fun_info_or_to_list(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let Some(atoms) = env.atoms else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let fun_w = env.regs[0];
    let decoded = if fun_w.tag() == TAG_BOXED {
        env.heap
            .with_turn_read(fun_w, |read, _| {
                let s = read.space_slice(fun_w.0);
                let idx = fun_w.ptr_index();
                let hdr = s.get(idx)?.0;
                if (hdr & HDR_SUBTAG_MASK) != HDR_CLOSURE {
                    return None;
                }
                let flags = ((hdr >> 7) & 0xFF) as u8;
                let payload = RawWord::header_payload(hdr);
                let packed = s.get(idx + 1)?.0;
                let words = s.get(idx + 2..idx + 2 + payload)?.to_vec();
                Some((flags, packed, words))
            })
            .flatten()
    } else {
        None
    };
    let Some((flags, packed, words)) = decoded else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };

    // ERTS `fun_to_list_1` prints the fun with `%T`.
    if fname == "fun_to_list" {
        let Ok(text) = render_in_turn(env, atoms, fun_w, i64::from(i32::MAX)) else {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        };
        return Ok(alloc_byte_list_gc(env, &text));
    }

    if fname == "fun_info_mfa" {
        let (m_val, f_val, a_val) = if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
            let m_atom = (packed >> 32) as u32;
            let f_atom = packed as u32;
            let ar = words.first().and_then(|w| w.as_small()).unwrap_or(0);
            (
                RawWord::atom(m_atom),
                RawWord::atom(f_atom),
                RawWord::small(ar),
            )
        } else if (flags & CLOSURE_FLAG_NATIVE_FUN) != 0 {
            let m_atom = (packed >> 32) as u32;
            let ar = (packed & 0xFF) as i64;
            let name_atom = resolve_native_callable_from_word(env, words.first().copied())
                .map(|c| atoms.intern(c.name()))
                .unwrap_or_else(|| atoms.intern("-native_fun-"));
            (
                RawWord::atom(m_atom),
                RawWord::atom(name_atom),
                RawWord::small(ar),
            )
        } else if (flags & CLOSURE_FLAG_WIRE_FUN) != 0 {
            let new_idx = (packed >> 32) as u32;
            let m_atom = packed as u32;
            let meta0 = words.first().and_then(|w| w.as_small()).unwrap_or(0);
            let ar = (meta0 >> 32) & 0xFF;
            let uniq = words.get(2).copied().unwrap_or(RawWord::nil());
            let resolved_name = wire_fun_name(env, m_atom, new_idx, ar, uniq);
            (RawWord::atom(m_atom), resolved_name, RawWord::small(ar))
        } else {
            let lam_idx = (packed >> 32) as usize;
            let tmod = local_fun_code(env.code_server, env.module, flags, packed);
            let Some(tm) = tmod else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            let Some(lam) = tm.lambdas().get(lam_idx).copied() else {
                return Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                ));
            };
            (
                RawWord::atom(tm.module()),
                local_fun_name(&tm, &lam),
                RawWord::small(i64::from(lam.arity)),
            )
        };
        return Ok(alloc_tuple_gc(env, &[m_val, f_val, a_val]));
    }

    let keys: Vec<(u32, String)> = if arity == 1 {
        let names: &[&str] = if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
            &["module", "name", "arity", "env", "type"]
        } else {
            &[
                "pid",
                "module",
                "new_index",
                "new_uniq",
                "index",
                "uniq",
                "name",
                "arity",
                "env",
                "type",
            ]
        };
        names
            .iter()
            .map(|&s| (atoms.intern(s), s.to_owned()))
            .collect()
    } else {
        let Some(ka) = env.regs[1].as_atom() else {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        };
        let Some(ks) = atoms.resolve(ka) else {
            return Err(raise_beam_error(
                env,
                pc,
                reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        };
        vec![(ka, ks)]
    };

    // The closure payload and the result pairs can both move when a later key allocates.
    let roots = env.saved_words.len();
    env.saved_words.extend(words);
    let pairs = env.saved_words.len();
    let result = (|| {
        for (ka, ks) in &keys {
            let words = &env.saved_words[roots..pairs];
            let val = if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
                let m_atom = (packed >> 32) as u32;
                let f_atom = packed as u32;
                let ar = words.first().and_then(|w| w.as_small()).unwrap_or(0);
                match ks.as_str() {
                    "module" => RawWord::atom(m_atom),
                    "name" => RawWord::atom(f_atom),
                    "arity" => RawWord::small(ar),
                    "env" => RawWord::nil(),
                    "type" => RawWord::atom(atoms.intern("external")),
                    "pid" | "index" | "new_index" | "new_uniq" | "uniq" => {
                        RawWord::atom(ATOM_UNDEFINED)
                    }
                    _ => {
                        return Err(None);
                    }
                }
            } else if (flags & CLOSURE_FLAG_NATIVE_FUN) != 0 {
                let m_atom = (packed >> 32) as u32;
                let ar = (packed & 0xFF) as i64;
                let callable = resolve_native_callable_from_word(env, words.first().copied());
                let uniq128 = callable.as_ref().map_or(0u128, |c| c.uniq());
                let creator_pid = callable
                    .as_ref()
                    .map(|c| c.creator_pid())
                    .filter(|w| w.as_pid().is_some())
                    .unwrap_or_else(|| fun_info_init_pid(env));
                let name_atom = callable
                    .as_ref()
                    .map(|c| atoms.intern(c.name()))
                    .unwrap_or_else(|| atoms.intern("-native_fun-"));
                match ks.as_str() {
                    "pid" => creator_pid,
                    "module" => RawWord::atom(m_atom),
                    "new_index" => RawWord::small(0),
                    "new_uniq" => alloc_binary_gc(env, &uniq128.to_be_bytes()).map_err(Some)?,
                    "index" => RawWord::small(0),
                    "uniq" => RawWord::small((uniq128 as u32 & 0x07FF_FFFF) as i64),
                    "name" => RawWord::atom(name_atom),
                    "arity" => RawWord::small(ar),
                    "type" => RawWord::atom(atoms.intern("local")),
                    "env" => fun_info_root_list(env, roots..pairs),
                    _ => {
                        return Err(None);
                    }
                }
            } else if (flags & CLOSURE_FLAG_WIRE_FUN) != 0 {
                let new_idx = (packed >> 32) as u32;
                let m_atom = packed as u32;
                let meta0 = words.first().and_then(|w| w.as_small()).unwrap_or(0);
                let ar = (meta0 >> 32) & 0xFF;
                let old_idx = (meta0 as u32) as i32;
                let old_uniq = words.get(1).and_then(|w| w.as_small()).unwrap_or(0) as u32;
                let uniq_bin = words.get(2).copied().unwrap_or(RawWord::nil());
                match ks.as_str() {
                    "pid" => fun_info_init_pid(env),
                    "module" => RawWord::atom(m_atom),
                    "new_index" => RawWord::small(i64::from(new_idx)),
                    "new_uniq" => uniq_bin,
                    "index" => RawWord::small(i64::from(old_idx)),
                    "uniq" => RawWord::small(i64::from(old_uniq)),
                    "arity" => RawWord::small(ar),
                    "type" => RawWord::atom(atoms.intern("local")),
                    "name" => wire_fun_name(env, m_atom, new_idx, ar, uniq_bin),
                    "env" => fun_info_root_list(env, (roots + 4).min(pairs)..pairs),
                    _ => {
                        return Err(None);
                    }
                }
            } else {
                let lam_idx = (packed >> 32) as usize;
                let tmod = local_fun_code(env.code_server, env.module, flags, packed);
                let Some(tm) = tmod else {
                    return Err(None);
                };
                let Some(lam) = tm.lambdas().get(lam_idx).copied() else {
                    return Err(None);
                };
                match ks.as_str() {
                    "pid" => fun_info_init_pid(env),
                    "module" => RawWord::atom(tm.module()),
                    "new_index" => RawWord::small(i64::from(lam.index)),
                    "new_uniq" => alloc_binary_gc(env, &tm.md5()).map_err(Some)?,
                    "index" => RawWord::small(i64::from(lam.old_index)),
                    "uniq" => RawWord::small(i64::from(lam.old_uniq)),
                    "name" => local_fun_name(&tm, &lam),
                    "arity" => RawWord::small(i64::from(lam.arity)),
                    "type" => RawWord::atom(atoms.intern("local")),
                    "env" => fun_info_root_list(env, roots..pairs),
                    _ => {
                        return Err(None);
                    }
                }
            };
            let pair = alloc_tuple_gc(env, &[RawWord::atom(*ka), val]);
            env.saved_words.push(pair);
        }
        if arity == 2 {
            Ok(env.saved_words[pairs])
        } else {
            Ok(fun_info_root_list(env, pairs..pairs + keys.len()))
        }
    })();
    env.saved_words.truncate(roots);
    match result {
        Ok(value) => Ok(value),
        Err(Some(fault)) => Err(Err(fault)),
        Err(None) => Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        )),
    }
}

fn fun_info_root_list(env: &mut InterpTurnEnv<'_, '_>, roots: core::ops::Range<usize>) -> RawWord {
    let mut list = RawWord::nil();
    for i in roots.rev() {
        list = alloc_cons_gc(env, env.saved_words[i], list);
    }
    list
}

fn eval_records_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    let atoms = env.atoms?;
    match (fname, arity) {
        ("get_definition", 2) => {
            let (Some(m_atom), Some(n_atom)) = (env.regs[0].as_atom(), env.regs[1].as_atom())
            else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let Some(def_mod) = (if m_atom == env.module.name_atom {
                Some(env.module)
            } else {
                env.code_server
                    .and_then(|cs| cs.active_id_of(m_atom))
                    .and_then(|id| env.code_server?.get_by_id(id))
            }) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let Some(rdef) = def_mod.find_record_def(n_atom) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let is_exp = rdef.is_exported;
            let raw_fields: Vec<(u32, Option<RawWord>)> = rdef
                .fields
                .iter()
                .map(|&(fa, def_opt)| {
                    (
                        fa,
                        def_opt.map(|op| read_op16(env.regs, env.saved_words, def_mod, op)),
                    )
                })
                .collect();
            let mut specs_list = RawWord::nil();
            for (fa, def_val) in raw_fields.into_iter().rev() {
                env.saved_words.push(specs_list);
                let item = match def_val {
                    Some(dv) => alloc_tuple_gc(env, &[RawWord::atom(fa), dv]),
                    None => RawWord::atom(fa),
                };
                let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                specs_list = alloc_cons_gc(env, item, prev);
            }
            env.saved_words.push(specs_list);
            let k_exp = RawWord::atom(atoms.intern("is_exported"));
            let map_res = env.heap.with_heap_mut(|h| {
                dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
                    h,
                    &[(k_exp, bool_word(is_exp))],
                )
            });
            let mut opts_map = match map_res {
                Some((Ok(mw), ov)) => {
                    if let Some(ov_ref) = ov {
                        env.saved_words.push(mw);
                        gc_turn_roots(env, Some(&ov_ref), 0);
                        env.saved_words.pop().unwrap_or(mw)
                    } else {
                        mw
                    }
                }
                _ => RawWord::nil(),
            };
            let sl = env.saved_words.pop().unwrap_or(RawWord::nil());
            env.saved_words.push(sl);
            env.saved_words.push(opts_map);
            let s2 = env.saved_words[env.saved_words.len() - 2];
            opts_map = env.saved_words[env.saved_words.len() - 1];
            let res_tup = alloc_tuple_gc(env, &[opts_map, s2]);
            let _ = env.saved_words.pop();
            let _ = env.saved_words.pop();
            Some(Ok(res_tup))
        }
        // The record's module, name and field names; anything else is `{badrecord, Term}`.
        ("get_module" | "get_name", 1) => {
            let Some((module, name, _, _)) = read_native_rec_meta(env.heap, env.regs[0]) else {
                let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), env.regs[0]]);
                return Some(Err(raise_beam_error(env, pc, reds, ATOM_ERROR, r)));
            };
            Some(Ok(RawWord::atom(if fname == "get_module" {
                module
            } else {
                name
            })))
        }
        ("get_field_names", 1) => {
            let Some((_, _, _, _, field_atoms, _)) = read_native_rec_full(env.heap, env.regs[0])
            else {
                let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), env.regs[0]]);
                return Some(Err(raise_beam_error(env, pc, reds, ATOM_ERROR, r)));
            };
            let mut list = RawWord::nil();
            for &f in field_atoms.iter().rev() {
                list = alloc_cons_gc(env, RawWord::atom(f), list);
            }
            Some(Ok(list))
        }
        ("is_exported", 1) => {
            let rec_w = env.regs[0];
            let Some((_, _, is_exp, _)) = read_native_rec_meta(env.heap, rec_w) else {
                let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), rec_w]);
                return Some(Err(raise_beam_error(env, pc, reds, ATOM_ERROR, r)));
            };
            Some(Ok(bool_word(is_exp)))
        }
        ("get", 2) => {
            let f_w = env.regs[0];
            let rec_w = env.regs[1];
            let Some(f_atom) = f_w.as_atom() else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let Some((_, _, _, _, field_atoms, field_vals)) = read_native_rec_full(env.heap, rec_w)
            else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let Some(pos) = field_atoms.iter().position(|&fa| fa == f_atom) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            Some(Ok(field_vals[pos]))
        }
        ("create", 4) => {
            let m_w = env.regs[0];
            let n_w = env.regs[1];
            let fields_w = env.regs[2];
            let opts_w = env.regs[3];
            let (Some(m_atom), Some(n_atom)) = (m_w.as_atom(), n_w.as_atom()) else {
                let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), n_w]);
                return Some(Err(raise_beam_error(env, pc, reds, ATOM_ERROR, r)));
            };
            if !eval_type_test(env.heap, TypeTestKind::Map, opts_w) {
                let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADMAP), opts_w]);
                return Some(Err(raise_beam_error(env, pc, reds, ATOM_ERROR, r)));
            }
            let k_exp = RawWord::atom(atoms.intern("is_exported"));
            let is_exp_opt = env
                .heap
                .with_turn_read(opts_w, |read, _| {
                    let pairs = collect_map_pairs(read, opts_w);
                    let mut exp = None;
                    for (k, v) in pairs {
                        if k == k_exp {
                            if v == RawWord::atom(ATOM_TRUE) {
                                exp = Some(true);
                            } else if v == RawWord::atom(ATOM_FALSE) {
                                exp = Some(false);
                            } else {
                                return None;
                            }
                        } else {
                            return None;
                        }
                    }
                    exp
                })
                .flatten();
            let Some(is_exp) = is_exp_opt else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let Some(items) = unpack_proper_list(env.heap, fields_w) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let mut f_atoms = Vec::with_capacity(items.len());
            let mut f_vals = Vec::with_capacity(items.len());
            for item in items {
                let kv = env
                    .heap
                    .with_turn_read(item, |read, bw| {
                        if read.tuple_arity(bw)? != 2 {
                            return None;
                        }
                        Some((
                            read.tuple_element_1based(bw, 1)?.raw(),
                            read.tuple_element_1based(bw, 2)?.raw(),
                        ))
                    })
                    .flatten();
                let Some((kw, vw)) = kv else {
                    return Some(Err(raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )));
                };
                let Some(fa) = kw.as_atom() else {
                    let badfield = atoms.intern("badfield");
                    env.saved_words.push(kw);
                    let mn = alloc_tuple_gc(env, &[RawWord::atom(m_atom), RawWord::atom(n_atom)]);
                    let kw_r = env.saved_words.pop().unwrap_or(kw);
                    let inner = alloc_tuple_gc(env, &[mn, kw_r]);
                    let r = alloc_tuple_gc(env, &[RawWord::atom(badfield), inner]);
                    return Some(Err(raise_beam_error(env, pc, reds, ATOM_ERROR, r)));
                };
                if f_atoms.contains(&fa) {
                    return Some(Err(raise_beam_error(
                        env,
                        pc,
                        reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )));
                }
                f_atoms.push(fa);
                f_vals.push(vw);
            }
            let base = env.saved_words.len();
            env.saved_words.extend_from_slice(&f_vals);
            let keys_words: Vec<RawWord> = f_atoms.iter().map(|&a| RawWord::atom(a)).collect();
            let kt_w = alloc_tuple_gc(env, &keys_words);
            f_vals.copy_from_slice(&env.saved_words[base..]);
            env.saved_words.truncate(base);
            let rec_w = alloc_native_rec_gc(env, m_atom, n_atom, is_exp, kt_w, &f_vals);
            Some(Ok(rec_w))
        }
        ("update", 4) => {
            let rec_w = env.regs[0];
            let m_w = env.regs[1];
            let n_w = env.regs[2];
            let map_w = env.regs[3];
            let Some((rec_m, rec_n, is_exp, keys_w, field_atoms, mut vals)) =
                read_native_rec_full(env.heap, rec_w)
            else {
                let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), rec_w]);
                return Some(Err(raise_beam_error(env, pc, reds, ATOM_ERROR, r)));
            };
            let (Some(m_atom), Some(n_atom)) = (m_w.as_atom(), n_w.as_atom()) else {
                let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), n_w]);
                return Some(Err(raise_beam_error(env, pc, reds, ATOM_ERROR, r)));
            };
            let wild = atoms.intern("_");
            if (m_atom != wild && m_atom != rec_m) || (n_atom != wild && n_atom != rec_n) {
                let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADRECORD), n_w]);
                return Some(Err(raise_beam_error(env, pc, reds, ATOM_ERROR, r)));
            }
            if !eval_type_test(env.heap, TypeTestKind::Map, map_w) {
                let r = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADMAP), map_w]);
                return Some(Err(raise_beam_error(env, pc, reds, ATOM_ERROR, r)));
            }
            let pairs = env
                .heap
                .with_turn_read(map_w, |read, _| collect_map_pairs(read, map_w))
                .unwrap_or_default();
            let err_m = if m_atom == wild { rec_m } else { m_atom };
            let err_n = if n_atom == wild { rec_n } else { n_atom };
            for (kw, vw) in pairs {
                let Some(fa) = kw.as_atom() else {
                    let badfield = atoms.intern("badfield");
                    env.saved_words.push(kw);
                    let mn = alloc_tuple_gc(env, &[RawWord::atom(err_m), RawWord::atom(err_n)]);
                    let kw_r = env.saved_words.pop().unwrap_or(kw);
                    let inner = alloc_tuple_gc(env, &[mn, kw_r]);
                    let r = alloc_tuple_gc(env, &[RawWord::atom(badfield), inner]);
                    return Some(Err(raise_beam_error(env, pc, reds, ATOM_ERROR, r)));
                };
                let Some(pos) = field_atoms.iter().position(|&x| x == fa) else {
                    let badfield = atoms.intern("badfield");
                    let mn = alloc_tuple_gc(env, &[RawWord::atom(err_m), RawWord::atom(err_n)]);
                    let inner = alloc_tuple_gc(env, &[mn, RawWord::atom(fa)]);
                    let r = alloc_tuple_gc(env, &[RawWord::atom(badfield), inner]);
                    return Some(Err(raise_beam_error(env, pc, reds, ATOM_ERROR, r)));
                };
                vals[pos] = vw;
            }
            let updated_w = alloc_native_rec_gc(env, rec_m, rec_n, is_exp, keys_w, &vals);
            Some(Ok(updated_w))
        }
        _ => None,
    }
}

fn is_code_coverage_bif_name(fname: &str, arity: u8) -> bool {
    matches!(
        (fname, arity),
        ("coverage_support" | "get_coverage_mode", 0)
            | (
                "get_coverage_mode" | "set_coverage_mode" | "reset_coverage",
                1
            )
            | ("get_coverage", 2)
    )
}

fn is_host_boot_bif_name(mname: &str, fname: &str, arity: u8) -> bool {
    if mname == "code" && is_code_coverage_bif_name(fname, arity) {
        return true;
    }
    matches!(
        (mname, fname, arity),
        ("dreamvm_user_io", "host_write", 2)
            | ("init", "fetch_loaded", 0)
            | ("net_kernel", "dflag_unicode_io", 1)
            | ("io", "printable_range", 0)
            | ("code", "ensure_loaded", 1)
            | ("code", "load_binary", 3)
            | ("code", "root_dir" | "lib_dir", 0)
            | ("code", "lib_dir" | "priv_dir", 1)
            | ("code", "get_debug_info", 1)
            | ("code", "get_mode", 0)
            | ("code", "all_loaded", 0)
            | ("application", "load", 1 | 2)
            | ("application", "get_env", 2 | 3)
            | ("application", "set_env", 3 | 4)
            | ("application", "unset_env", 2 | 3)
            | ("application", "get_all_env", 1)
            | ("application", "start" | "ensure_started", 1 | 2)
            | ("application", "ensure_all_started", 1 | 2)
            | ("application", "get_key", 1 | 2)
            | ("application", "loaded_applications", 0)
            | ("application", "which_applications", 0 | 1)
            | ("file", "native_name_encoding", 0)
            | ("file", "get_cwd", 0)
            | ("file" | "prim_file", "read_file", 1 | 2)
            | ("file" | "prim_file", "write_file", 2 | 3)
            | ("file" | "prim_file", "open", 2)
            | ("file" | "prim_file", "list_dir" | "list_dir_all", 1)
            | ("file" | "prim_file", "delete" | "make_dir" | "del_dir", 1)
            | (
                "prim_file",
                "internal_name2native" | "internal_native2name",
                1
            )
    )
}

/// Whether the host boot driver steps aside for a boot-named call because the real OTP
/// implementation is available: one decision for dispatch and its classification.
fn host_boot_bif_declined(
    cs: &CodeServer,
    mod_atom: u32,
    mname: &str,
    fname: &str,
    arity: u8,
) -> bool {
    match mname {
        "application" => cs.has_real_application_controller(),
        "code" => {
            (is_code_api_without_code_server(fname, arity) && cs.code_server_started())
                || (fname == "all_loaded" && arity == 0 && cs.is_sandbox_trusted())
        }
        "file" | "prim_file" => {
            CoreBifRegistry::resolve_by_names(mname, fname, arity).is_some()
                || cs.get_active(mod_atom).is_some()
                || cs.may_have_code(mod_atom)
        }
        _ => false,
    }
}

fn is_host_boot_bif_effective(
    code_server: Option<&CodeServer>,
    mod_atom: u32,
    mname: &str,
    fname: &str,
    arity: u8,
) -> bool {
    is_host_boot_bif_name(mname, fname, arity)
        && !code_server.is_some_and(|cs| host_boot_bif_declined(cs, mod_atom, mname, fname, arity))
}

pub fn is_native_bif_mfa(
    atoms: Option<&AtomTable>,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
) -> bool {
    is_native_bif_mfa_with_cs(atoms, None, mod_atom, fun_atom, arity)
}

pub fn is_native_bif_mfa_with_cs(
    atoms: Option<&AtomTable>,
    code_server: Option<&CodeServer>,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
) -> bool {
    let Some(a) = atoms else {
        return false;
    };
    let (Some(m), Some(f)) = (a.resolve(mod_atom), a.resolve(fun_atom)) else {
        return false;
    };
    // `BIF_SLOT_ERL_BIN2ATOM` defers `erlang:binary_to_atom/1` and
    // `erlang:binary_to_existing_atom/1` to `erlang.beam` whenever loaded so
    // the BEAM wrapper runs once instead of double-firing call/return traces.
    if m == "erlang"
        && arity == 1
        && matches!(f.as_str(), "binary_to_atom" | "binary_to_existing_atom")
        && code_server.and_then(|cs| cs.get_active(mod_atom)).is_some()
    {
        return false;
    }
    (m == "erlang"
        && (is_erlang_runtime_builtin_export(&f, arity)
            || matches!(
                (f.as_str(), arity),
                ("load_module", 2)
                    | ("has_prepared_code_on_load", 1)
                    | ("finish_loading", 1)
                    | ("finish_after_on_load", 2)
                    | ("call_on_load_function", 1)
                    | ("check_old_code", 1)
                    | ("delete_module", 1)
                    | ("pre_loaded", 0)
                    | ("processes_iterator", 0)
                    | ("hibernate", 0 | 3)
                    | ("halt", 0..=2)
                    | ("start_timer", 3 | 4)
                    | ("send_after", 3 | 4)
                    | ("cancel_timer", 1 | 2)
                    | ("read_timer", 1 | 2)
                    | ("group_leader", 0 | 2)
                    | ("list_to_port", 1)
                    | ("apply", 2 | 3)
            )))
        || CoreBifRegistry::resolve_by_names_checked(
            &m,
            &f,
            arity,
            code_server.is_some_and(|cs| cs.is_dev_reload_enabled()),
        )
        .is_some()
        || is_host_boot_bif_effective(code_server, mod_atom, &m, &f, arity)
        || (m == "erts_internal"
            && matches!(
                (f.as_str(), arity),
                ("cmp_term", 2)
                    | ("term_to_string", 1 | 2)
                    | ("suspend_process", 2)
                    | ("port_control", 3)
                    | ("process_display", 2)
                    | ("system_monitor", 1 | 3)
                    | ("trace_session_create", 3)
                    | ("trace_session_destroy", 1)
                    | ("trace", 4)
                    | ("trace_pattern", 4)
                    | ("trace_info", 3)
                    | ("erase_persistent_terms", 0)
                    | ("prepare_loading", 2)
                    | ("spawn_system_process", 3)
                    | ("is_system_process", 1)
                    | ("group_leader", 2 | 3)
                    | ("processes_next", 1)
                    | ("check_process_code", 1)
                    | ("request_system_task", 3 | 4)
                    | ("process_flag", 3)
                    | ("is_process_alive", 1 | 2)
                    | ("time_unit" | "perf_counter_unit", 0)
                    | ("wait_release_literal_area_switch" | "system_check", 1)
                    | ("set_code_and_literal_cleaner_prio", 1)
                    | ("no_aux_work_threads", 0)
                    | ("gather_alloc_histograms" | "gather_carrier_info", 1)
                    | ("scheduler_wall_time", 1)
                    | ("get_dflags" | "get_creation", 0)
                    | ("new_connection", 1)
                    | ("abort_pending_connection", 2)
                    | ("create_dist_channel", 3)
                    | ("purge_module", 2)
                    | ("spawn_request", 4)
                    | ("dist_spawn_request", 4)
            ))
        || (m == "dreamvm_internal"
            && matches!(
                (f.as_str(), arity),
                ("connect_node", 1)
                    | ("get_net_ticktime", 0)
                    | ("set_net_ticktime", 2)
                    | ("boot_script_done", 0)
                    | ("boot_started", 0)
            ))
        || (m == "erts_literal_area_collector"
            && matches!(
                (f.as_str(), arity),
                ("release_area_switch", 0) | ("send_copy_request", 3)
            ))
        || (m == "records"
            && matches!(
                (f.as_str(), arity),
                ("get_definition", 2)
                    | ("get_module", 1)
                    | ("get_name", 1)
                    | ("get_field_names", 1)
                    | ("is_exported", 1)
                    | ("get", 2)
                    | ("create", 4)
                    | ("update", 4)
            ))
}

fn read_binary_bytes_turn(heap: &RegionOwner, w: RawWord) -> Option<Vec<u8>> {
    heap.with_turn_read(w, |read, bw| {
        dreamvm_core_heap::binary::read_binary_bytes_any_offset(read, bw)
    })
    .flatten()
}

pub(crate) fn alloc_charlist_gc(env: &mut InterpTurnEnv<'_, '_>, s: &str) -> RawWord {
    let mut acc = RawWord::nil();
    for ch in s.chars().rev() {
        acc = alloc_cons_gc(env, RawWord::small(i64::from(u32::from(ch))), acc);
    }
    acc
}

/// A list of integers of any size, in order.
fn alloc_int_list_gc(env: &mut InterpTurnEnv<'_, '_>, ints: &[BigInt]) -> RawWord {
    let mut acc = RawWord::nil();
    for int in ints.iter().rev() {
        env.saved_words.push(acc);
        let elem = alloc_bigint_gc(env, int);
        let tail = env.saved_words.pop().unwrap_or(acc);
        acc = alloc_cons_gc(env, elem, tail);
    }
    acc
}

fn alloc_bigint_gc(env: &mut InterpTurnEnv<'_, '_>, int: &BigInt) -> RawWord {
    let negative = *int < BigInt::from(0);
    let limbs = int.to_u64_digits().1;
    let Some((mut w, ov)) = env
        .heap
        .with_heap_mut(|h| from_sign_and_limbs(h, negative, &limbs))
    else {
        return RawWord::small(0);
    };
    if let Some(ov_ref) = ov {
        env.saved_words.push(w);
        gc_turn_roots(env, Some(&ov_ref), 0);
        w = env.saved_words.pop().unwrap_or(w);
    }
    w
}

pub(crate) fn alloc_binary_gc(
    env: &mut InterpTurnEnv<'_, '_>,
    bytes: &[u8],
) -> Result<RawWord, TurnOutcome> {
    let Some((bw, ov)) = env
        .heap
        .with_heap_mut(|h| dreamvm_core_heap::binary::alloc_binary_raw(h, bytes))
    else {
        return Err(TurnOutcome::fault(FAULT_BAD_INSN));
    };
    let mut bin_w = bw;
    if let Some(ov_ref) = ov {
        env.saved_words.push(bin_w);
        gc_turn_roots(env, Some(&ov_ref), 0);
        bin_w = env.saved_words.pop().unwrap_or(bin_w);
    }
    Ok(bin_w)
}

pub(crate) fn decode_filename_string(
    heap: &RegionOwner,
    atoms: Option<&AtomTable>,
    w: RawWord,
) -> Option<String> {
    if let Some(a) = w.as_atom() {
        return atoms?.resolve(a);
    }
    if let Some(bytes) = read_binary_bytes_turn(heap, w) {
        return String::from_utf8(bytes).ok();
    }
    let mut out = String::new();
    fn walk_chars(heap: &RegionOwner, cur: RawWord, out: &mut String, depth: usize) -> bool {
        if depth > 4096 {
            return false;
        }
        if cur.is_nil() {
            return true;
        }
        if let Some(bytes) = read_binary_bytes_turn(heap, cur) {
            let Ok(s) = core::str::from_utf8(&bytes) else {
                return false;
            };
            out.push_str(s);
            return true;
        }
        let Some((h, t)) = heap
            .with_turn_read(cur, |r, bw| {
                let (hd, tl) = r.as_cons(bw)?;
                Some((hd.raw(), tl.raw()))
            })
            .flatten()
        else {
            return false;
        };
        if let Some(cp) = h.as_small() {
            let Ok(u) = u32::try_from(cp) else {
                return false;
            };
            let Some(ch) = char::from_u32(u) else {
                return false;
            };
            out.push(ch);
        } else if !walk_chars(heap, h, out, depth + 1) {
            return false;
        }
        walk_chars(heap, t, out, depth + 1)
    }
    walk_chars(heap, w, &mut out, 0).then_some(out)
}

/// Flattens iodata to bytes, `None` when `w` is not iodata. Lists of any length
/// and nesting are accepted: the walk keeps the tails still to visit on a stack.
pub(crate) fn collect_iodata_turn(heap: &RegionOwner, w: RawWord) -> Option<Vec<u8>> {
    if let Some(bytes) = read_binary_bytes_turn(heap, w) {
        return Some(bytes);
    }
    let mut out = Vec::new();
    let mut pending = vec![w];
    while let Some(mut cur) = pending.pop() {
        while !cur.is_nil() {
            if let Some(bytes) = read_binary_bytes_turn(heap, cur) {
                out.extend_from_slice(&bytes);
                break;
            }
            let (h, t) = heap
                .with_turn_read(cur, |r, bw| {
                    let (hd, tl) = r.as_cons(bw)?;
                    Some((hd.raw(), tl.raw()))
                })
                .flatten()?;
            if let Some(b) = h.as_small() {
                out.push(u8::try_from(b).ok()?);
                cur = t;
            } else {
                // A nested head is flattened before the rest of this list.
                pending.push(t);
                cur = h;
            }
        }
    }
    Some(out)
}

/// Why `code:load_binary/3` refuses its `Filename`.
enum FilenameFault {
    /// A list with a non-integer element: `{error, badarg}`, from `code:modp/1`.
    NotAString,
    /// Neither a list nor an atom, or a list with a non-list tail: `function_clause` from
    /// `code:load_binary/3`'s guard or `code:int_list/1`.
    NoClause,
}

/// `code:load_binary/3`'s `Filename`: a proper list of integers, or an atom such as
/// `cover_compiled` that names no file (`code.erl`'s `modp/1`). A list that spells a string is a
/// file name; any other list of integers is kept as given.
fn load_binary_origin(heap: &RegionOwner, file: RawWord) -> Result<LoadOrigin, FilenameFault> {
    if let Some(marker) = file.as_atom() {
        return Ok(LoadOrigin::Marker(marker));
    }
    let mut ints = Vec::new();
    let mut cur = file;
    while !cur.is_nil() {
        let cell = heap
            .with_turn_read(cur, |read, bw| {
                let (head, tail) = read.as_cons(bw)?;
                Some((head.raw(), tail.raw()))
            })
            .flatten();
        // `int_list/1` has no clause for a non-list tail, so `[$a | b]` and a bare integer both
        // raise `function_clause`; a non-integer element is caught first, below.
        let Some((head, tail)) = cell else {
            return Err(FilenameFault::NoClause);
        };
        let int = match head.as_small() {
            Some(small) => Some(BigInt::from(small)),
            None => heap
                .with_turn_read(head, |read, bw| {
                    dreamvm_core_heap::bigint::read_bigint_view(read, bw).map(|v| v.to_bigint())
                })
                .flatten(),
        };
        let Some(int) = int else {
            return Err(FilenameFault::NotAString);
        };
        ints.push(int);
        cur = tail;
    }
    let name: Option<String> = ints
        .iter()
        .map(|int| u32::try_from(int).ok().and_then(char::from_u32))
        .collect();
    Ok(match name {
        Some(name) => LoadOrigin::File(name),
        None => LoadOrigin::IntList(ints),
    })
}

/// `erlang:load_module/2`, or with `with_file` the `code:load_binary(Mod, File, Bin)` that also
/// records `File` as the module's origin once it is loaded.
fn eval_load_binary_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    with_file: bool,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let mod_w = env.regs[0];
    let bin_w = env.regs[1 + usize::from(with_file)];
    let (Some(mod_atom), Some(bytes), Some(atoms), Some(cs)) = (
        mod_w.as_atom(),
        read_binary_bytes_turn(env.heap, bin_w),
        env.atoms,
        env.code_server,
    ) else {
        if with_file && let Some(atoms) = env.atoms {
            return Err(raise_load_binary_no_clause(env, pc, *reds, atoms));
        }
        return Err(raise_beam_error(
            env,
            pc,
            *reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let Some(mod_name) = atoms.resolve(mod_atom) else {
        return Err(raise_beam_error(
            env,
            pc,
            *reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    // The file operand stays in X1 across the parked re-execution, as this call's own state.
    let origin = if with_file {
        match load_binary_origin(env.heap, env.regs[1]) {
            Ok(origin) => Some(origin),
            Err(FilenameFault::NotAString) => {
                let badarg = RawWord::atom(ATOM_BADARG);
                return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), badarg]));
            }
            Err(FilenameFault::NoClause) => {
                return Err(raise_load_binary_no_clause(env, pc, *reds, atoms));
            }
        }
    } else {
        None
    };
    // The coordinator installs a new instance even for identical bytes, as ERTS does, and
    // records the outcome this re-executed call reads, after any `on_load` function.
    let outcome = poll_code_op(env, cs, pc, CodeOpKind::LoadBinary).map_err(|turn| {
        *reds = 0;
        Err(turn)
    })?;
    if let Some(outcome) = outcome {
        let error = match outcome {
            CodeOpOutcome::Loaded => {
                let module_tag = RawWord::atom(atoms.intern("module"));
                return Ok(alloc_tuple_gc(env, &[module_tag, RawWord::atom(mod_atom)]));
            }
            CodeOpOutcome::OnLoadInProgress => {
                *reds = 0;
                return Err(Err(await_earlier_on_load(env, pc, mod_atom)));
            }
            CodeOpOutcome::OnLoadFailed => "on_load_failure",
            CodeOpOutcome::NotPurged => "not_purged",
            _ => "badfile",
        };
        let reason = RawWord::atom(atoms.intern(error));
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), reason]));
    }

    if let Err(reason_str) = cs.check_code_load_policy(mod_atom, &mod_name, &bytes) {
        let reason = RawWord::atom(atoms.intern(reason_str));
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), reason]));
    }

    let load_opts = cs.load_options();
    let loaded = if let Some(pre) = cs.take_prelowered_for_bytes(&bytes, load_opts) {
        pre
    } else {
        match dreamvm_core_code::beam_loader::load_beam_module_with(&bytes, atoms, load_opts) {
            Ok(loaded) => loaded,
            // DREAM keeps the VM up where OTP's loader would `erts_exit`; the code server
            // sees an ordinary load error.
            Err(dreamvm_core_code::beam_loader::BeamLoadError::AtomTableFull(_)) => {
                let system_limit = RawWord::atom(atoms.intern("system_limit"));
                return Ok(alloc_tuple_gc(
                    env,
                    &[RawWord::atom(ATOM_ERROR), system_limit],
                ));
            }
            Err(_) => {
                let badfile = RawWord::atom(atoms.intern("badfile"));
                return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), badfile]));
            }
        }
    };
    if loaded.name_atom != mod_atom {
        let badfile = RawWord::atom(atoms.intern("badfile"));
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), badfile]));
    }
    // The coordinator installs the module decoded here, unless the load options change first.
    let receipt = stage_code_op(env, cs, CodeOpKind::LoadBinary, mod_atom, None);
    if let Some(origin) = origin {
        // Published with the generation, by the coordinator, not by this call on resuming.
        cs.expect_load_origin(receipt, mod_atom, origin);
    }
    let source = dreamvm_core_code::ImageSource {
        bytes,
        options: load_opts,
    };
    cs.enqueue_binary_load_for(
        mod_atom,
        dreamvm_core_code::StagedImage::DecodedFrom(Box::new(loaded), source),
        Some(receipt),
    );
    *reds = 0;
    Err(Err(await_code_op(env, pc, mod_atom)))
}

/// Raises `function_clause` from `code:load_binary/3`, whose guard admits an atom module, a
/// list or atom filename and a binary image.
fn raise_load_binary_no_clause(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    atoms: &AtomTable,
) -> Result<usize, TurnOutcome> {
    let args = [env.regs[0], env.regs[1], env.regs[2]];
    raise_bif_error_with_info(
        env,
        pc,
        reds,
        RawWord::atom(dreamvm_core_word::ATOM_FUNCTION_CLAUSE),
        atoms.intern("code"),
        atoms.intern("load_binary"),
        &args,
        None,
        None,
    )
}

/// The prepared code a handle from `erlang:prepare_loading/2` names.
fn prepared_code(cs: &CodeServer, id: ColdHandleId) -> Option<Arc<PreparedCode>> {
    cs.resources
        .with_resource::<Arc<PreparedCode>, _>(id.slot_idx, id.generation, Arc::clone)
}

fn eval_prepare_loading_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let (Some(mod_atom), Some(bytes), Some(atoms), Some(cs)) = (
        env.regs[0].as_atom(),
        env.heap
            .with_turn_read(env.regs[1], |read, bw| {
                dreamvm_core_heap::binary::read_binary_bytes_any_offset(read, bw)
            })
            .flatten(),
        env.atoms,
        env.code_server,
    ) else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let Some(mod_name) = atoms.resolve(mod_atom) else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    if let Err(reason_str) = cs.check_code_load_policy(mod_atom, &mod_name, &bytes) {
        let reason = RawWord::atom(atoms.intern(reason_str));
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), reason]));
    }
    let load_opts = cs.load_options();
    let loaded = if let Some(pre) = cs.take_prelowered_for_bytes(&bytes, load_opts) {
        pre
    } else {
        match dreamvm_core_code::beam_loader::load_beam_module_with(&bytes, atoms, load_opts) {
            Ok(loaded) => loaded,
            // DREAM keeps the VM up where OTP's loader would `erts_exit`; the code server
            // sees an ordinary load error.
            Err(dreamvm_core_code::beam_loader::BeamLoadError::AtomTableFull(_)) => {
                let system_limit = RawWord::atom(atoms.intern("system_limit"));
                return Ok(alloc_tuple_gc(
                    env,
                    &[RawWord::atom(ATOM_ERROR), system_limit],
                ));
            }
            Err(_) => {
                let badfile = RawWord::atom(atoms.intern("badfile"));
                return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), badfile]));
            }
        }
    };
    if loaded.name_atom != mod_atom {
        let badfile = RawWord::atom(atoms.intern("badfile"));
        return Ok(alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), badfile]));
    }
    tracing::trace!(
        target: "dreamvm_code_server::load",
        module = %atoms.resolve(mod_atom).unwrap_or_default(),
        "module prepared"
    );
    let handle = cs
        .resources
        .alloc_resource(Arc::new(PreparedCode::new(loaded)));
    if env.heap.young_top + 2 > env.heap.young.len() {
        gc_turn_roots(env, None, 2);
    }
    let (w, ov) = env
        .heap
        .with_heap_mut(|h| dreamvm_core_heap::cold_resources::alloc_cold_handle_in_heap(h, &handle))
        .ok_or_else(|| raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG)))?;
    let mut out = w;
    if ov.is_some() {
        env.saved_words.push(out);
        gc_turn_roots(env, ov.as_ref(), 2);
        out = env.saved_words.pop().unwrap_or(out);
    }
    Ok(out)
}

fn eval_has_prepared_code_on_load_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let Some(cs) = env.code_server else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let handle_id = env
        .heap
        .with_turn_read(env.regs[0], |read, bw| {
            dreamvm_core_heap::cold_resources::read_cold_handle(read, bw)
        })
        .flatten();
    let Some(prepared) = handle_id.and_then(|id| prepared_code(cs, id)) else {
        return Err(raise_beam_error(
            env,
            pc,
            reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    Ok(bool_word(prepared.has_on_load()))
}

fn eval_finish_loading_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
) -> Result<RawWord, Result<usize, TurnOutcome>> {
    let (Some(atoms), Some(cs)) = (env.atoms, env.code_server) else {
        return Err(raise_beam_error(
            env,
            pc,
            *reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    let raw_items: Option<Vec<ColdHandleId>> = env
        .heap
        .with_turn_read(env.regs[0], |read, bw| {
            let mut cur = bw;
            let mut out = Vec::new();
            let mut steps = 0usize;
            while !cur.raw().is_nil() {
                if steps > 65_536 || cur.raw().tag() != TAG_CONS {
                    return None;
                }
                let (h, t) = read.as_cons(cur)?;
                let id = dreamvm_core_heap::cold_resources::read_cold_handle(read, h)?;
                out.push(id);
                cur = t;
                steps += 1;
            }
            Some(out)
        })
        .flatten();
    let prepared: Option<Vec<_>> =
        raw_items.and_then(|ids| ids.into_iter().map(|id| prepared_code(cs, id)).collect());
    let Some(prepared) = prepared else {
        return Err(raise_beam_error(
            env,
            pc,
            *reds,
            ATOM_ERROR,
            RawWord::atom(ATOM_BADARG),
        ));
    };
    if prepared.is_empty() {
        return Ok(RawWord::atom(dreamvm_core_word::ATOM_OK));
    }
    let outcome = poll_code_op(env, cs, pc, CodeOpKind::FinishLoading).map_err(|turn| {
        *reds = 0;
        Err(turn)
    })?;

    let modules: Vec<u32> = prepared.iter().map(|code| code.name_atom()).collect();
    match outcome {
        Some(CodeOpOutcome::Loaded) => return Ok(RawWord::atom(dreamvm_core_word::ATOM_OK)),
        // The caller runs the `on_load` function (`erlang:call_on_load_function/1`) and
        // then `finish_after_on_load/2`.
        Some(CodeOpOutcome::OnLoadPending) => {
            return Ok(finish_loading_exception(env, atoms, "on_load", &modules));
        }
        Some(CodeOpOutcome::OnLoadInProgress) => {
            if let Some(&busy) = modules.iter().find(|&&m| cs.has_pending_on_load(m)) {
                *reds = 0;
                return Err(Err(await_earlier_on_load(env, pc, busy)));
            }
        }
        Some(CodeOpOutcome::AlreadyLoaded) => {
            return Err(raise_beam_error(
                env,
                pc,
                *reds,
                ATOM_ERROR,
                RawWord::atom(ATOM_BADARG),
            ));
        }
        // The checks below name the modules, or stage the images again if a purge
        // finished since.
        None | Some(CodeOpOutcome::NotPurged) => {}
        Some(_) => return Ok(finish_loading_exception(env, atoms, "badfile", &modules)),
    }

    // The checks of `finish_loading_1` (beam_bif_load.c), in its order. The coordinator
    // repeats those that another load can change. It alone refuses code that is already
    // loaded, which comes first: by its answer, the view with that code is published.
    if !prepared.iter().any(|code| code.is_loaded()) {
        if modules.len() > 1 && prepared.iter().any(|code| code.has_on_load()) {
            return Err(raise_beam_error(
                env,
                pc,
                *reds,
                ATOM_ERROR,
                RawWord::atom(atoms.intern("system_limit")),
            ));
        }
        let mut seen = std::collections::HashSet::new();
        let duplicated: Vec<u32> = modules
            .iter()
            .copied()
            .filter(|&m| !seen.insert(m))
            .collect();
        if !duplicated.is_empty() {
            return Ok(finish_loading_exception(
                env,
                atoms,
                "duplicated",
                &duplicated,
            ));
        }
        let not_purged: Vec<u32> = modules
            .iter()
            .copied()
            .filter(|&m| cs.needs_purge(m))
            .collect();
        if !not_purged.is_empty() {
            return Ok(finish_loading_exception(
                env,
                atoms,
                "not_purged",
                &not_purged,
            ));
        }
    }

    let first = modules[0];
    let receipt = stage_code_op(env, cs, CodeOpKind::FinishLoading, first, None);
    cs.enqueue_finish_loading(prepared, receipt);
    *reds = 0;
    Err(Err(await_code_op(env, pc, first)))
}

/// `{Tag, Modules}` as `exception_list` (beam_bif_load.c) builds it, last module first.
fn finish_loading_exception(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    tag: &str,
    modules: &[u32],
) -> RawWord {
    let list = modules.iter().fold(RawWord::nil(), |list, &module| {
        alloc_cons_gc(env, RawWord::atom(module), list)
    });
    alloc_tuple_gc(env, &[RawWord::atom(atoms.intern(tag)), list])
}

pub(crate) fn alloc_flatmap_gc(
    env: &mut InterpTurnEnv<'_, '_>,
    pairs: &[(RawWord, RawWord)],
) -> RawWord {
    let map_opt = env
        .heap
        .with_heap_mut(|h| dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(h, pairs));
    match map_opt {
        Some((Ok(mut m_w), ov)) => {
            if let Some(ov_ref) = ov {
                env.saved_words.push(m_w);
                gc_turn_roots(env, Some(&ov_ref), 0);
                m_w = env.saved_words.pop().unwrap_or(m_w);
            }
            m_w
        }
        _ => RawWord::nil(),
    }
}

/// The ERTS alloc_util allocators `system_info(alloc_util_allocators)` names,
/// in OTP's order.
const ALLOC_UTIL_ALLOCATORS: [&str; 10] = [
    "temp_alloc",
    "sl_alloc",
    "std_alloc",
    "ll_alloc",
    "eheap_alloc",
    "ets_alloc",
    "fix_alloc",
    "literal_alloc",
    "binary_alloc",
    "driver_alloc",
];

/// `system_info({allocator_sizes | allocator, Alloc})`. DREAM allocates
/// through Rust rather than ERTS alloc_util, so every allocator reports
/// `false`, the answer OTP gives for a disabled allocator: `false` for a name
/// and `[{Name, false}]` for a list of names. An unknown name is `badarg`.
fn allocator_info_gc(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    alloc: RawWord,
) -> Option<RawWord> {
    let known = |word: RawWord| {
        word.as_atom()
            .and_then(|a| atoms.resolve(a))
            .is_some_and(|name| ALLOC_UTIL_ALLOCATORS.contains(&name.as_str()))
    };
    if alloc.as_atom().is_some() {
        return known(alloc).then_some(RawWord::atom(ATOM_FALSE));
    }
    let names = unpack_proper_list(env.heap, alloc)?;
    if !names.iter().all(|&name| known(name)) {
        return None;
    }
    let mut list = RawWord::nil();
    for &name in names.iter().rev() {
        env.saved_words.push(list);
        let row = alloc_tuple_gc(env, &[name, RawWord::atom(ATOM_FALSE)]);
        list = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, row, list);
    }
    Some(list)
}

/// `system_info(os_monotonic_time_source | os_system_time_source)`: the
/// `clock_gettime` clock behind each time, at nanosecond resolution. Only the
/// monotonic source reports `used_resolution` and `extended`, as in ERTS.
fn os_time_source_gc(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    clock_id: &str,
    monotonic: bool,
    now_ns: u128,
) -> RawWord {
    let atom = |name: &str| RawWord::atom(atoms.intern(name));
    let resolution = RawWord::small(1_000_000_000);
    let mut fields = vec![
        (atom("function"), atom("clock_gettime")),
        (atom("clock_id"), atom(clock_id)),
        (atom("resolution"), resolution),
    ];
    if monotonic {
        fields.push((atom("used_resolution"), resolution));
        fields.push((atom("extended"), atom("no")));
    }
    fields.push((atom("parallel"), atom("yes")));
    let time = alloc_i64_gc(env, i64::try_from(now_ns).unwrap_or(i64::MAX));
    let time = alloc_tuple_gc(env, &[atom("time"), time]);
    let mut list = alloc_cons_gc(env, time, RawWord::nil());
    for (key, value) in fields.into_iter().rev() {
        // Every key and value here is an immediate; only the list can move.
        env.saved_words.push(list);
        let pair = alloc_tuple_gc(env, &[key, value]);
        list = env.saved_words.pop().unwrap_or(RawWord::nil());
        list = alloc_cons_gc(env, pair, list);
    }
    list
}

pub(crate) fn alloc_i64_gc(env: &mut InterpTurnEnv<'_, '_>, val: i64) -> RawWord {
    if let Some(sm) = RawWord::try_from_i64(val) {
        return sm;
    }
    let Some((mut w, ov)) = env
        .heap
        .with_heap_mut(|h| dreamvm_core_heap::bigint::from_i64(h, val))
    else {
        return RawWord::small(0);
    };
    if let Some(ov_ref) = ov {
        env.saved_words.push(w);
        gc_turn_roots(env, Some(&ov_ref), 0);
        w = env.saved_words.pop().unwrap_or(w);
    }
    w
}

pub(crate) fn alloc_u64_gc(env: &mut InterpTurnEnv<'_, '_>, val: u64) -> RawWord {
    if let Ok(signed) = i64::try_from(val)
        && let Some(sm) = RawWord::try_from_i64(signed)
    {
        return sm;
    }
    let Some((mut w, ov)) = env
        .heap
        .with_heap_mut(|h| dreamvm_core_heap::bigint::from_u64(h, val))
    else {
        return RawWord::small(0);
    };
    if let Some(ov_ref) = ov {
        env.saved_words.push(w);
        gc_turn_roots(env, Some(&ov_ref), 0);
        w = env.saved_words.pop().unwrap_or(w);
    }
    w
}

/// Terms for several unsigned counters, each a small integer when it fits and a
/// bignum otherwise. Every bignum stays rooted while the later ones allocate, so
/// the returned words are valid together; the caller must build its result
/// before allocating anything else.
pub(crate) fn alloc_u64s_gc<const N: usize>(
    env: &mut InterpTurnEnv<'_, '_>,
    values: [u64; N],
) -> [RawWord; N] {
    let base = env.saved_words.len();
    for value in values {
        let word = alloc_u64_gc(env, value);
        env.saved_words.push(word);
    }
    let mut words = [RawWord::nil(); N];
    words.copy_from_slice(&env.saved_words[base..]);
    env.saved_words.truncate(base);
    words
}

/// Sends an emulator error event to the system logger, like OTP's
/// `erts_send_error_to_logger_str` (`utils.c`).
pub(crate) fn report_emulator_error(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    text: &str,
) {
    report_emulator_log(env, kctx, EmulatorLogLevel::Error, text);
}

/// The level of an emulator log event and its `error_logger` tag.
#[derive(Clone, Copy)]
pub(crate) enum EmulatorLogLevel {
    /// `error`, tagged `error`.
    Error,
    /// `warning`, tagged `warning_msg` (`+W w`, OTP's default).
    Warning,
}

/// Sends an emulator text event to the system logger, like OTP's
/// `do_send_to_logger` (`utils.c`):
/// `{log, Level, "~s~n", [Text], #{error_logger => #{emulator => true, tag => Tag},
/// gl => GL, pid => Self, time => SystemTimeUs}}`.
pub(crate) fn report_emulator_log(
    env: &mut InterpTurnEnv<'_, '_>,
    kctx: &mut KernelTurnCtx<'_>,
    level: EmulatorLogLevel,
    text: &str,
) {
    let (level_name, tag_name) = match level {
        EmulatorLogLevel::Error => ("error", "error"),
        EmulatorLogLevel::Warning => ("warning", "warning_msg"),
    };
    let Some(atoms) = env.atoms else {
        return;
    };
    let target = match env.code_server {
        Some(cs) => crate::emulator_log::system_logger_target(
            cs,
            kctx.dir,
            atoms.intern("logger"),
            Some(env.self_pid),
        ),
        None => kctx
            .dir
            .whereis_name(atoms.intern("logger"))
            .filter(|&pid| pid != env.self_pid),
    };
    let Some(target) = target else {
        return;
    };
    let gl = env
        .heap
        .group_leader_opt()
        .or_else(|| {
            kctx.dir
                .whereis_name(atoms.intern("user"))
                .or_else(|| kctx.dir.whereis_name(atoms.intern("init")))
        })
        .unwrap_or(env.self_pid);
    let time_us = dreamvm_core_heap::clock::system_time_ns() / 1_000;

    // Every boxed intermediate stays in `saved_words` until the last allocation that
    // could collect it; the `alloc_*_gc` helpers root only their own arguments.
    let base = env.saved_words.len();
    env.saved_words.push(gl);
    let error_logger = alloc_flatmap_gc(
        env,
        &[
            (
                RawWord::atom(atoms.intern("emulator")),
                RawWord::atom(ATOM_TRUE),
            ),
            (
                RawWord::atom(atoms.intern("tag")),
                RawWord::atom(atoms.intern(tag_name)),
            ),
        ],
    );
    // An allocation that failed leaves `[]` where a map belongs: drop the event rather than
    // send one whose metadata is not a map.
    if error_logger.is_nil() {
        env.saved_words.truncate(base);
        return;
    }
    env.saved_words.push(error_logger);
    let time_w = alloc_i64_gc(env, time_us);
    env.saved_words.push(time_w);
    let format = alloc_charlist_gc(env, "~s~n");
    env.saved_words.push(format);
    let text_w = alloc_charlist_gc(env, text);
    let args = alloc_cons_gc(env, text_w, RawWord::nil());
    env.saved_words.push(args);
    let rooted = |env: &InterpTurnEnv<'_, '_>, i: usize| {
        env.saved_words
            .get(base + i)
            .copied()
            .unwrap_or(RawWord::nil())
    };
    let meta_pairs = [
        (RawWord::atom(atoms.intern("error_logger")), rooted(env, 1)),
        (RawWord::atom(atoms.intern("gl")), rooted(env, 0)),
        (RawWord::atom(atoms.intern("pid")), env.self_pid),
        (RawWord::atom(atoms.intern("time")), rooted(env, 2)),
    ];
    let meta = alloc_flatmap_gc(env, &meta_pairs);
    let format = rooted(env, 3);
    let args = rooted(env, 4);
    env.saved_words.truncate(base);
    if meta.is_nil() {
        return;
    }
    let event = alloc_tuple_gc(
        env,
        &[
            RawWord::atom(atoms.intern("log")),
            RawWord::atom(atoms.intern(level_name)),
            format,
            args,
            meta,
        ],
    );
    let _ = crate::cluster::emit_beam_send_with_opts(
        env,
        Some(kctx),
        target,
        event,
        false,
        false,
        false,
    );
}

/// Serves the boot-time BIFs `is_host_boot_bif_name` names, once the caller has checked
/// that this runtime does not decline them.
fn try_eval_host_boot_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: &mut u32,
    mname: &str,
    fname: &str,
    arity: u8,
    is_tail: bool,
) -> Option<Result<RawWord, Result<usize, TurnOutcome>>> {
    let atoms = env.atoms?;
    let cs = env.code_server?;

    match (mname, fname, arity) {
        ("dreamvm_user_io", "host_write", 2) => {
            let Some(dev_atom) = env.regs[0].as_atom() else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let is_stderr = match atoms.resolve(dev_atom).as_deref() {
                Some("dreamvm_host_stdout") => false,
                Some("dreamvm_host_stderr") => true,
                _ => {
                    return Some(Err(raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )));
                }
            };
            let Some(bytes) = collect_iodata_turn(env.heap, env.regs[1]) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            match cs.write_host_output(is_stderr, &bytes) {
                Ok(()) => Some(Ok(RawWord::atom(dreamvm_core_word::ATOM_OK))),
                Err(err) => {
                    let reason_a = atoms.intern(host_io_error_to_posix_atom(&err));
                    let tup =
                        alloc_tuple_gc(env, &[RawWord::atom(ATOM_ERROR), RawWord::atom(reason_a)]);
                    Some(Ok(tup))
                }
            }
        }
        // OTP's `code_server` fetches init's loaded modules once it has registered, and
        // from then on loads code itself, reached through `error_handler`. A module this VM
        // autoloaded reports the file it came from; others resolve on the code path.
        ("init", "fetch_loaded", 0) => {
            cs.hand_off_autoload();
            let loaded_atoms = cs.loaded_module_atoms();
            let paths = cs.dynamic_code_paths();
            let mut entries: Vec<(u32, LoadOrigin)> = Vec::new();
            for ma in loaded_atoms {
                let Some(name) = atoms.resolve(ma) else {
                    continue;
                };
                if is_preloaded_module_name(&name) {
                    continue;
                }
                if let Some(origin) = cs.load_origin(ma) {
                    entries.push((ma, origin));
                    continue;
                }
                let beam_rel = format!("{name}.beam");
                let resolved_path = paths
                    .iter()
                    .find_map(|dir| {
                        let cand = if dir.is_empty() || dir == "." {
                            beam_rel.clone()
                        } else {
                            format!("{}/{beam_rel}", dir.trim_end_matches('/'))
                        };
                        if cs.stat_virtual_file(&cand).is_some()
                            || std::path::Path::new(&cand).is_file()
                        {
                            Some(cand)
                        } else {
                            None
                        }
                    })
                    .unwrap_or(beam_rel);
                entries.push((ma, LoadOrigin::File(resolved_path)));
            }
            let mut list = RawWord::nil();
            for (ma, origin) in entries.into_iter().rev() {
                env.saved_words.push(list);
                let path_w = match origin {
                    LoadOrigin::File(path) => alloc_charlist_gc(env, &path),
                    LoadOrigin::Marker(marker) => RawWord::atom(marker),
                    LoadOrigin::IntList(ints) => alloc_int_list_gc(env, &ints),
                };
                let tup = alloc_tuple_gc(env, &[RawWord::atom(ma), path_w]);
                let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                list = alloc_cons_gc(env, tup, prev);
            }
            Some(Ok(list))
        }
        ("net_kernel", "dflag_unicode_io", 1) => {
            if !eval_type_test(env.heap, TypeTestKind::Pid, env.regs[0]) {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            }
            Some(Ok(RawWord::atom(ATOM_TRUE)))
        }
        ("io", "printable_range", 0) => {
            use dreamvm_resources::vm_settings::{PrintableRange, with_current_or_fallback};
            let range = with_current_or_fallback(|settings| settings.printable_range());
            let a = atoms.intern(match range {
                PrintableRange::Unicode => "unicode",
                PrintableRange::Latin1 => "latin1",
            });
            Some(Ok(RawWord::atom(a)))
        }
        // OTP `beam_bif_load.c` `code_get_debug_info_1`: `badarg` for a non-atom or
        // an unloaded module, `none` without a debug table, and `[]` for a debug
        // table when debugger support (`+D`) is off, which is the only mode here.
        // An embedded VM that boots no `code_server` (the host runtime without kernel,
        // or its boot driver before kernel) still answers `code:ensure_loaded/1`.
        ("code", "ensure_loaded", 1) => {
            // A non-atom falls through to `code.erl`, whose `is_atom/1` guard owns the
            // `function_clause` and its frame.
            let m_atom = env.regs[0].as_atom()?;
            if m_atom == env.module.name_atom || cs.get_active(m_atom).is_some() {
                let mod_tag = RawWord::atom(atoms.intern("module"));
                return Some(Ok(alloc_tuple_gc(env, &[mod_tag, RawWord::atom(m_atom)])));
            }
            if cs.has_autoload_candidate(m_atom) {
                *env.pc = pc as u32;
                *env.reductions_left = 0;
                *reds = 0;
                return Some(Err(Err(TurnOutcome {
                    kind: dreamvm_core_actor::TurnKind::Trap,
                    payload: dreamvm_core_code::pack_autoload_trap_payload(m_atom),
                })));
            }
            if atoms.resolve(m_atom).is_some_and(|s| {
                is_preloaded_module_name(&s) || is_pure_native_bif_module(Some(cs), m_atom, &s)
            }) {
                let mod_tag = RawWord::atom(atoms.intern("module"));
                return Some(Ok(alloc_tuple_gc(env, &[mod_tag, RawWord::atom(m_atom)])));
            }
            let reason = if cs.on_load_failed(m_atom) {
                "on_load_failure"
            } else {
                "nofile"
            };
            let reason = RawWord::atom(atoms.intern(reason));
            Some(Ok(alloc_tuple_gc(
                env,
                &[RawWord::atom(ATOM_ERROR), reason],
            )))
        }
        // `code:load_binary(Mod, File, Bin)` as `erlang:load_module(Mod, Bin)`.
        ("code", "load_binary", 3) => Some(eval_load_binary_bif(env, pc, reds, true)),
        ("code", "root_dir" | "lib_dir", 0) => {
            let root = cs
                .get_init_arg("root")
                .and_then(|v| v.into_iter().next())
                .and_then(|g| g.into_iter().next())
                .unwrap_or_else(|| "/".to_owned());
            let dir = if fname == "lib_dir" {
                format!("{}/lib", root.trim_end_matches('/'))
            } else {
                root
            };
            Some(Ok(alloc_charlist_gc(env, &dir)))
        }
        ("code", "lib_dir" | "priv_dir", 1) => {
            let Some(app_atom) = env.regs[0].as_atom() else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let app_name = atoms.resolve(app_atom).unwrap_or_default();
            let versioned_prefix = format!("{app_name}-");
            let found = cs.dynamic_code_paths().into_iter().find_map(|p| {
                let norm = p.trim_end_matches('/');
                let parent = norm.strip_suffix("/ebin")?;
                let (_, dir_name) = parent.rsplit_once('/')?;
                if dir_name == app_name || dir_name.starts_with(&versioned_prefix) {
                    Some(parent.to_owned())
                } else {
                    None
                }
            });
            let base = found.or_else(|| {
                if app_name == "elixir" {
                    cs.get_init_arg("elixir_root")
                        .and_then(|v| v.into_iter().next())
                        .and_then(|g| g.into_iter().next())
                        .map(|r| format!("{}/elixir", r.trim_end_matches('/')))
                } else {
                    None
                }
            });
            if let Some(dir) = base {
                let out = if fname == "priv_dir" {
                    format!("{dir}/priv")
                } else {
                    dir
                };
                Some(Ok(alloc_charlist_gc(env, &out)))
            } else {
                let bad_name = RawWord::atom(atoms.intern("bad_name"));
                Some(Ok(alloc_tuple_gc(
                    env,
                    &[RawWord::atom(ATOM_ERROR), bad_name],
                )))
            }
        }
        // OTP `beam_bif_load.c` `code_get_debug_info_1`: `badarg` for a non-atom or
        // an unloaded module, `none` without a debug table, and otherwise the items
        // an instrumented `debug_line` located, `[]` for a module loaded without
        // line-breakpoint instrumentation.
        ("code", "get_debug_info", 1) => {
            // `Some(Some(list))` for a debug table, `Some(None)` for none.
            let loaded_debug = env.regs[0].as_atom().and_then(|m_atom| {
                let listing = |m: &dreamvm_core_code::CodeModule| {
                    m.has_debug_table.then_some(m.debug_info_lit)
                };
                if let Some(module) = cs.get_active(m_atom) {
                    Some(listing(module))
                } else if m_atom == env.module.name_atom {
                    Some(listing(env.module))
                } else {
                    atoms
                        .resolve(m_atom)
                        .is_some_and(|s| {
                            is_preloaded_module_name(&s)
                                || is_pure_native_bif_module(Some(cs), m_atom, &s)
                        })
                        .then_some(None)
                }
            });
            match loaded_debug {
                None => {
                    let arg0 = env.regs[0];
                    *reds = reds.saturating_sub(1);
                    Some(Err(raise_bif_error_frames(
                        env,
                        pc,
                        *reds,
                        RawWord::atom(ATOM_BADARG),
                        (atoms.intern("code"), atoms.intern("get_debug_info")),
                        &[arg0],
                        Some("erl_kernel_errors"),
                        None,
                        is_tail,
                    )))
                }
                Some(Some(listing)) => Some(Ok(listing)),
                Some(None) => Some(Ok(RawWord::atom(atoms.intern("none")))),
            }
        }
        ("code", "coverage_support", 0) => Some(Ok(RawWord::atom(ATOM_TRUE))),
        ("code", "get_coverage_mode", 0) => {
            let mode = cs.coverage_mode();
            Some(Ok(RawWord::atom(atoms.intern(mode.as_atom_str()))))
        }
        ("code", "set_coverage_mode", 1) => {
            let arg0 = env.regs[0];
            let parsed = arg0
                .as_atom()
                .and_then(|a| atoms.resolve(a))
                .and_then(|s| dreamvm_core_code::CoverageMode::from_atom_str(&s));
            let Some(new_mode) = parsed else {
                *reds = reds.saturating_sub(1);
                return Some(Err(raise_bif_error_frames(
                    env,
                    pc,
                    *reds,
                    RawWord::atom(ATOM_BADARG),
                    (atoms.intern("code"), atoms.intern("set_coverage_mode")),
                    &[arg0],
                    Some("erl_kernel_errors"),
                    None,
                    is_tail,
                )));
            };
            let prev = cs.set_coverage_mode(new_mode);
            Some(Ok(RawWord::atom(atoms.intern(prev.as_atom_str()))))
        }
        ("code", "get_coverage_mode" | "reset_coverage", 1) => {
            let arg0 = env.regs[0];
            let loaded_cov = arg0.as_atom().and_then(|m_atom| {
                if !cs.is_sandbox_trusted()
                    && !cs.is_module_allowed_for_introspection(atoms, m_atom)
                {
                    return None;
                }
                if let Some(module) = cs.get_active(m_atom) {
                    Some(module.coverage.clone())
                } else if m_atom == env.module.name_atom {
                    Some(env.module.coverage.clone())
                } else {
                    atoms
                        .resolve(m_atom)
                        .is_some_and(|s| {
                            is_preloaded_module_name(&s)
                                || is_pure_native_bif_module(Some(cs), m_atom, &s)
                        })
                        .then_some(None)
                }
            });
            if fname == "get_coverage_mode" {
                match loaded_cov {
                    Some(Some(cov)) => {
                        Some(Ok(RawWord::atom(atoms.intern(cov.mode.as_atom_str()))))
                    }
                    Some(None) => Some(Ok(RawWord::atom(atoms.intern("none")))),
                    None => {
                        *reds = reds.saturating_sub(1);
                        Some(Err(raise_bif_error_frames(
                            env,
                            pc,
                            *reds,
                            RawWord::atom(ATOM_BADARG),
                            (atoms.intern("code"), atoms.intern("get_coverage_mode")),
                            &[arg0],
                            Some("erl_kernel_errors"),
                            None,
                            is_tail,
                        )))
                    }
                }
            } else {
                match loaded_cov {
                    Some(Some(cov)) => {
                        cov.reset();
                        Some(Ok(RawWord::atom(dreamvm_core_word::ATOM_OK)))
                    }
                    Some(None) | None => {
                        *reds = reds.saturating_sub(1);
                        Some(Err(raise_bif_error_frames(
                            env,
                            pc,
                            *reds,
                            RawWord::atom(ATOM_BADARG),
                            (atoms.intern("code"), atoms.intern("reset_coverage")),
                            &[arg0],
                            Some("erl_kernel_errors"),
                            None,
                            is_tail,
                        )))
                    }
                }
            }
        }
        ("code", "get_coverage", 2) => {
            use dreamvm_core_code::CoverageMode;
            let level_w = env.regs[0];
            let mod_w = env.regs[1];
            let raise_bad = |env: &mut InterpTurnEnv<'_, '_>, reds: &mut u32| {
                *reds = reds.saturating_sub(1);
                Some(Err(raise_bif_error_frames(
                    env,
                    pc,
                    *reds,
                    RawWord::atom(ATOM_BADARG),
                    (atoms.intern("code"), atoms.intern("get_coverage")),
                    &[level_w, mod_w],
                    Some("erl_kernel_errors"),
                    None,
                    is_tail,
                )))
            };
            let level_str = level_w.as_atom().and_then(|a| atoms.resolve(a));
            let Some(cov) = mod_w.as_atom().and_then(|m_atom| {
                if !cs.is_sandbox_trusted()
                    && !cs.is_module_allowed_for_introspection(atoms, m_atom)
                {
                    return None;
                }
                if let Some(module) = cs.get_active(m_atom) {
                    module.coverage.clone()
                } else if m_atom == env.module.name_atom {
                    env.module.coverage.clone()
                } else {
                    None
                }
            }) else {
                return raise_bad(env, reds);
            };
            match (level_str.as_deref(), cov.mode) {
                (
                    Some("function"),
                    CoverageMode::Function
                    | CoverageMode::FunctionCounters
                    | CoverageMode::Line
                    | CoverageMode::LineCounters,
                ) => {
                    let is_cnt = cov.mode.is_function_counters();
                    let is_line = cov.mode.is_line_mode();
                    let mut list = RawWord::nil();
                    for (idx, &(fa, ar)) in cov.func_entries.iter().enumerate().rev() {
                        let val_w = if is_line {
                            let hit = cov
                                .func_line_ranges
                                .get(idx)
                                .and_then(|&(start, len)| {
                                    cov.func_line_slots
                                        .get(start as usize..(start + len) as usize)
                                })
                                .is_some_and(|slots| {
                                    slots.iter().any(|&s| {
                                        cov.line_counters.get(s as usize).is_some_and(|c| {
                                            c.load(core::sync::atomic::Ordering::Relaxed) != 0
                                        })
                                    })
                                });
                            bool_word(hit)
                        } else {
                            let raw_c = cov
                                .func_counters
                                .get(idx)
                                .map_or(0, |c| c.load(core::sync::atomic::Ordering::Relaxed));
                            if is_cnt {
                                let clamped = raw_c.min(dreamvm_core_word::SMALL_MAX as u64) as i64;
                                RawWord::small(clamped)
                            } else {
                                bool_word(raw_c != 0)
                            }
                        };
                        env.saved_words.push(list);
                        let fa_tup = alloc_tuple_gc(
                            env,
                            &[RawWord::atom(fa), RawWord::small(i64::from(ar))],
                        );
                        let item_tup = alloc_tuple_gc(env, &[fa_tup, val_w]);
                        let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
                        list = alloc_cons_gc(env, item_tup, tail);
                    }
                    Some(Ok(list))
                }
                (Some("line"), CoverageMode::Line | CoverageMode::LineCounters) => {
                    let is_cnt = cov.mode.is_line_counters();
                    let mut list = RawWord::nil();
                    for (&(line_no, _), cnt_slot) in
                        cov.line_entries.iter().zip(cov.line_counters.iter()).rev()
                    {
                        let raw_c = cnt_slot.load(core::sync::atomic::Ordering::Relaxed);
                        let val_w = if is_cnt {
                            let clamped = raw_c.min(dreamvm_core_word::SMALL_MAX as u64) as i64;
                            RawWord::small(clamped)
                        } else {
                            bool_word(raw_c != 0)
                        };
                        env.saved_words.push(list);
                        let item_tup =
                            alloc_tuple_gc(env, &[RawWord::small(i64::from(line_no)), val_w]);
                        let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
                        list = alloc_cons_gc(env, item_tup, tail);
                    }
                    Some(Ok(list))
                }
                (Some("cover_id_line"), CoverageMode::LineCounters) => {
                    let mut list = RawWord::nil();
                    for (&(_, cover_id), cnt_slot) in
                        cov.line_entries.iter().zip(cov.line_counters.iter()).rev()
                    {
                        let raw_c = cnt_slot.load(core::sync::atomic::Ordering::Relaxed);
                        let clamped = raw_c.min(dreamvm_core_word::SMALL_MAX as u64) as i64;
                        let val_w = RawWord::small(clamped);
                        env.saved_words.push(list);
                        let item_tup =
                            alloc_tuple_gc(env, &[RawWord::small(i64::from(cover_id)), val_w]);
                        let tail = env.saved_words.pop().unwrap_or(RawWord::nil());
                        list = alloc_cons_gc(env, item_tup, tail);
                    }
                    Some(Ok(list))
                }
                _ => raise_bad(env, reds),
            }
        }
        ("code", "get_mode", 0) => Some(Ok(RawWord::atom(atoms.intern("interactive")))),
        ("code", "all_loaded", 0) => {
            let mut mod_atoms = cs.modules_with_code();
            for &pre in dreamvm_core_code::OTP_PRELOADED_MODULES {
                let a = atoms.intern(pre);
                if !mod_atoms.contains(&a) {
                    mod_atoms.push(a);
                }
            }
            if !cs.is_sandbox_trusted() {
                mod_atoms.retain(|&ma| cs.is_module_allowed_for_introspection(atoms, ma));
            }
            let preloaded_atom = RawWord::atom(atoms.intern("preloaded"));
            let mut list = RawWord::nil();
            for ma in mod_atoms.into_iter().rev() {
                let name = atoms.resolve(ma).unwrap_or_default();
                let loc = if is_preloaded_module_name(&name) {
                    preloaded_atom
                } else {
                    env.saved_words.push(list);
                    let path_w = alloc_charlist_gc(env, &format!("{name}.beam"));
                    list = env.saved_words.pop().unwrap_or(RawWord::nil());
                    path_w
                };
                env.saved_words.push(list);
                let tup = alloc_tuple_gc(env, &[RawWord::atom(ma), loc]);
                let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                list = alloc_cons_gc(env, tup, prev);
            }
            Some(Ok(list))
        }
        // Without OTP's `application_controller` an application is only ever recorded as
        // started: loading one succeeds and records nothing, and the status queries below
        // report no applications.
        ("application", "load", 1 | 2) => Some(Ok(RawWord::atom(dreamvm_core_word::ATOM_OK))),
        ("application", "get_env", 2 | 3) => {
            let (Some(app_a), Some(key_a)) = (env.regs[0].as_atom(), env.regs[1].as_atom()) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let default_w = if arity == 3 {
                env.regs[2]
            } else {
                RawWord::atom(ATOM_UNDEFINED)
            };
            env.saved_words.push(default_w);
            let lookup_key = alloc_tuple_gc(env, &[RawWord::atom(app_a), RawWord::atom(key_a)]);
            let got = env.heap.with_heap_mut(|h| cs.app_env.get(h, lookup_key));
            let def_restored = env.saved_words.pop().unwrap_or(default_w);
            match got {
                Some((Some(mut val_w), ov)) => {
                    if let Some(ov_ref) = ov {
                        env.saved_words.push(val_w);
                        gc_turn_roots(env, Some(&ov_ref), 0);
                        val_w = env.saved_words.pop().unwrap_or(val_w);
                    }
                    if arity == 2 {
                        Some(Ok(alloc_tuple_gc(
                            env,
                            &[RawWord::atom(dreamvm_core_word::ATOM_OK), val_w],
                        )))
                    } else {
                        Some(Ok(val_w))
                    }
                }
                _ => {
                    if atoms.resolve(app_a).as_deref() == Some("crypto")
                        && atoms.resolve(key_a).as_deref() == Some("fips_mode")
                    {
                        let f_val = RawWord::atom(ATOM_FALSE);
                        if arity == 2 {
                            return Some(Ok(alloc_tuple_gc(
                                env,
                                &[RawWord::atom(dreamvm_core_word::ATOM_OK), f_val],
                            )));
                        }
                        return Some(Ok(f_val));
                    }
                    if arity == 2 {
                        Some(Ok(RawWord::atom(ATOM_UNDEFINED)))
                    } else {
                        Some(Ok(def_restored))
                    }
                }
            }
        }
        ("application", "set_env", 3 | 4) => {
            let (Some(app_a), Some(key_a)) = (env.regs[0].as_atom(), env.regs[1].as_atom()) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let val_w = env.regs[2];
            env.saved_words.push(val_w);
            let lookup_key = alloc_tuple_gc(env, &[RawWord::atom(app_a), RawWord::atom(key_a)]);
            let val_restored = env.saved_words.pop().unwrap_or(val_w);
            let res = env
                .heap
                .with_heap_mut(|h| cs.app_env.put(h, lookup_key, val_restored));
            if let Some((_, Some(ov_ref))) = res {
                gc_turn_roots(env, Some(&ov_ref), 0);
            }
            Some(Ok(RawWord::atom(dreamvm_core_word::ATOM_OK)))
        }
        ("application", "unset_env", 2 | 3) => {
            let (Some(app_a), Some(key_a)) = (env.regs[0].as_atom(), env.regs[1].as_atom()) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let lookup_key = alloc_tuple_gc(env, &[RawWord::atom(app_a), RawWord::atom(key_a)]);
            let res = env.heap.with_heap_mut(|h| cs.app_env.erase(h, lookup_key));
            if let Some((_, Some(ov_ref))) = res {
                gc_turn_roots(env, Some(&ov_ref), 0);
            }
            Some(Ok(RawWord::atom(dreamvm_core_word::ATOM_OK)))
        }
        ("application", "get_all_env", 1) => {
            let Some(app_a) = env.regs[0].as_atom() else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let Some((mut all_list, ov)) = env.heap.with_heap_mut(|h| cs.app_env.get_all(h)) else {
                return Some(Ok(RawWord::nil()));
            };
            if let Some(ov_ref) = ov {
                env.saved_words.push(all_list);
                gc_turn_roots(env, Some(&ov_ref), 0);
                all_list = env.saved_words.pop().unwrap_or(all_list);
            }
            let items = unpack_proper_list(env.heap, all_list).unwrap_or_default();
            let mut filtered: Vec<(RawWord, RawWord)> = Vec::new();
            for pair_w in items {
                let kv = env
                    .heap
                    .with_turn_read(pair_w, |r, bw| {
                        if r.tuple_arity(bw)? != 2 {
                            return None;
                        }
                        let outer_k = r.tuple_element_1based(bw, 1)?;
                        let v = r.tuple_element_1based(bw, 2)?.raw();
                        if r.tuple_arity(outer_k)? != 2 {
                            return None;
                        }
                        let k_app = r.tuple_element_1based(outer_k, 1)?.raw().as_atom()?;
                        let k_name = r.tuple_element_1based(outer_k, 2)?.raw();
                        (k_app == app_a).then_some((k_name, v))
                    })
                    .flatten();
                if let Some(pair) = kv {
                    filtered.push(pair);
                }
            }
            let base = env.saved_words.len();
            for &(k, v) in &filtered {
                env.saved_words.push(k);
                env.saved_words.push(v);
            }
            let mut out = RawWord::nil();
            for i in (0..filtered.len()).rev() {
                env.saved_words.push(out);
                let k = env.saved_words[base + i * 2];
                let v = env.saved_words[base + i * 2 + 1];
                let tup = alloc_tuple_gc(env, &[k, v]);
                let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                out = alloc_cons_gc(env, tup, prev);
            }
            env.saved_words.truncate(base);
            Some(Ok(out))
        }
        ("application", "start" | "ensure_started", 1 | 2) => {
            if let Some(app_a) = env.regs[0].as_atom() {
                let _ = cs.mark_app_started(app_a);
            }
            Some(Ok(RawWord::atom(dreamvm_core_word::ATOM_OK)))
        }
        ("application", "ensure_all_started", 1 | 2) => {
            if let Some(app_a) = env.regs[0].as_atom() {
                let _ = cs.mark_app_started(app_a);
            } else if let Some(items) = unpack_proper_list(env.heap, env.regs[0]) {
                for w in items {
                    if let Some(app_a) = w.as_atom() {
                        let _ = cs.mark_app_started(app_a);
                    }
                }
            }
            Some(Ok(alloc_tuple_gc(
                env,
                &[RawWord::atom(dreamvm_core_word::ATOM_OK), RawWord::nil()],
            )))
        }
        ("application", "get_key", 1 | 2) => {
            let key_w = env.regs[usize::from(arity - 1)];
            if key_w.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("modules") {
                return Some(Ok(alloc_tuple_gc(
                    env,
                    &[RawWord::atom(dreamvm_core_word::ATOM_OK), RawWord::nil()],
                )));
            }
            Some(Ok(RawWord::atom(ATOM_UNDEFINED)))
        }
        ("application", "loaded_applications" | "which_applications", 0 | 1) => {
            Some(Ok(RawWord::nil()))
        }
        ("file", "native_name_encoding", 0) => Some(Ok(RawWord::atom(atoms.intern("utf8")))),
        ("file", "get_cwd", 0) => match std::env::current_dir() {
            Ok(p) => {
                let s_w = alloc_charlist_gc(env, &p.to_string_lossy());
                Some(Ok(alloc_tuple_gc(
                    env,
                    &[RawWord::atom(dreamvm_core_word::ATOM_OK), s_w],
                )))
            }
            Err(_) => {
                let enoent = RawWord::atom(atoms.intern("enoent"));
                Some(Ok(alloc_tuple_gc(
                    env,
                    &[RawWord::atom(ATOM_ERROR), enoent],
                )))
            }
        },
        ("file" | "prim_file", "read_file", 1 | 2) => {
            let Some(path) = decode_filename_string(env.heap, Some(atoms), env.regs[0]) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            if let Some(vbytes) = cs.read_virtual_file(&path) {
                return match alloc_binary_gc(env, &vbytes) {
                    Ok(bin_w) => Some(Ok(alloc_tuple_gc(
                        env,
                        &[RawWord::atom(dreamvm_core_word::ATOM_OK), bin_w],
                    ))),
                    Err(out) => Some(Err(Err(out))),
                };
            }
            match std::fs::read(&path) {
                Ok(bytes) => match alloc_binary_gc(env, &bytes) {
                    Ok(bin_w) => Some(Ok(alloc_tuple_gc(
                        env,
                        &[RawWord::atom(dreamvm_core_word::ATOM_OK), bin_w],
                    ))),
                    Err(out) => Some(Err(Err(out))),
                },
                Err(err) => {
                    let code = match err.kind() {
                        std::io::ErrorKind::NotFound => "enoent",
                        std::io::ErrorKind::PermissionDenied => "eacces",
                        std::io::ErrorKind::IsADirectory => "eisdir",
                        _ => "eio",
                    };
                    let err_atom = RawWord::atom(atoms.intern(code));
                    Some(Ok(alloc_tuple_gc(
                        env,
                        &[RawWord::atom(ATOM_ERROR), err_atom],
                    )))
                }
            }
        }
        ("file" | "prim_file", "write_file", 2 | 3) => {
            let (Some(path), Some(bytes)) = (
                decode_filename_string(env.heap, Some(atoms), env.regs[0]),
                collect_iodata_turn(env.heap, env.regs[1]),
            ) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            match std::fs::write(&path, &bytes) {
                Ok(()) => Some(Ok(RawWord::atom(dreamvm_core_word::ATOM_OK))),
                Err(err) => {
                    let code = match err.kind() {
                        std::io::ErrorKind::NotFound => "enoent",
                        std::io::ErrorKind::PermissionDenied => "eacces",
                        std::io::ErrorKind::IsADirectory => "eisdir",
                        _ => "eio",
                    };
                    let err_atom = RawWord::atom(atoms.intern(code));
                    Some(Ok(alloc_tuple_gc(
                        env,
                        &[RawWord::atom(ATOM_ERROR), err_atom],
                    )))
                }
            }
        }
        ("prim_file", "internal_name2native", 1) => {
            let Some(path) = decode_filename_string(env.heap, Some(atoms), env.regs[0]) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let mut nul_bytes = path.into_bytes();
            nul_bytes.push(0);
            match alloc_binary_gc(env, &nul_bytes) {
                Ok(bin_w) => Some(Ok(bin_w)),
                Err(out) => Some(Err(Err(out))),
            }
        }
        ("prim_file", "internal_native2name", 1) => {
            let Some(mut bytes) = read_binary_bytes_turn(env.heap, env.regs[0]) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            if bytes.last() == Some(&0) {
                bytes.pop();
            }
            let s = String::from_utf8_lossy(&bytes);
            Some(Ok(alloc_charlist_gc(env, &s)))
        }
        ("file" | "prim_file", "open", 2) => {
            let Some(path) = decode_filename_string(env.heap, Some(atoms), env.regs[0]) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            if cs.read_virtual_file(&path).is_none() && !std::path::Path::new(&path).exists() {
                let enoent = RawWord::atom(atoms.intern("enoent"));
                return Some(Ok(alloc_tuple_gc(
                    env,
                    &[RawWord::atom(ATOM_ERROR), enoent],
                )));
            }
            let enotsup = RawWord::atom(atoms.intern("enotsup"));
            Some(Ok(alloc_tuple_gc(
                env,
                &[RawWord::atom(ATOM_ERROR), enotsup],
            )))
        }
        ("file" | "prim_file", "list_dir" | "list_dir_all", 1) => {
            let Some(path) = decode_filename_string(env.heap, Some(atoms), env.regs[0]) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            if let Some((_, true, _)) = cs.stat_virtual_file(&path) {
                return Some(Ok(alloc_tuple_gc(
                    env,
                    &[RawWord::atom(dreamvm_core_word::ATOM_OK), RawWord::nil()],
                )));
            }
            match std::fs::read_dir(&path) {
                Ok(rd) => {
                    let mut names = Vec::new();
                    for entry in rd.flatten() {
                        names.push(entry.file_name().to_string_lossy().into_owned());
                    }
                    let mut list = RawWord::nil();
                    for name in names.iter().rev() {
                        env.saved_words.push(list);
                        let s_w = alloc_charlist_gc(env, name);
                        let prev = env.saved_words.pop().unwrap_or(RawWord::nil());
                        list = alloc_cons_gc(env, s_w, prev);
                    }
                    Some(Ok(alloc_tuple_gc(
                        env,
                        &[RawWord::atom(dreamvm_core_word::ATOM_OK), list],
                    )))
                }
                Err(err) => {
                    let code = match err.kind() {
                        std::io::ErrorKind::NotFound => "enoent",
                        std::io::ErrorKind::PermissionDenied => "eacces",
                        _ => "eio",
                    };
                    let err_atom = RawWord::atom(atoms.intern(code));
                    Some(Ok(alloc_tuple_gc(
                        env,
                        &[RawWord::atom(ATOM_ERROR), err_atom],
                    )))
                }
            }
        }
        ("file" | "prim_file", "delete" | "make_dir" | "del_dir", 1) => {
            let Some(path) = decode_filename_string(env.heap, Some(atoms), env.regs[0]) else {
                return Some(Err(raise_beam_error(
                    env,
                    pc,
                    *reds,
                    ATOM_ERROR,
                    RawWord::atom(ATOM_BADARG),
                )));
            };
            let res = match fname {
                "delete" => std::fs::remove_file(&path),
                "make_dir" => std::fs::create_dir(&path),
                _ => std::fs::remove_dir(&path),
            };
            match res {
                Ok(()) => Some(Ok(RawWord::atom(dreamvm_core_word::ATOM_OK))),
                Err(err) => {
                    let code = match err.kind() {
                        std::io::ErrorKind::NotFound => "enoent",
                        std::io::ErrorKind::AlreadyExists => "eexist",
                        std::io::ErrorKind::PermissionDenied => "eacces",
                        _ => "eio",
                    };
                    let err_atom = RawWord::atom(atoms.intern(code));
                    Some(Ok(alloc_tuple_gc(
                        env,
                        &[RawWord::atom(ATOM_ERROR), err_atom],
                    )))
                }
            }
        }
        _ => None,
    }
}

/// `erts_internal:term_to_string/1,2`: the `%.*T` rendering of `args_raw[0]` as a byte
/// list. The limit is `undefined` (`/1`) or a small integer above 1 and below `INT_MAX`
/// (`bif.c`).
fn eval_term_to_string(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    args_raw: &[RawWord],
) -> Result<RawWord, (BifErr, RawWord)> {
    let badarg = (BifErr::BadArg, RawWord::nil());
    let limit = args_raw
        .get(1)
        .copied()
        .unwrap_or(RawWord::atom(ATOM_UNDEFINED));
    let precision = match limit.as_small() {
        Some(limit) if limit > 1 && limit < i64::from(i32::MAX) => limit,
        None if limit.as_atom() == Some(ATOM_UNDEFINED) => i64::from(i32::MAX),
        _ => return Err(badarg),
    };
    let bytes = render_in_turn(env, atoms, args_raw[0], precision).map_err(|_| badarg)?;
    Ok(alloc_byte_list_gc(env, &bytes))
}

/// `erlang:display/1` (`bif.c` `display_1`): `erts_printf("%.*T\n", INT_MAX, Term)` on
/// standard output. ERTS on Unix writes a CR before each LF it prints there
/// (`erts_printf_add_cr_to_stdout`, set in `erts_sys_pre_init`), and it ignores the
/// write's result, so a closed stream still returns `true`.
fn eval_display(
    env: &mut InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    term: RawWord,
) -> Result<RawWord, (BifErr, RawWord)> {
    use std::io::Write as _;
    let text = render_in_turn(env, atoms, term, i64::from(i32::MAX))
        .map_err(|_| (BifErr::BadArg, RawWord::nil()))?;
    let mut line = Vec::with_capacity(text.len() + 2);
    for byte in text.into_iter().chain(*b"\n") {
        if byte == b'\n' && cfg!(unix) {
            line.push(b'\r');
        }
        line.push(byte);
    }
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(&line).and_then(|()| stdout.flush());
    Ok(RawWord::atom(ATOM_TRUE))
}

/// `term` printed by the ERTS `%T` printer under `precision`, with this turn's node table
/// and loaded modules supplying remote channels and local fun entries.
fn render_in_turn(
    env: &InterpTurnEnv<'_, '_>,
    atoms: &AtomTable,
    term: RawWord,
    precision: i64,
) -> Result<Vec<u8>, dreamvm_core_heap::term_printer::Unprintable> {
    let host = TurnPrinterHost {
        code_server: env.code_server,
        module: env.module,
        atoms,
    };
    env.heap
        .with_turn_read(term, |read, _| {
            dreamvm_core_heap::term_printer::render_term(
                read,
                atoms,
                Some(&host),
                term,
                precision,
                None,
            )
        })
        .unwrap_or(Err(dreamvm_core_heap::term_printer::Unprintable))
}

/// What `%T` needs from the running VM: remote-node channels and local fun entries.
struct TurnPrinterHost<'e> {
    code_server: Option<&'e CodeServer>,
    module: &'e CodeModule,
    atoms: &'e AtomTable,
}

impl dreamvm_core_heap::term_printer::TermPrinterHost for TurnPrinterHost<'_> {
    fn external_identity(&self, words: &[RawWord]) -> Option<String> {
        dreamvm_core_heap::term_printer::external_identity_text(
            &self.code_server?.nodes,
            self.atoms,
            words,
        )
    }

    fn local_fun(
        &self,
        flags: u8,
        packed: u64,
    ) -> Option<dreamvm_core_heap::term_printer::LocalFunIdentity> {
        // A purged generation's fun still prints its entry.
        let target = local_fun_code(self.code_server, self.module, flags, packed)?;
        let lambda = target.lambdas().get((packed >> 32) as usize)?;
        Some(dreamvm_core_heap::term_printer::LocalFunIdentity {
            module_atom: target.module(),
            old_index: lambda.old_index as i32,
            old_uniq: lambda.old_uniq as i32,
        })
    }
}

/// Whether signals sent to `pid` wait in its signal queue. `loop_rec` at the end of
/// the message queue yields so the scheduler takes them in first, as OTP's receive
/// does before it gives up on an empty queue (`erts_proc_sig_receive_helper`). A
/// message a port delivered during the caller's own `port_control/3` is then seen by
/// an `after 0` that follows.
pub fn has_unreceived_signals(
    kctx: Option<&crate::cluster::KernelTurnCtx<'_>>,
    pid: RawWord,
) -> bool {
    kctx.and_then(|k| k.dir.slot_for_pid(pid))
        .is_some_and(|slot| slot.has_pending_signals())
}

/// An atom as ERTS `%T` prints it (`erl_printf_term.c`): bare when it starts with a Latin-1
/// lowercase letter and continues with Latin-1 alphanumerics or `_`, otherwise quoted.
pub(crate) fn erts_print_atom(name: &str) -> String {
    let lower =
        |c: char| c.is_ascii_lowercase() || ('\u{df}'..='\u{ff}').contains(&c) && c != '\u{f7}';
    let upper =
        |c: char| c.is_ascii_uppercase() || ('\u{c0}'..='\u{de}').contains(&c) && c != '\u{d7}';
    let mut chars = name.chars();
    let bare = chars.next().is_some_and(lower)
        && chars.all(|c| c.is_ascii_digit() || lower(c) || upper(c) || c == '_');
    if bare {
        return name.to_owned();
    }
    let mut out = String::from("'");
    for c in name.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{8}' => out.push_str("\\b"),
            '\u{b}' => out.push_str("\\v"),
            c if (c as u32) < 32 || (128..=159).contains(&(c as u32)) => {
                out.push_str(&format!("\\{:03o}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_actor::{LocalTimerWheel, MailboxQueue, XRegFile};
    use dreamvm_core_code::{BsGeneralDesc, BsGeneralOp, CodeModule, Insn, NO_FAIL_PC, Op16};
    use dreamvm_core_heap::binary::alloc_binary_raw;
    use dreamvm_core_heap::bs_match::bs_start_match_raw;
    use dreamvm_core_heap::{Code, OriginAlloc, RegionOwner};
    use dreamvm_core_word::AtomTable;

    #[test]
    fn a_parked_map_sort_keeps_its_words_where_a_collection_finds_them() {
        use dreamvm_core_actor::ParkedBif;
        use dreamvm_core_bif::yielding::{CoreYieldStep, CoreYieldingBif, LiveExports};
        use dreamvm_core_heap::ProcWordVec;
        use dreamvm_etf::core_wire::{CoreTermEncoder, CoreTermToBinaryOpts};

        const KEYS: i64 = 5_000;
        let atoms = AtomTable::with_bootstrap();
        let mut owner = RegionOwner::with_capacity(1 << 18, 64);
        let (map, overflow) = owner
            .with_heap_mut(|heap| {
                // Dead, so the first collection moves everything after it.
                let _ = heap.alloc_tuple2(RawWord::small(1), RawWord::small(2));
                let pairs: Vec<_> = (0..KEYS)
                    .map(|i| {
                        let i = (i * 7_919) % KEYS;
                        let key = heap.alloc_tuple2(RawWord::small(0), RawWord::small(i));
                        (key, RawWord::small(i))
                    })
                    .collect();
                dreamvm_core_heap::hamt::alloc_hamt_from_pairs(heap, Some(&atoms), &pairs)
            })
            .expect("heap");
        assert!(overflow.is_none());

        let opts = CoreTermToBinaryOpts {
            deterministic: true,
            ..Default::default()
        };
        let work: Box<dyn CoreYieldingBif> = Box::new(YieldingTermToBinary {
            encoder: CoreTermEncoder::new(map, opts, false).expect("options"),
            iovec: false,
            nodes: std::sync::Arc::default(),
            local_id: dreamvm_core_heap::etf_wire::VmIdentity::new(&atoms, "t2b@localhost", 1),
        });
        let mut parked = ParkedBif {
            work: Box::new(ParkedSlices(work)),
            args: ProcWordVec::new_in(OriginAlloc::new()),
            roots: ProcWordVec::new_in(OriginAlloc::new()),
            mfa: (0, 0, 2),
            trap_mfa: (0, 0, 2),
            call_pc: 0,
            is_tail: false,
            charges_return: false,
            collect_first: false,
        };
        let live = LiveExports {
            active: &|_, _, _| false,
            make_stub: &|_, _, _| {},
            local_funs: None,
            local_fun_encoder: None,
        };
        let (mut pauses, mut most_held) = (0, 0);
        let binary = loop {
            let ParkedBif { work, roots, .. } = &mut parked;
            let work: &mut dyn core::any::Any = &mut **work;
            let ParkedSlices(work) = work.downcast_mut().expect("ParkedSlices");
            let (step, _) = owner
                .with_bif_ctx(|ctx| {
                    let mut resources = dreamvm_core_heap::cold_resources::ColdResourceTable::new();
                    work.step_with_exports(ctx, &atoms, &mut resources, roots, 20, live)
                })
                .expect("ctx");
            assert!(roots.is_empty(), "a slice copies no words out");
            match step {
                CoreYieldStep::BudgetExhausted { .. } => pauses += 1,
                CoreYieldStep::Complete { result, .. } => break result,
                _ => panic!("the encoding must complete, after {pauses} pauses"),
            }
            let mut held = 0usize;
            let visit = |relocate: &mut dyn FnMut(&mut RawWord)| {
                parked.visit_roots(&mut |word| {
                    held += 1;
                    relocate(word);
                });
            };
            if pauses % 2 == 1 {
                owner.collect_minor_visit(None, 1 << 10, visit);
            } else {
                owner.collect_full_visit(None, 1 << 10, false, visit);
            }
            most_held = most_held.max(held);
        };
        assert!(pauses > 20, "{pauses}");
        assert!(
            most_held >= 2 * KEYS as usize,
            "the sort itself must have been collected: {most_held}"
        );

        let mut want = vec![131, 116];
        want.extend((KEYS as u32).to_be_bytes());
        for i in 0..KEYS as u32 {
            let int = match u8::try_from(i) {
                Ok(byte) => vec![97, byte],
                Err(_) => [&[98], &i.to_be_bytes()[..]].concat(),
            };
            want.extend([104, 2, 97, 0]);
            want.extend([&int[..], &int].concat());
        }
        let got = owner
            .with_turn_read(binary, |read, _| {
                dreamvm_core_heap::etf_wire::read_bitstring(read, binary)
                    .map(|(bytes, _)| bytes.into_owned())
            })
            .flatten()
            .expect("a binary");
        assert!(got[..] == want[..]);
    }

    #[test]
    fn a_yielding_bif_over_quota_raises_with_its_arguments_intact() {
        use dreamvm_core_bif::yielding::{CoreYieldStep, CoreYieldingBif};
        use dreamvm_core_heap::ProcWordVec;
        use dreamvm_core_heap::cold_resources::ColdResourceTable;
        use dreamvm_core_heap::quota::{
            IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
        };

        /// Completes with a binary no quota check stopped.
        struct BigResult;
        impl CoreYieldingBif for BigResult {
            fn step(
                &mut self,
                ctx: &mut dreamvm_core_bif::BifCtx<'_>,
                _: &AtomTable,
                _: &mut ColdResourceTable,
                _: &mut ProcWordVec,
                _: u32,
            ) -> CoreYieldStep {
                CoreYieldStep::Complete {
                    result: alloc_binary_raw(&mut ctx.heap, &[7; 100_000]),
                    reductions: 1,
                }
            }
        }

        let atoms = AtomTable::with_bootstrap();
        let module = CodeModule::new(1, &[Insn::ret(0)], [], &[], 0);
        let mut heap = RegionOwner::with_capacity(256, 0);
        let mut args = ProcWordVec::new_in(OriginAlloc::new());
        let ((), overflow) = heap
            .with_heap_mut(|h| {
                // Dead words around the arguments, so each sweep moves them.
                let dead = |h: &mut dreamvm_core_heap::region::HeapMut<'_>| {
                    let _ = h.alloc_tuple2(RawWord::small(-1), RawWord::small(-2));
                };
                dead(h);
                args.push(h.alloc_tuple2(RawWord::small(11), RawWord::small(12)));
                dead(h);
                args.push(h.alloc_cons(RawWord::small(13), RawWord::nil()));
            })
            .expect("heap");
        assert!(overflow.is_none());
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; NUM_F_REGS];
        let mut gc_reds = 0u32;
        let mut mailbox = MailboxQueue::new();
        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut active_mod_id = 0u32;
        let mut call_frames = Vec::new_in(OriginAlloc::new());
        let mut catch_frames = Vec::new_in(OriginAlloc::new());
        let mut saved_words = Vec::new_in(OriginAlloc::new());
        let mut cold_suspended = None;
        let mut pc = 0u32;
        let mut reductions_left = 4000u32;
        let mut msg_head = 0u32;
        let mut save_cursor = 0u32;
        let mut y_mark = 0usize;
        let mut ic_table = [];
        let mut env = InterpTurnEnv {
            raising_bif: None,
            self_pid: RawWord::pid(1, 1),
            regs: xregs.regs(),
            x_window: 16,
            fregs: &mut fregs,
            heap: &mut heap,
            gc_reductions: &mut gc_reds,
            mailbox: &mut mailbox,
            timer_wheel: &mut wheel,
            outbox: &mut outbox,
            module: &module,
            active_mod_id: &mut active_mod_id,
            code_server: None,
            atoms: Some(&atoms),
            call_frames: &mut call_frames,
            catch_frames: &mut catch_frames,
            saved_words: &mut saved_words,
            cold_suspended: &mut cold_suspended,
            pc: &mut pc,
            reductions_left: &mut reductions_left,
            msg_head: &mut msg_head,
            save_cursor: &mut save_cursor,
            young_stack_watermark: &mut y_mark,
            ic_table: &mut ic_table,
        };
        let bif = Box::new(YieldingBif {
            work: Box::new(BigResult),
            args,
            roots: ProcWordVec::new_in(OriginAlloc::new()),
        });
        let mfa = (atoms.intern("erlang"), atoms.intern("term_to_binary"), 2u8);
        // Raises `system_limit` when exhausted.
        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_binary_bytes: 1_000,
            ..IsolateMemoryQuota::unlimited()
        });
        let outcome = with_isolate_quota(Some(&quota), || {
            let mut reds = 4000;
            park_or_finish_yielding_bif(&mut env, 0, &mut reds, mfa, false, bif, None)
        })
        .expect_err("uncaught");
        assert_eq!(outcome.payload as u32, FAULT_UNCAUGHT_EXCEPTION);
        assert_eq!(env.regs[0].as_atom(), Some(ATOM_ERROR));
        let system_limit = RawWord::atom(atoms.intern("system_limit"));
        assert_eq!(env.regs[1], system_limit);
        assert!(env.saved_words.is_empty());
        assert_eq!(quota.binary_live_bytes(), 0, "the result was collected");

        // `[{erlang, term_to_binary, [{11, 12}, [13]], _} | _]`
        let trace = env.regs[2];
        env.heap
            .with_turn_read(trace, |read, trace| {
                let small = |word: dreamvm_core_word::BrandWord<'_>| word.as_small();
                let (frame, _) = read.as_cons(trace).expect("a frame");
                let field = |at| read.tuple_element_1based(frame, at).expect("field");
                assert_eq!(field(1).as_atom(), Some(mfa.0));
                assert_eq!(field(2).as_atom(), Some(mfa.1));
                let (tuple, rest) = read.as_cons(field(3)).expect("first argument");
                let (list, rest) = read.as_cons(rest).expect("second argument");
                assert!(rest.raw().is_nil());
                let elem = |at| read.tuple_element_1based(tuple, at).and_then(small);
                assert_eq!((elem(1), elem(2)), (Some(11), Some(12)));
                let (head, tail) = read.as_cons(list).expect("a list");
                assert_eq!(small(head), Some(13));
                assert!(tail.raw().is_nil());
            })
            .expect("turn read");
    }

    fn make_env_and_run_bs_int(
        bytes: &[u8],
        bit_off: u64,
        nbits: usize,
        signed: bool,
        little: bool,
        fail_pc: u32,
    ) -> Result<RawWord, (u32, RawWord)> {
        let atoms = AtomTable::with_bootstrap();
        let mut module = CodeModule::new(1, &[Insn::ret(0), Insn::ret(0)], [], &[], 0);
        let mut bs_gens: Vec<BsGeneralDesc, OriginAlloc<Code>> = Vec::new_in(OriginAlloc::new());
        bs_gens.push(BsGeneralDesc {
            fail_pc,
            op: BsGeneralOp::Int {
                ctx: Op16::x_reg(0),
                size_units: Op16::x_reg(1),
                unit: 1,
                signed,
                little,
                dst: Reg16::x(2),
            },
        });
        module.bs_generals = bs_gens.into_boxed_slice();
        let mut heap = RegionOwner::with_capacity(256, 0);
        let bin_w = heap
            .with_heap_mut(|h| alloc_binary_raw(h, bytes))
            .expect("alloc binary")
            .0;
        let mctx = heap
            .with_heap_mut(|h| bs_start_match_raw(h, bin_w))
            .expect("alloc mctx")
            .0
            .expect("start match");
        if bit_off != 0 {
            let _ = write_mctx_bit_offset(&mut heap, mctx, bit_off);
        }
        let mut xregs = XRegFile::new();
        xregs.regs()[0] = mctx;
        xregs.regs()[1] = RawWord::small(nbits as i64);
        let mut fregs = [0.0f64; NUM_F_REGS];
        let mut gc_reds = 0u32;
        let mut mailbox = MailboxQueue::new();
        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut active_mod_id = 0u32;
        let mut call_frames = Vec::new_in(OriginAlloc::new());
        let mut catch_frames = Vec::new_in(OriginAlloc::new());
        let mut saved_words = Vec::new_in(OriginAlloc::new());
        let mut cold_suspended = None;
        let mut pc = 0u32;
        let mut reds = 4000u32;
        let mut msg_head = 0u32;
        let mut save_cursor = 0u32;
        let mut y_mark = 0usize;
        let mut ic_table = [];
        let mut env = InterpTurnEnv {
            raising_bif: None,
            self_pid: RawWord::pid(1, 1),
            regs: xregs.regs(),
            x_window: 16,
            fregs: &mut fregs,
            heap: &mut heap,
            gc_reductions: &mut gc_reds,
            mailbox: &mut mailbox,
            timer_wheel: &mut wheel,
            outbox: &mut outbox,
            module: &module,
            active_mod_id: &mut active_mod_id,
            code_server: None,
            atoms: Some(&atoms),
            call_frames: &mut call_frames,
            catch_frames: &mut catch_frames,
            saved_words: &mut saved_words,
            cold_suspended: &mut cold_suspended,
            pc: &mut pc,
            reductions_left: &mut reds,
            msg_head: &mut msg_head,
            save_cursor: &mut save_cursor,
            young_stack_watermark: &mut y_mark,
            ic_table: &mut ic_table,
        };
        match exec_beam_bs_general(&mut env, 0, 4000, 0) {
            Ok(1) => Ok(env.regs[2]),
            Ok(other_pc) => Err((0, RawWord::small(other_pc as i64))),
            Err(outcome) => {
                assert_eq!(outcome.kind, dreamvm_core_actor::TurnKind::Fault);
                assert_eq!(outcome.payload as u32, FAULT_UNCAUGHT_EXCEPTION);
                Err((env.regs[0].as_atom().unwrap_or(0), env.regs[1]))
            }
        }
    }

    #[test]
    fn bs_get_integer_enforces_bigint_arity_limit_and_handles_leading_fill() {
        let atoms = AtomTable::with_bootstrap();
        let sys_lim = atoms.intern("system_limit");
        let over_bytes = BS_MAX_BIGINT_BITS / 8 + 1;

        // 1. Oversized non-zero unsigned big-endian with NO_FAIL_PC raises `system_limit`.
        let mut big_msb = vec![0u8; over_bytes];
        big_msb[0] = 0x80;
        let err = make_env_and_run_bs_int(
            &big_msb,
            0,
            BS_MAX_BIGINT_BITS + 1,
            false,
            false,
            NO_FAIL_PC,
        )
        .unwrap_err();
        assert_eq!(err.0, ATOM_ERROR);
        assert_eq!(err.1, RawWord::atom(sys_lim));

        // 2. Oversized non-zero unsigned with explicit fail_pc jumps to fail_pc (OTP match semantics).
        let jumped = make_env_and_run_bs_int(&big_msb, 0, BS_MAX_BIGINT_BITS + 1, false, false, 77)
            .unwrap_err();
        assert_eq!(jumped, (0, RawWord::small(77)));

        // 3. Oversized non-zero little-endian unsigned raises `system_limit`.
        let mut little_msb = vec![0u8; over_bytes];
        little_msb[over_bytes - 1] = 0x80;
        let err_le = make_env_and_run_bs_int(
            &little_msb,
            0,
            BS_MAX_BIGINT_BITS + 1,
            false,
            true,
            NO_FAIL_PC,
        )
        .unwrap_err();
        assert_eq!(err_le.1, RawWord::atom(sys_lim));

        // 4. Signed `-2^BS_MAX_BIGINT_BITS` (`1` followed by `BS_MAX_BIGINT_BITS` zeros) overflows;
        //    `-(2^BS_MAX_BIGINT_BITS - 1)` (`1`, zeros, trailing `1`) fits.
        let err_neg =
            make_env_and_run_bs_int(&big_msb, 0, BS_MAX_BIGINT_BITS + 1, true, false, NO_FAIL_PC)
                .unwrap_err();
        assert_eq!(err_neg.1, RawWord::atom(sys_lim));

        let mut neg_fits = vec![0u8; over_bytes];
        neg_fits[0] = 0x80;
        neg_fits[over_bytes - 1] = 0x80; // bit at `BS_MAX_BIGINT_BITS` (LSB of the `BS_MAX_BIGINT_BITS + 1`-bit field)
        let ok_neg = make_env_and_run_bs_int(
            &neg_fits,
            0,
            BS_MAX_BIGINT_BITS + 1,
            true,
            false,
            NO_FAIL_PC,
        );
        assert!(ok_neg.is_ok(), "-(2^MAX_BIGINT_BITS - 1) must fit");

        // 5. Exact max unsigned (`BS_MAX_BIGINT_BITS`) fits.
        let mut exact_max = vec![0u8; BS_MAX_BIGINT_BITS / 8];
        exact_max[0] = 0x80;
        assert!(
            make_env_and_run_bs_int(&exact_max, 0, BS_MAX_BIGINT_BITS, false, false, NO_FAIL_PC)
                .is_ok()
        );

        // 6. Oversized all-zero unsigned and all-one signed succeed as `0` and `-1`.
        let many_zeros = vec![0u8; over_bytes + 64];
        assert_eq!(
            make_env_and_run_bs_int(
                &many_zeros,
                0,
                (over_bytes + 64) * 8,
                false,
                false,
                NO_FAIL_PC
            ),
            Ok(RawWord::small(0))
        );
        let many_ones = vec![0xFFu8; over_bytes + 64];
        assert_eq!(
            make_env_and_run_bs_int(
                &many_ones,
                0,
                (over_bytes + 64) * 8,
                true,
                false,
                NO_FAIL_PC
            ),
            Ok(RawWord::small(-1))
        );
    }

    #[test]
    fn a_trusted_vm_classifies_all_loaded_as_a_beam_call_not_a_boot_bif() {
        let atoms = AtomTable::with_bootstrap();
        let cs = CodeServer::new();
        let (code, all_loaded) = (atoms.intern("code"), atoms.intern("all_loaded"));
        assert!(
            !is_native_bif_mfa_with_cs(Some(&atoms), Some(&cs), code, all_loaded, 0),
            "the boot handler declines a trusted VM, so the call is ordinary BEAM"
        );
        assert!(
            is_native_bif_mfa_with_cs(Some(&atoms), None, code, all_loaded, 0),
            "without a code server the boot handler answers"
        );
    }

    #[test]
    fn a_warm_dynamic_code_call_follows_the_code_server_not_the_application_controller() {
        let atoms = AtomTable::with_bootstrap();
        let cs = CodeServer::new();
        let (code, ensure_loaded) = (atoms.intern("code"), atoms.intern("ensure_loaded"));
        let module = CodeModule::new_ext_call_trampoline(code, ensure_loaded, 1);
        let ext = module.ext_calls[0];
        module.bif_ics[0].store_raw_state(dreamvm_core_code::BIF_IC_NOT_FOUND);

        assert!(is_ext_call_native_bif(
            &module,
            &ext,
            Some(&atoms),
            Some(&cs)
        ));
        cs.hand_off_autoload();
        assert!(
            !is_ext_call_native_bif(&module, &ext, Some(&atoms), Some(&cs)),
            "a running code_server owns code:ensure_loaded/1"
        );
    }

    #[test]
    fn execute_beam_mfa_rejects_arity_above_u8_max() {
        let atoms = AtomTable::with_bootstrap();
        let mod_a = atoms.intern("mfa_arity_guard_mod");
        let fun_a = atoms.intern("zero");
        let mut module =
            CodeModule::new(mod_a, &[Insn::load_small(0, 42), Insn::ret(0)], [], &[], 0);
        module.exports.insert((fun_a, 0), 0);
        let mut cs = CodeServer::new();
        let _ = cs.register_module(module);

        assert!(matches!(
            execute_beam_mfa(&cs, &atoms, "mfa_arity_guard_mod", "zero", &[], 64, 0),
            Some(BeamExecResult::Ok { value, .. }) if value == RawWord::small(42)
        ));
        let args_256 = vec![RawWord::small(1); 256];
        assert!(
            execute_beam_mfa(&cs, &atoms, "mfa_arity_guard_mod", "zero", &args_256, 64, 0)
                .is_none(),
            "256 args must not wrap to arity 0"
        );
    }
}
