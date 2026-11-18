//! Execution helpers for lowered OTP 29 `.beam` instructions (`0x40..=0x9F`) in `run_turn`,
//! keeping the fast dispatch loop in `interp.rs` compact and readable.

use core::cmp::Ordering;
use core::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

static NEXT_LOCAL_REF_ID: AtomicU64 = AtomicU64::new(1);

use dreamvm_core_actor::{Actor, LocalTimerWheel, TurnOutcome, TurnOutcomeView};
use dreamvm_core_bif::{BifErr, CoreBifEnv, CoreBifRegistry, RegionOwnerBifExt};
use dreamvm_core_code::{
    BS_START_PC24_NO_FAIL, BS_START_PC24_RESUME, BifIC, BifSiteDesc, BsCreateSegOp, BsGeneralOp,
    CALL_FRAME_BEAM_MARKER, CLOSURE_FLAG_HAS_MOD_ID, CallFrame, CodeModule, CodeServer,
    ExportLookup, FAULT_BAD_BS_MATCH, FAULT_BAD_INSN, FAULT_UNCAUGHT_EXCEPTION, MapOpDesc,
    NO_FAIL_PC, NUM_F_REGS, NUM_X_REGS, Op16, Opcode, Reg16, TypeTestKind,
};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::bigint::{
    bigint_abs, bigint_add, bigint_band, bigint_bnot, bigint_bor, bigint_bsl, bigint_bsr,
    bigint_bxor, bigint_div, bigint_mul, bigint_neg, bigint_rem, bigint_sub, bigint_to_f64,
    from_sign_and_limbs, from_u64,
};
use dreamvm_core_heap::binary::{alloc_writable_bin_raw, sub_bitstring_slice_raw};
use dreamvm_core_heap::bs_create::{
    BsCreateErrKind, BsCreateSeg, MAX_BS_CREATE_BYTES, bs_create_bin_ret,
};
use dreamvm_core_heap::bs_match::{
    bs_get_binary_bytes_raw, bs_get_u8_raw, bs_get_u16_be_raw, bs_get_u32_be_raw,
    bs_start_match_raw,
};
use dreamvm_core_heap::compare::{beam_cmp_with_atom_table, beam_eq_arith, beam_eq_exact};
use dreamvm_core_heap::flatmap::{MAX_FLATMAP_ARITY, alloc_flatmap_with_descriptor_raw};
use dreamvm_core_heap::hamt::{
    alloc_empty_hamt_raw, hamt_get_in_heap, hamt_insert_raw, map_put_raw,
};
use dreamvm_core_heap::region::{HeapErr, compute_key_tuple_flags};
use dreamvm_core_heap::term_cmp::{collect_map_pairs, map_get_general, map_key_cmp, term_eq_exact};
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_BADARITH, ATOM_BADARITY, ATOM_BADFUN, ATOM_BADKEY, ATOM_BADMAP, ATOM_ERROR,
    ATOM_EXIT, ATOM_EXIT_UPPER, ATOM_FALSE, ATOM_THROW, ATOM_TRUE, ATOM_UNDEF, AtomTable,
    BrandWord, CLOSURE_FLAG_EXT_FUN, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE, HDR_FLATMAP,
    HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_KEY_TUPLE, HDR_LOCAL_REF, HDR_REFC_BIN,
    HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SMALL_MAX, SMALL_MIN, SPACE_YOUNG, TAG_BOXED,
    TAG_CONS, TAG_MASK, TAG_SMALL, TAG_TUPLE,
};

use crate::cluster::{KernelTurnCtx, try_eval_kernel_bif};
use crate::interp::{InterpTurnEnv, gc_turn_roots, run_turn};

#[inline(always)]
pub fn read_op16(
    regs: &[RawWord; NUM_X_REGS],
    saved_words: &[RawWord],
    module: &CodeModule,
    op: Op16,
) -> RawWord {
    match op.kind() {
        Op16::KIND_X => regs[(op.payload_u16() as usize) & (NUM_X_REGS - 1)],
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
    regs: &mut [RawWord; NUM_X_REGS],
    saved_words: &mut [RawWord],
    dst: Reg16,
    val: RawWord,
) {
    if !dst.is_y() {
        let idx = dst.index();
        if let Some(slot) = regs.get_mut(idx) {
            *slot = val;
        }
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
pub fn read_reg16(regs: &[RawWord; NUM_X_REGS], saved_words: &[RawWord], reg: Reg16) -> RawWord {
    if !reg.is_y() {
        regs.get(reg.index()).copied().unwrap_or(RawWord::nil())
    } else {
        let len = saved_words.len();
        len.checked_sub(1 + reg.index())
            .and_then(|pos| saved_words.get(pos).copied())
            .unwrap_or(RawWord::nil())
    }
}

pub fn eval_type_test(heap: &RegionOwner, kind: TypeTestKind, val: RawWord) -> bool {
    match kind {
        TypeTestKind::Atom => val.is_atom(),
        TypeTestKind::Boolean => {
            val == RawWord::atom(ATOM_TRUE) || val == RawWord::atom(ATOM_FALSE)
        }
        TypeTestKind::Pid => val.as_pid().is_some(),
        TypeTestKind::Port => val.as_port().is_some(),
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
                    TypeTestKind::Reference => sub == HDR_LOCAL_REF,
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
        } else {
            let packed = s.get(idx + 1).map(|w| w.0).unwrap_or(0);
            let lam_idx = (packed >> 32) as usize;
            let def_mod = if (flags & CLOSURE_FLAG_HAS_MOD_ID) != 0 {
                let mod_id = packed as u32;
                code_server.and_then(|cs| cs.get_by_id(mod_id))
            } else {
                let def_mod_atom = packed as u32;
                if def_mod_atom == module.name_atom {
                    Some(module)
                } else {
                    code_server
                        .and_then(|cs| cs.get_active(def_mod_atom))
                        .map(|a| a.as_ref())
                }
            };
            def_mod
                .and_then(|m| m.lambdas.get(lam_idx))
                .is_some_and(|l| (l.arity as i64) == expected_arity)
        }
    })
    .unwrap_or(false)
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
fn system_limit_atom(env: &InterpTurnEnv<'_, '_>) -> u32 {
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
            }
            Ok(val)
        }
        Err(HeapErr::SystemLimit) => {
            if let Some(ov) = overflow {
                gc_turn_roots(env, Some(&ov), 0);
            }
            Err(sys_lim)
        }
        Err(_) => {
            if let Some(ov) = overflow {
                gc_turn_roots(env, Some(&ov), 0);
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
            Opcode::BBsr => return eval_small_bsr(a, b),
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

fn eval_small_bsr(a: i64, shift: i64) -> Result<RawWord, u32> {
    if shift < 0 {
        let Some(lsh) = shift.checked_neg() else {
            return Err(ATOM_BADARITH);
        };
        if let Some(w) = try_eval_small_bsl_fast(a, lsh) {
            return Ok(w);
        }
        return Err(ATOM_BADARITH);
    }
    if shift >= 61 {
        return Ok(RawWord::small(if a < 0 { -1 } else { 0 }));
    }
    Ok(RawWord::small(a >> (shift as u32)))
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

/// Resolves `(mod_atom, fun_atom, arity)` through `16 B` `BifIC` (`O(1)` atomic load on hit)
/// into `CoreBifRegistry`'s zero-`dyn` static function pointer table (`CORE_BIF_TABLE`).
pub fn try_eval_core_bif_ic(
    env: &mut InterpTurnEnv<'_, '_>,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
    args_raw: &[RawWord],
    bif_ic: Option<&BifIC>,
) -> Option<Result<RawWord, (BifErr, RawWord)>> {
    let atoms = env.atoms?;
    // OTP 29 `beam_ssa_bsm` passes live `HDR_MATCH_CTX` (`t_bs_matchable`) directly to
    // `byte_size/1`, `bit_size/1`, `is_binary/1`, and `is_bitstring/1` without `bs_get_tail`!
    if arity == 1
        && let Some(&arg0) = args_raw.first()
        && let Some((_, bit_off, bit_lim)) = read_mctx_fields(env.heap, arg0)
        && atoms.resolve(mod_atom).as_deref() == Some("erlang")
        && let Some(fname) = atoms.resolve(fun_atom)
    {
        let rem_bits = bit_lim.saturating_sub(bit_off);
        match fname.as_str() {
            "byte_size" => return Some(Ok(RawWord::small(((rem_bits + 7) >> 3) as i64))),
            "bit_size" => return Some(Ok(RawWord::small(rem_bits as i64))),
            "is_bitstring" => return Some(Ok(RawWord::atom(ATOM_TRUE))),
            "is_binary" => {
                let b = if (rem_bits & 7) == 0 {
                    ATOM_TRUE
                } else {
                    ATOM_FALSE
                };
                return Some(Ok(RawWord::atom(b)));
            }
            _ => {}
        }
    }
    let slot = if let Some(ic) = bif_ic {
        match ic.probe_slot() {
            Some(cached) => cached?,
            None => {
                let resolved = CoreBifRegistry::resolve_atoms(atoms, mod_atom, fun_atom, arity);
                ic.populate_slot(resolved);
                resolved?
            }
        }
    } else {
        CoreBifRegistry::resolve_atoms(atoms, mod_atom, fun_atom, arity)?
    };

    let empty_ets;
    let ets_ref: &dreamvm_core_heap::ets::EtsRegistry = match env.code_server {
        Some(cs) => &cs.ets,
        None => {
            empty_ets = dreamvm_core_heap::ets::EtsRegistry::new();
            &empty_ets
        }
    };
    let self_pid = env.self_pid;
    let (res, overflow) = env.heap.with_bif_ctx(|ctx| {
        let mut bif_args = [dreamvm_core_bif::BifVal::nil(); NUM_X_REGS];
        let n = args_raw.len().min(NUM_X_REGS);
        for i in 0..n {
            bif_args[i] = ctx.brand_raw(args_raw[i]);
        }
        let mut cenv = CoreBifEnv {
            ctx,
            self_pid,
            atoms,
            ets: ets_ref,
            bad_culprit: RawWord::nil(),
        };
        let ret = CoreBifRegistry::call(slot, &mut cenv, &bif_args[..n]);
        match ret.into_result() {
            Ok(v) => Ok(v.raw()),
            Err(e) => Err((e, cenv.bad_culprit)),
        }
    })?;

    match res {
        Ok(mut val) => {
            if let Some(ov) = overflow {
                env.saved_words.push(val);
                gc_turn_roots(env, Some(&ov), 0);
                val = env.saved_words.pop().unwrap_or(val);
            }
            Some(Ok(val))
        }
        Err((err, mut culprit)) => {
            if let Some(ov) = overflow {
                env.saved_words.push(culprit);
                gc_turn_roots(env, Some(&ov), 0);
                culprit = env.saved_words.pop().unwrap_or(culprit);
            }
            Some(Err((err, culprit)))
        }
    }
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

/// Evaluates `BBifCall` (`bif0..3` / `gc_bif1..3`) for Erlang guard & core BIFs.
pub fn eval_bif_site(
    env: &mut InterpTurnEnv<'_, '_>,
    site: &BifSiteDesc,
) -> Result<RawWord, RawWord> {
    eval_bif_site_with_kernel(env, site, None)
}

pub fn eval_bif_site_with_kernel(
    env: &mut InterpTurnEnv<'_, '_>,
    site: &BifSiteDesc,
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<RawWord, RawWord> {
    let mut args_buf = [RawWord::nil(); 3];
    let arity_u = (site.arity as usize).min(3);
    for (i, slot) in args_buf.iter_mut().enumerate().take(arity_u) {
        *slot = read_op16(env.regs, env.saved_words, env.module, site.args[i]);
    }
    let bif_ic = env.module.bif_ics.get(site.bif_ic_idx as usize);
    if let Some(core_res) = try_eval_core_bif_ic(
        env,
        site.mod_atom,
        site.fun_atom,
        site.arity,
        &args_buf[..arity_u],
        bif_ic,
    ) {
        return match core_res {
            Ok(val) => Ok(val),
            Err((err, culprit)) => {
                if site.fail_pc != NO_FAIL_PC {
                    Err(RawWord::atom(ATOM_BADARG))
                } else {
                    Err(bif_err_to_reason_word(env, err, culprit))
                }
            }
        };
    }

    let mod_str = env.atoms.and_then(|t| t.resolve(site.mod_atom));
    let fun_str = env.atoms.and_then(|t| t.resolve(site.fun_atom));
    let (Some(m_name), Some(f_name)) = (mod_str.as_deref(), fun_str.as_deref()) else {
        return Err(RawWord::atom(ATOM_BADARG));
    };
    if m_name != "erlang" {
        return Err(RawWord::atom(ATOM_UNDEF));
    }

    if f_name == "is_process_alive"
        && site.arity == 1
        && let Some(kc) = kctx
    {
        return if args_buf[0].as_pid().is_some() {
            Ok(bool_word(kc.dir.is_alive(args_buf[0])))
        } else {
            Err(RawWord::atom(ATOM_BADARG))
        };
    }

    eval_erlang_op_bif(env, f_name, site.arity, args_buf[0], args_buf[1]).map_err(RawWord::atom)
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
            let ref_id = NEXT_LOCAL_REF_ID.fetch_add(1, AtomicOrdering::Relaxed);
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
                _ => {
                    // OTP `round/1`: half away from zero!
                    if f >= 0.0 {
                        (f + 0.5).floor()
                    } else {
                        (f - 0.5).ceil()
                    }
                }
            };
            const TWO_POW_60: f64 = 1_152_921_504_606_846_976.0;
            if v >= (SMALL_MIN as f64) && v < TWO_POW_60 {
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
            let count = env
                .heap
                .with_turn_read(a0, |read, _| collect_map_pairs(read, a0).len())
                .unwrap_or(0);
            Ok(RawWord::small(count as i64))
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
        ("=:=", 2) => Ok(bool_word(eq_exact(env.heap, a0, a1))),
        ("=/=", 2) => Ok(bool_word(!eq_exact(env.heap, a0, a1))),
        ("==", 2) => Ok(bool_word(eq_arith(env.heap, a0, a1))),
        ("/=", 2) => Ok(bool_word(!eq_arith(env.heap, a0, a1))),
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
        _ => Err(ATOM_UNDEF),
    }
}

#[inline(always)]
pub fn bool_word(b: bool) -> RawWord {
    RawWord::atom(if b { ATOM_TRUE } else { ATOM_FALSE })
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

pub fn eq_exact(heap: &RegionOwner, a: RawWord, b: RawWord) -> bool {
    if a == b {
        return true;
    }
    if !a.is_direct_ptr() || !b.is_direct_ptr() {
        return false;
    }
    heap.with_turn_read(RawWord::nil(), |read, _| beam_eq_exact(*read, a, b))
        .unwrap_or(false)
}

pub fn eq_arith(heap: &RegionOwner, a: RawWord, b: RawWord) -> bool {
    if a == b {
        return true;
    }
    heap.with_turn_read(RawWord::nil(), |read, _| beam_eq_arith(*read, a, b))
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
        beam_cmp_with_atom_table(*read, atoms, a, b, false)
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
    // Root `reason` (and `existing_trace`) in `saved_words` across stacktrace heap allocation!
    let saved_mark = env.saved_words.len();
    env.saved_words.push(reason);
    if let Some(t) = existing_trace {
        env.saved_words.push(t);
    }
    let raw_trace = if existing_trace.is_some() {
        let t_reloc = env.saved_words.pop().unwrap_or(RawWord::nil());
        wrap_raw_trace_if_needed(env, class_atom, t_reloc)
    } else {
        build_raw_trace_tuple(env, pc, class_atom)
    };
    let reason = env.saved_words.pop().unwrap_or(reason);
    debug_assert_eq!(env.saved_words.len(), saved_mark);

    if let Some(cf) = env.catch_frames.last().copied() {
        env.call_frames.truncate(cf.call_depth as usize);
        env.saved_words.truncate(cf.y_stack_depth as usize);
        if cf.mod_id != *env.active_mod_id
            && let Some(cs) = env.code_server
            && let Some(handler_mod) = cs.get_by_id(cf.mod_id)
        {
            env.module = handler_mod;
            *env.active_mod_id = cf.mod_id;
        }
        env.regs[0] = RawWord::NON_VALUE;
        env.regs[1] = reason;
        env.regs[2] = raw_trace;
        env.regs[3] = RawWord::atom(class_atom);
        Ok(cf.handler_pc as usize)
    } else {
        let frames_list = extract_symbolic_trace(env.heap, raw_trace);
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
    raise_or_unwind(env, pc, reds, class_atom, reason, None)
}

fn build_raw_trace_tuple(env: &mut InterpTurnEnv<'_, '_>, pc: usize, class_atom: u32) -> RawWord {
    let mut mfas: Vec<(u32, u32, u8)> = Vec::with_capacity(8);
    if let Some(f) = env.module.function_containing_pc(pc as u32) {
        mfas.push((env.module.name_atom, f.fun_atom, f.arity));
    }
    for frame in env.call_frames.iter().rev().take(7) {
        if frame.ret_dst == CALL_FRAME_BEAM_MARKER {
            let caller_mod = env
                .code_server
                .and_then(|cs| cs.get_by_id(frame.caller_mod_id))
                .unwrap_or(env.module);
            if let Some(f) = caller_mod.function_containing_pc(frame.ret_pc.saturating_sub(1)) {
                mfas.push((caller_mod.name_atom, f.fun_atom, f.arity));
            }
        }
    }

    // Save `reason` callers may hold in regs/saved_words across any GC triggered here.
    let mut list = RawWord::nil();
    for &(m, f, a) in mfas.iter().rev() {
        let base = env.saved_words.len();
        env.saved_words.push(list);
        let entry = alloc_tuple_gc(
            env,
            &[
                RawWord::atom(m),
                RawWord::atom(f),
                RawWord::small(a as i64),
                RawWord::nil(),
            ],
        );
        let prev_list = env.saved_words.pop().unwrap_or(RawWord::nil());
        debug_assert_eq!(env.saved_words.len(), base);
        list = alloc_cons_gc(env, entry, prev_list);
    }
    alloc_tuple_gc(env, &[RawWord::CATCH_VAL, RawWord::atom(class_atom), list])
}

fn wrap_raw_trace_if_needed(
    env: &mut InterpTurnEnv<'_, '_>,
    class_atom: u32,
    trace: RawWord,
) -> RawWord {
    let is_wrapped = env
        .heap
        .with_turn_read(trace, |read, bw| {
            read.tuple_element_1based(bw, 1)
                .is_some_and(|w| w.raw() == RawWord::CATCH_VAL)
        })
        .unwrap_or(false);
    if is_wrapped {
        let frames = extract_symbolic_trace(env.heap, trace);
        alloc_tuple_gc(
            env,
            &[RawWord::CATCH_VAL, RawWord::atom(class_atom), frames],
        )
    } else {
        alloc_tuple_gc(env, &[RawWord::CATCH_VAL, RawWord::atom(class_atom), trace])
    }
}

pub fn extract_symbolic_trace(heap: &RegionOwner, raw_trace: RawWord) -> RawWord {
    if raw_trace.is_nil() || raw_trace.tag() == TAG_CONS {
        return raw_trace;
    }
    heap.with_turn_read(raw_trace, |read, bw| {
        if read.tuple_element_1based(bw, 1)?.raw() == RawWord::CATCH_VAL {
            Some(read.tuple_element_1based(bw, 3)?.raw())
        } else {
            None
        }
    })
    .flatten()
    .unwrap_or(RawWord::nil())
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
                let frames = extract_symbolic_trace(env.heap, raw_trace);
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
            (*env.active_mod_id as u64) | ((desc.lambda_idx as u64) << 32),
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
    if fun_word.tag() != TAG_BOXED {
        let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
        return raise_beam_error(env, pc, *reds, ATOM_ERROR, reason).map(Some);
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
        return raise_beam_error(env, pc, *reds, ATOM_ERROR, reason).map(Some);
    };

    if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
        let ext_arity = env_words.first().and_then(|w| w.as_small()).unwrap_or(-1);
        if ext_arity != (call_arity as i64) {
            env.saved_words.push(fun_word);
            let args_list = build_args_list(env, call_arity as usize);
            let fw = env.saved_words.pop().unwrap_or(fun_word);
            let inner = alloc_tuple_gc(env, &[fw, args_list]);
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADARITY), inner]);
            return raise_beam_error(env, pc, *reds, ATOM_ERROR, reason).map(Some);
        }
        let mod_atom = (packed >> 32) as u32;
        let fun_atom = packed as u32;
        return dispatch_mfa_dynamic_with_kernel(
            env, pc, reds, mod_atom, fun_atom, call_arity, is_tail, kctx,
        );
    }

    let lam_idx = (packed >> 32) as usize;
    if (flags & CLOSURE_FLAG_HAS_MOD_ID) != 0 {
        let mod_id = packed as u32;
        let Some(target_mod) = env.code_server.and_then(|cs| cs.get_by_id(mod_id)) else {
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
            return raise_beam_error(env, pc, *reds, ATOM_ERROR, reason).map(Some);
        };
        let Some(&lam) = target_mod.lambdas.get(lam_idx) else {
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
            return raise_beam_error(env, pc, *reds, ATOM_ERROR, reason).map(Some);
        };
        if lam.arity != call_arity {
            env.saved_words.push(fun_word);
            let args_list = build_args_list(env, call_arity as usize);
            let fw = env.saved_words.pop().unwrap_or(fun_word);
            let inner = alloc_tuple_gc(env, &[fw, args_list]);
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADARITY), inner]);
            return raise_beam_error(env, pc, *reds, ATOM_ERROR, reason).map(Some);
        }
        let arity_u = call_arity as usize;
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
        if mod_id != *env.active_mod_id {
            env.module = target_mod;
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
        return raise_beam_error(env, pc, *reds, ATOM_ERROR, RawWord::atom(ATOM_UNDEF)).map(Some);
    };
    let Some(&lam) = target_mod.lambdas.get(lam_idx) else {
        let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADFUN), fun_word]);
        return raise_beam_error(env, pc, *reds, ATOM_ERROR, reason).map(Some);
    };
    if lam.arity != call_arity {
        env.saved_words.push(fun_word);
        let args_list = build_args_list(env, call_arity as usize);
        let fw = env.saved_words.pop().unwrap_or(fun_word);
        let inner = alloc_tuple_gc(env, &[fw, args_list]);
        let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADARITY), inner]);
        return raise_beam_error(env, pc, *reds, ATOM_ERROR, reason).map(Some);
    }

    let arity_u = call_arity as usize;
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
    if target_mod_id != *env.active_mod_id {
        env.module = target_mod;
        *env.active_mod_id = target_mod_id;
    }
    *reds = reds.saturating_sub(1);
    Ok(Some(lam.entry_pc as usize))
}

#[inline]
fn finish_bif_call_return(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    val: RawWord,
    is_tail: bool,
) -> Result<Option<usize>, TurnOutcome> {
    env.regs[0] = val;
    if is_tail {
        if let Some(frame) = env.call_frames.pop() {
            if frame.caller_mod_id != *env.active_mod_id
                && let Some(cs) = env.code_server
                && let Some(caller_mod) = cs.get_by_id(frame.caller_mod_id)
            {
                env.module = caller_mod;
                *env.active_mod_id = frame.caller_mod_id;
            }
            Ok(Some(frame.ret_pc as usize))
        } else {
            *env.pc = pc as u32;
            *env.reductions_left = reds;
            Err(TurnOutcome::completed(val))
        }
    } else {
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

#[allow(clippy::too_many_arguments)]
pub fn dispatch_mfa_dynamic_with_kernel<'code>(
    env: &mut InterpTurnEnv<'_, 'code>,
    pc: usize,
    reds: &mut u32,
    mod_atom: u32,
    fun_atom: u32,
    arity: u8,
    is_tail: bool,
    kctx: Option<&mut KernelTurnCtx<'_>>,
) -> Result<Option<usize>, TurnOutcome> {
    dispatch_mfa_with_ic_kernel(
        env, pc, reds, mod_atom, fun_atom, arity, is_tail, None, kctx,
    )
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
    let arity_u = (arity as usize).min(NUM_X_REGS);

    // Fast path: `16 B` `BifIC` already resolved to a `CoreBifRegistry` slot (`O(1)` atomic load,
    // zero string/HashMap lookups!).
    if bif_ic.and_then(|ic| ic.probe_slot()).flatten().is_some() {
        let mut args_copy = [RawWord::nil(); NUM_X_REGS];
        args_copy[..arity_u].copy_from_slice(&env.regs[..arity_u]);
        if let Some(core_res) = try_eval_core_bif_ic(
            env,
            mod_atom,
            fun_atom,
            arity,
            &args_copy[..arity_u],
            bif_ic,
        ) {
            *reds = reds.saturating_sub(1);
            return match core_res {
                Ok(val) => finish_bif_call_return(env, pc, *reds, val, is_tail),
                Err((err, culprit)) => {
                    let reason = bif_err_to_reason_word(env, err, culprit);
                    raise_beam_error(env, pc, *reds, ATOM_ERROR, reason).map(Some)
                }
            };
        }
    }

    // Intercept special control & process-kernel BIFs (`erlang:apply/2,3`, `error/1,2`, `throw/1`,
    // `exit/1,2`, `spawn*`, `monitor/2`, `demonitor/1,2`, `link/1`, `unlink/1`, `process_flag/2`).
    let is_erlang = env.atoms.and_then(|t| t.resolve(mod_atom)).as_deref() == Some("erlang");
    if is_erlang && let Some(fname) = env.atoms.and_then(|t| t.resolve(fun_atom)) {
        match (fname.as_str(), arity) {
            ("apply", 2) => {
                let fun_w = env.regs[0];
                let list_w = env.regs[1];
                let Some(args) = unpack_proper_list(env.heap, list_w) else {
                    return raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )
                    .map(Some);
                };
                if args.len() > NUM_X_REGS {
                    return raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )
                    .map(Some);
                }
                for (i, &a) in args.iter().enumerate() {
                    env.regs[i] = a;
                }
                return exec_call_fun_with_kernel(
                    env,
                    pc,
                    reds,
                    args.len() as u8,
                    fun_w,
                    is_tail,
                    kctx,
                );
            }
            ("apply", 3) => {
                let Some(m_atom) = env.regs[0].as_atom() else {
                    return raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )
                    .map(Some);
                };
                let Some(f_atom) = env.regs[1].as_atom() else {
                    return raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )
                    .map(Some);
                };
                let Some(args) = unpack_proper_list(env.heap, env.regs[2]) else {
                    return raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )
                    .map(Some);
                };
                if args.len() > NUM_X_REGS {
                    return raise_beam_error(
                        env,
                        pc,
                        *reds,
                        ATOM_ERROR,
                        RawWord::atom(ATOM_BADARG),
                    )
                    .map(Some);
                }
                if let Some(cs) = env.code_server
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
                    return Err(TurnOutcome {
                        kind: dreamvm_core_actor::TurnKind::Trap,
                        payload: dreamvm_core_code::pack_on_load_trap_payload(m_atom),
                    });
                }
                for (i, &a) in args.iter().enumerate() {
                    env.regs[i] = a;
                }
                return dispatch_mfa_dynamic_with_kernel(
                    env,
                    pc,
                    reds,
                    m_atom,
                    f_atom,
                    args.len() as u8,
                    is_tail,
                    kctx,
                );
            }
            ("error", 1) | ("error", 2) => {
                let reason = env.regs[0];
                return raise_beam_error(env, pc, *reds, ATOM_ERROR, reason).map(Some);
            }
            ("throw", 1) => {
                let val = env.regs[0];
                return raise_beam_error(env, pc, *reds, ATOM_THROW, val).map(Some);
            }
            ("exit", 1) => {
                let reason = env.regs[0];
                return raise_beam_error(env, pc, *reds, ATOM_EXIT, reason).map(Some);
            }
            _ => {
                if let Some(kc) = kctx.as_deref_mut()
                    && let Some(kres) =
                        try_eval_kernel_bif(env, kc, pc, reds, fname.as_str(), arity)
                {
                    *reds = reds.saturating_sub(1);
                    return match kres {
                        Ok(val) => finish_bif_call_return(env, pc, *reds, val, is_tail),
                        Err(Ok(handler_pc)) => Ok(Some(handler_pc)),
                        Err(Err(turn_out)) => Err(turn_out),
                    };
                }
            }
        }
    }

    // Check `CoreBifRegistry` (populates `bif_ic` on first resolution for `O(1)` future hits!).
    {
        let mut args_copy = [RawWord::nil(); NUM_X_REGS];
        args_copy[..arity_u].copy_from_slice(&env.regs[..arity_u]);
        if let Some(core_res) = try_eval_core_bif_ic(
            env,
            mod_atom,
            fun_atom,
            arity,
            &args_copy[..arity_u],
            bif_ic,
        ) {
            *reds = reds.saturating_sub(1);
            return match core_res {
                Ok(val) => finish_bif_call_return(env, pc, *reds, val, is_tail),
                Err((err, culprit)) => {
                    let reason = bif_err_to_reason_word(env, err, culprit);
                    raise_beam_error(env, pc, *reds, ATOM_ERROR, reason).map(Some)
                }
            };
        }
    }

    let resolved = if let Some(cs) = env.code_server {
        match cs.resolve_export_for_caller(env.self_pid, mod_atom, fun_atom, arity) {
            ExportLookup::Resolved { mod_id, entry_pc } => {
                cs.get_by_id(mod_id).map(|m| (mod_id, m, entry_pc))
            }
            ExportLookup::ParkOnLoadPending => {
                *env.pc = pc as u32;
                *env.reductions_left = 0;
                return Err(TurnOutcome {
                    kind: dreamvm_core_actor::TurnKind::Trap,
                    payload: dreamvm_core_code::pack_on_load_trap_payload(mod_atom),
                });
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

    if let Some((target_mod_id, target_mod, entry_pc)) = resolved {
        if !is_tail {
            env.call_frames.push(CallFrame {
                caller_mod_id: *env.active_mod_id,
                ret_pc: (pc + 1) as u32,
                saved_base: env.saved_words.len() as u32,
                ret_dst: CALL_FRAME_BEAM_MARKER,
                saved_count: 0,
            });
        }
        if target_mod_id != *env.active_mod_id {
            env.module = target_mod;
            *env.active_mod_id = target_mod_id;
        }
        *reds = reds.saturating_sub(1);
        return Ok(Some(entry_pc as usize));
    }

    if !is_erlang {
        *reds = reds.saturating_sub(1);
        return raise_beam_error(env, pc, *reds, ATOM_ERROR, RawWord::atom(ATOM_UNDEF)).map(Some);
    }

    let synth_site = BifSiteDesc {
        mod_atom,
        fun_atom,
        arity,
        live: arity,
        dst: Reg16::x(0),
        fail_pc: NO_FAIL_PC,
        args: [Op16::x_reg(0), Op16::x_reg(1), Op16::x_reg(2)],
        bif_ic_idx: u32::MAX,
    };
    *reds = reds.saturating_sub(1);
    match eval_bif_site_with_kernel(env, &synth_site, kctx) {
        Ok(val) => finish_bif_call_return(env, pc, *reds, val, is_tail),
        Err(reason_word) => raise_beam_error(env, pc, *reds, ATOM_ERROR, reason_word).map(Some),
    }
}

/// Executes `BPutMapAssoc` (`=>`) and `BPutMapExact` (`:=`), supporting `FlatMap`,
/// seamless `FlatMap(32) -> HAMT(33)` promotion, `KeyTuple` reuse on `:=`, and compound keys.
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

    let is_hamt = env
        .heap
        .with_turn_read(src_map, |read, _| {
            read.space_slice(src_map.0)
                .get(src_map.ptr_index())
                .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_HAMT_NODE)
        })
        .unwrap_or(false);
    let updates_all_imm = updates.iter().all(|(k, _)| !k.is_direct_ptr());

    // Fast path 1: `HAMT` with immediate keys -> `O(log_32 N)` persistent path-copying!
    if is_hamt && updates_all_imm {
        if is_exact {
            let missing = env
                .heap
                .with_heap_mut(|h| {
                    updates
                        .iter()
                        .map(|&(k, _)| k)
                        .find(|&k| hamt_get_in_heap(h, src_map, k).is_err())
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
                acc = hamt_insert_raw(h, acc, k, v)?;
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

    // Fast path 2: `FlatMap` `BPutMapExact` -> zero `KeyTuple` allocation/copy!
    if !is_hamt && is_exact {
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
                let mut new_vals = vals;
                for &(uk, uv) in &updates {
                    let pos = keys.iter().position(|&k| term_eq_exact(read, k, uk));
                    match pos {
                        Some(p) => new_vals[p] = uv,
                        None => return Some(Err(uk)),
                    }
                }
                Some(Ok((flags, kt_word, new_vals)))
            })
            .flatten();
        match flat_info {
            Some(Ok((flags, kt_word, new_vals))) => {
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
    // (automatically promotes `FlatMap(32) -> HAMT(33)`!).
    let existing_all_imm = !is_hamt
        && env
            .heap
            .with_turn_read(src_map, |read, _| {
                collect_map_pairs(read, src_map)
                    .iter()
                    .all(|(k, _)| !k.is_direct_ptr())
            })
            .unwrap_or(false);
    if !is_hamt && !is_exact && existing_all_imm && updates_all_imm {
        let Some((Ok(new_map), ov)) = env.heap.with_heap_mut(|h| {
            let mut acc = src_map;
            for &(k, v) in &updates {
                acc = map_put_raw(h, acc, k, v)?;
            }
            Ok::<RawWord, HeapErr>(acc)
        }) else {
            return Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_MAP_GET));
        };
        write_reg16(env.regs, env.saved_words, dst, new_map);
        if let Some(overflow) = ov {
            gc_turn_roots(env, Some(&overflow), 0);
        }
        return Ok(pc + 1);
    }

    // General compound-key map update/assoc (`Tuple`, `Float`, `Binary`, `List`, `Map` keys).
    let atoms_ref = env.atoms;
    let merged_res = env.heap.with_turn_read(src_map, |read, _| {
        let mut pairs = collect_map_pairs(read, src_map);
        for &(uk, uv) in &updates {
            if let Some(pos) = pairs.iter().position(|(k, _)| term_eq_exact(read, *k, uk)) {
                pairs[pos].1 = uv;
            } else if is_exact {
                return Err(uk);
            } else {
                pairs.push((uk, uv));
            }
        }
        pairs.sort_by(|(ka, _), (kb, _)| map_key_cmp(read, atoms_ref, *ka, *kb));
        Ok(pairs)
    });
    let pairs = match merged_res {
        Some(Ok(p)) => p,
        Some(Err(bad_k)) => {
            if fail_pc != NO_FAIL_PC {
                return Ok(fail_pc as usize);
            }
            let reason = alloc_tuple_gc(env, &[RawWord::atom(ATOM_BADKEY), bad_k]);
            return raise_beam_error(env, pc, reds, ATOM_ERROR, reason);
        }
        None => return Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_MAP_GET)),
    };

    let _ = HDR_KEY_TUPLE;
    let Some((new_map_res, ov)) = env.heap.with_heap_mut(|h| -> Result<RawWord, HeapErr> {
        if pairs.len() <= MAX_FLATMAP_ARITY {
            let keys: Vec<RawWord> = pairs.iter().map(|(k, _)| *k).collect();
            let vals: Vec<RawWord> = pairs.iter().map(|(_, v)| *v).collect();
            let flags = compute_key_tuple_flags(&keys);
            let top = h.young_top;
            let kt_need = 1 + keys.len();
            let kt_word = if let Some(dst_kt) = h.young.get_mut(top..top + kt_need) {
                dst_kt[0] = RawWord::key_tuple_header(keys.len(), flags);
                dst_kt[1..].copy_from_slice(&keys);
                h.young_top = top + kt_need;
                RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
            } else {
                h.overflow_mut().alloc_key_tuple(flags, &keys)
            };
            alloc_flatmap_with_descriptor_raw(h, flags, kt_word, &vals)
        } else {
            let mut acc = alloc_empty_hamt_raw(h);
            for &(k, v) in &pairs {
                acc = hamt_insert_raw(h, acc, k, v)?;
            }
            Ok(acc)
        }
    }) else {
        return Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_MAP_GET));
    };
    let Ok(new_map) = new_map_res else {
        return Err(TurnOutcome::fault(dreamvm_core_code::FAULT_BAD_MAP_GET));
    };
    write_reg16(env.regs, env.saved_words, dst, new_map);
    if let Some(overflow) = ov {
        gc_turn_roots(env, Some(&overflow), 0);
    }
    Ok(pc + 1)
}

pub fn exec_get_map_elements(
    env: &mut InterpTurnEnv<'_, '_>,
    src_op: Op16,
    desc: &MapOpDesc,
) -> Option<usize> {
    let map_word = read_op16(env.regs, env.saved_words, env.module, src_op);
    // Evaluate all keys BEFORE writing any destination registers (OTP atomic multi-element contract!).
    let mut keys: Vec<(RawWord, Reg16, u32)> = Vec::with_capacity(desc.entries.len());
    for &(k_op, dst_u16, ic_idx) in &*desc.entries {
        let kw = read_op16(env.regs, env.saved_words, env.module, k_op);
        keys.push((kw, Reg16(dst_u16), ic_idx));
    }
    let ic_slice = &mut *env.ic_table;
    let found_all: Option<Vec<(Reg16, RawWord)>> = env
        .heap
        .with_turn_read(map_word, |read, _| {
            let mut results = Vec::with_capacity(keys.len());
            for &(kw, dst_reg, ic_idx) in &keys {
                let ic_opt = ic_slice.get_mut(ic_idx as usize);
                match map_get_general(read, map_word, kw, ic_opt) {
                    Ok(Some(val)) => results.push((dst_reg, val)),
                    _ => return None,
                }
            }
            Some(results)
        })
        .flatten();
    if let Some(results) = found_all {
        for (dst_reg, val) in results {
            write_reg16(env.regs, env.saved_words, dst_reg, val);
        }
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
    let mut keys: Vec<(RawWord, u32)> = Vec::with_capacity(desc.entries.len());
    for &(k_op, _, ic_idx) in &*desc.entries {
        keys.push((
            read_op16(env.regs, env.saved_words, env.module, k_op),
            ic_idx,
        ));
    }
    let ic_slice = &mut *env.ic_table;
    env.heap
        .with_turn_read(map_word, |read, _| {
            for &(kw, ic_idx) in &keys {
                let ic_opt = ic_slice.get_mut(ic_idx as usize);
                if !matches!(map_get_general(read, map_word, kw, ic_opt), Ok(Some(_))) {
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
            let Some(slot) = heap.old.get_mut(idx + 2) else {
                return false;
            };
            *slot = RawWord(new_bit_off);
            true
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
        let Some(sz) = sz_w.as_small() else {
            return if desc.fail_pc != NO_FAIL_PC {
                Ok(desc.fail_pc as usize)
            } else {
                raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG))
            };
        };
        if sz < 0 {
            return if desc.fail_pc != NO_FAIL_PC {
                Ok(desc.fail_pc as usize)
            } else {
                raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG))
            };
        }
        let Some(bits) = (sz as u64).checked_mul(desc.unit as u64) else {
            return Ok(desc.fail_pc as usize);
        };
        if rem < bits {
            return Ok(desc.fail_pc as usize);
        }
        bits
    };

    if (bits_needed & 7) == 0 {
        let byte_len = (bits_needed >> 3) as usize;
        match env
            .heap
            .with_heap_mut(|h| bs_get_binary_bytes_raw(h, mctx, byte_len))
        {
            Some((Ok(sub), ov)) => {
                write_reg16(env.regs, env.saved_words, desc.dst, sub);
                if ov.is_some() {
                    gc_turn_roots(env, ov.as_ref(), 8);
                }
                Ok(pc + 1)
            }
            _ => Ok(desc.fail_pc as usize),
        }
    } else {
        match env.heap.with_heap_mut(|h| {
            sub_bitstring_slice_raw(h, orig, bit_off as usize, bits_needed as usize)
        }) {
            Some((Ok(sub), ov)) => {
                let _ = write_mctx_bit_offset(env.heap, mctx, bit_off + bits_needed);
                write_reg16(env.regs, env.saved_words, desc.dst, sub);
                if ov.is_some() {
                    gc_turn_roots(env, ov.as_ref(), 8);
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
            let Some(sz) = sz_w.as_small() else {
                return if fail_pc != NO_FAIL_PC {
                    Ok(fail_pc as usize)
                } else {
                    raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG))
                };
            };
            if sz < 0 {
                return Ok(fail_pc as usize);
            }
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
            let Some(sz) = sz_w.as_small() else {
                return if fail_pc != NO_FAIL_PC {
                    Ok(fail_pc as usize)
                } else {
                    raise_beam_error(env, pc, reds, ATOM_ERROR, RawWord::atom(ATOM_BADARG))
                };
            };
            if sz < 0 {
                return Ok(fail_pc as usize);
            }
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
            if nbits > 60 {
                let dst_reg = *dst;
                let is_signed = *signed;
                let is_little = *little;
                let Some(val_w) = extract_wide_int_word(
                    env,
                    orig,
                    bit_off as usize,
                    nbits as usize,
                    is_signed,
                    is_little,
                ) else {
                    return Ok(fail_pc as usize);
                };
                let _ = write_mctx_bit_offset(env.heap, mctx, bit_off + nbits);
                write_reg16(env.regs, env.saved_words, dst_reg, val_w);
                return Ok(pc + 1);
            }
            let Some(raw_bits) = read_n_bits(env.heap, orig, bit_off as usize, nbits as usize)
            else {
                return Ok(fail_pc as usize);
            };
            let ordered_u64 = if *little && (nbits & 7) == 0 {
                let nbytes = (nbits >> 3) as usize;
                let mut acc = 0u64;
                for b_idx in 0..nbytes {
                    let b = (raw_bits >> ((nbytes - 1 - b_idx) * 8)) & 0xFF;
                    acc |= b << (b_idx * 8);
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

fn extract_wide_int_word(
    env: &mut InterpTurnEnv<'_, '_>,
    orig: RawWord,
    bit_pos: usize,
    nbits: usize,
    signed: bool,
    little: bool,
) -> Option<RawWord> {
    let mut raw_bytes = vec![0u8; nbits.div_ceil(8)];
    let total_bytes = raw_bytes.len();
    let rem_bits = nbits & 7;
    if little && rem_bits == 0 {
        for (i, slot) in raw_bytes.iter_mut().enumerate() {
            *slot = read_n_bits(env.heap, orig, bit_pos + i * 8, 8)? as u8;
        }
    } else if !little {
        let mut cursor = bit_pos;
        if rem_bits != 0 {
            raw_bytes[total_bytes - 1] = read_n_bits(env.heap, orig, cursor, rem_bits)? as u8;
            cursor += rem_bits;
            for b_idx in (0..total_bytes - 1).rev() {
                raw_bytes[b_idx] = read_n_bits(env.heap, orig, cursor, 8)? as u8;
                cursor += 8;
            }
        } else {
            for b_idx in (0..total_bytes).rev() {
                raw_bytes[b_idx] = read_n_bits(env.heap, orig, cursor, 8)? as u8;
                cursor += 8;
            }
        }
    } else {
        for (i, slot) in raw_bytes.iter_mut().enumerate().take(total_bytes - 1) {
            *slot = read_n_bits(env.heap, orig, bit_pos + i * 8, 8)? as u8;
        }
        raw_bytes[total_bytes - 1] =
            read_n_bits(env.heap, orig, bit_pos + (total_bytes - 1) * 8, rem_bits)? as u8;
    }

    let sign_bit_mask = if rem_bits == 0 {
        0x80u8
    } else {
        1u8 << (rem_bits - 1)
    };
    let is_neg = signed && (raw_bytes[total_bytes - 1] & sign_bit_mask) != 0;
    if is_neg {
        let top_mask = if rem_bits == 0 {
            0xFFu8
        } else {
            (1u8 << rem_bits) - 1
        };
        let mut carry = 1u16;
        for (i, b) in raw_bytes.iter_mut().enumerate() {
            let inv = if i + 1 == total_bytes {
                (!*b) & top_mask
            } else {
                !*b
            };
            let sum = (inv as u16) + carry;
            *b = sum as u8;
            carry = sum >> 8;
        }
        if carry != 0 {
            raw_bytes.push(carry as u8);
        }
    }

    let (chunks, rem) = raw_bytes.as_chunks::<8>();
    let mut limbs = Vec::with_capacity(chunks.len() + usize::from(!rem.is_empty()));
    for c in chunks {
        limbs.push(u64::from_le_bytes(*c));
    }
    if !rem.is_empty() {
        let mut buf = [0u8; 8];
        buf[..rem.len()].copy_from_slice(rem);
        limbs.push(u64::from_le_bytes(buf));
    }
    eval_heap_bigint_op(
        env,
        |h| Ok(from_sign_and_limbs(h, is_neg, &limbs)),
        ATOM_BADARG,
    )
    .ok()
}

pub fn exec_beam_bs_init_writable(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
) -> Result<usize, TurnOutcome> {
    let hint_w = env.regs[0];
    let cap = match hint_w.as_small() {
        Some(n) if (0..=MAX_BS_CREATE_BYTES as i64).contains(&n) => (n as usize).max(256),
        _ => 256,
    };
    let Some((mut bin_w, ov)) = env
        .heap
        .with_heap_mut(|h| alloc_writable_bin_raw(h, &[], cap))
    else {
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

pub fn exec_beam_bs_create_bin(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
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
        let Some(re_desc) = env.module.bs_creates.get(desc_idx) else {
            return Err(TurnOutcome::fault(FAULT_BAD_INSN));
        };
        return finish_bs_create_bin(env, pc, reds, fail_pc, dst, &re_desc.segs);
    }
    finish_bs_create_bin(env, pc, reds, fail_pc, dst, &desc.segs)
}

fn finish_bs_create_bin(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    fail_pc: u32,
    dst: Reg16,
    seg_ops: &[BsCreateSegOp],
) -> Result<usize, TurnOutcome> {
    let mut segs: Vec<BsCreateSeg<'_>> = Vec::with_capacity(seg_ops.len());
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

    let Some((ret, ov)) = env.heap.with_heap_mut(|h| bs_create_bin_ret(h, &segs)) else {
        return Err(TurnOutcome::fault(FAULT_BAD_INSN));
    };
    match ret.into_result() {
        Ok(mut out_bin) => {
            if let Some(ov_ref) = ov {
                env.saved_words.push(out_bin);
                gc_turn_roots(env, Some(&ov_ref), 0);
                out_bin = env.saved_words.pop().unwrap_or(out_bin);
            }
            write_reg16(env.regs, env.saved_words, dst, out_bin);
            Ok(pc + 1)
        }
        Err(bs_err) => {
            if let Some(ov_ref) = ov {
                gc_turn_roots(env, Some(&ov_ref), 0);
            }
            if fail_pc != NO_FAIL_PC {
                Ok(fail_pc as usize)
            } else {
                let reason_atom = match bs_err.kind {
                    BsCreateErrKind::SystemLimit => system_limit_atom(env),
                    BsCreateErrKind::BadArg => ATOM_BADARG,
                };
                let trace = build_bs_create_eep54_trace(env, pc, bs_err.segment_1based);
                raise_or_unwind(
                    env,
                    pc,
                    reds,
                    ATOM_ERROR,
                    RawWord::atom(reason_atom),
                    Some(trace),
                )
            }
        }
    }
}

fn build_bs_create_eep54_trace(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    segment_1based: u32,
) -> RawWord {
    let _ = from_u64;
    let base_trace = build_raw_trace_tuple(env, pc, ATOM_ERROR);
    let Some(atoms) = env.atoms else {
        return base_trace;
    };
    let frames = extract_symbolic_trace(env.heap, base_trace);
    let head_tail = env
        .heap
        .with_turn_read(frames, |read, bw| {
            let (h, t) = read.as_cons(bw)?;
            let m = read.tuple_element_1based(h, 1)?.raw();
            let f = read.tuple_element_1based(h, 2)?.raw();
            let a = read.tuple_element_1based(h, 3)?.raw();
            Some((m, f, a, t.raw()))
        })
        .flatten();
    let Some((m, f, a, rest_frames)) = head_tail else {
        return base_trace;
    };

    let seg_atom = RawWord::atom(atoms.intern("segment"));
    let cause_atom = RawWord::atom(atoms.intern("cause"));
    let module_atom = RawWord::atom(atoms.intern("module"));
    let erts_err_atom = RawWord::atom(atoms.intern("erl_erts_errors"));
    let error_info_atom = RawWord::atom(atoms.intern("error_info"));

    env.saved_words.push(rest_frames);
    let cause_tup = alloc_tuple_gc(env, &[seg_atom, RawWord::small(segment_1based as i64)]);
    env.saved_words.push(cause_tup);
    let map_opt = env.heap.with_heap_mut(|h| {
        let c_val = *env.saved_words.last().unwrap();
        dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(
            h,
            &[(cause_atom, c_val), (module_atom, erts_err_atom)],
        )
    });
    let _ = env.saved_words.pop();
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
    let info_list = alloc_cons_gc(env, info_tup, RawWord::nil());
    let top_frame = alloc_tuple_gc(env, &[m, f, a, info_list]);
    let rest = env.saved_words.pop().unwrap_or(RawWord::nil());
    let new_frames = alloc_cons_gc(env, top_frame, rest);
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
/// preemption (`reduction_budget = 64` per turn) and optional tight `Young` heap capacities.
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
    let (mod_id, entry_pc) = code_server.resolve_export(mod_atom, fun_atom, args.len() as u8)?;
    let module_arc = code_server.get_arc_by_id(mod_id)?.clone();

    let mut actor = Actor::new_beam(RawWord::pid(1, 1), module_arc, young_cap, old_cap);
    actor.exec.heap.lit = code_server.global_literals().clone();
    if let dreamvm_core_actor::ExecutionHome::Beam(beam) = &mut actor.exec.home {
        beam.active_mod_id = mod_id;
    }
    actor.hot.pc = entry_pc;
    for (i, &arg) in args.iter().enumerate() {
        actor.set_reg(i, arg);
    }

    let mut wheel = LocalTimerWheel::new(0);
    let mut outbox = Vec::new();
    let mut fregs = [0.0f64; NUM_F_REGS];
    for _ in 0..100_000 {
        actor.hot.reds = 128;
        let outcome = {
            let dreamvm_core_actor::ExecutionHome::Beam(beam) = &mut actor.exec.home else {
                unreachable!()
            };
            let mut regs = [RawWord::nil(); NUM_X_REGS];
            regs[..6].copy_from_slice(&actor.hot.x);
            regs[6..].copy_from_slice(&actor.exec.x_ext);

            let active_mod: &CodeModule = code_server
                .get_by_id(beam.active_mod_id)
                .unwrap_or(&beam.module);
            let mut active_id = beam.active_mod_id;
            let mut env = InterpTurnEnv {
                self_pid: actor.hot.pid,
                regs: &mut regs,
                fregs: &mut fregs,
                pc: &mut actor.hot.pc,
                reductions_left: &mut actor.hot.reds,
                msg_head: &mut actor.hot.msg_head,
                save_cursor: &mut actor.hot.save_cursor,
                heap: &mut actor.exec.heap,
                mailbox: &mut actor.exec.mailbox,
                call_frames: &mut beam.call_frames,
                catch_frames: &mut beam.catch_frames,
                saved_words: &mut beam.saved_words,
                ic_table: &mut beam.ic_table,
                module: active_mod,
                active_mod_id: &mut active_id,
                code_server: Some(code_server),
                atoms: Some(atoms),
                timer_wheel: &mut wheel,
                outbox: &mut outbox,
            };
            let out = run_turn(&mut env);
            beam.active_mod_id = active_id;
            actor.hot.x.copy_from_slice(&regs[..6]);
            actor.exec.x_ext.copy_from_slice(&regs[6..]);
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
            TurnOutcomeView::WaitingRecv | TurnOutcomeView::WaitingTimer(_) => {
                return Some(BeamExecResult::Fault { actor, code: 999 });
            }
        }
    }
    None
}
