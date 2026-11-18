//! Execution helpers for lowered OTP 29 `.beam` instructions (`0x40..=0x9F`) in `run_turn`,
//! keeping the fast dispatch loop in `interp.rs` compact and readable.

use core::cmp::Ordering;
use core::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

static NEXT_LOCAL_REF_ID: AtomicU64 = AtomicU64::new(1);

use dreamvm_core_actor::{Actor, LocalTimerWheel, TurnOutcome, TurnOutcomeView};
use dreamvm_core_code::{
    BifSiteDesc, CodeModule, CodeServer, FAULT_UNCAUGHT_EXCEPTION, NO_FAIL_PC, NUM_X_REGS, Op16,
    Opcode, Reg16, TypeTestKind,
};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::term_cmp::{
    collect_map_pairs, term_cmp_erlang, term_eq_arith, term_eq_exact,
};
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_BADARITH, ATOM_ERROR, ATOM_FALSE, ATOM_TRUE, AtomTable, BrandWord,
    CLOSURE_FLAG_EXT_FUN, EMPTY_TUPLE_RAW, HDR_CLOSURE, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE,
    HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord,
    SMALL_MAX, SMALL_MIN, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_SMALL, TAG_TUPLE,
};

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
        TypeTestKind::Integer => val.as_small().is_some(),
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
        TypeTestKind::Float
        | TypeTestKind::Number
        | TypeTestKind::Reference
        | TypeTestKind::Binary
        | TypeTestKind::Bitstr
        | TypeTestKind::Map
        | TypeTestKind::Function => {
            if kind == TypeTestKind::Number && val.as_small().is_some() {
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
                    TypeTestKind::Float | TypeTestKind::Number => sub == HDR_FLOAT,
                    TypeTestKind::Reference => sub == HDR_LOCAL_REF,
                    TypeTestKind::Map => sub == HDR_FLATMAP || sub == HDR_HAMT_NODE,
                    TypeTestKind::Function => sub == HDR_CLOSURE,
                    TypeTestKind::Bitstr => {
                        matches!(sub, HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN)
                    }
                    TypeTestKind::Binary => match sub {
                        HDR_HEAP_BIN | HDR_REFC_BIN => true,
                        HDR_SUB_BIN => {
                            let (rem_len, _) = RawWord::sub_bin_rem_bits(hdr_w.0);
                            rem_len == 0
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
            let def_mod_atom = packed as u32;
            let lam_idx = (packed >> 32) as usize;
            let def_mod = if def_mod_atom == module.name_atom {
                Some(module)
            } else {
                code_server
                    .and_then(|cs| cs.get_active(def_mod_atom))
                    .map(|a| a.as_ref())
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

fn read_as_f64(heap: &RegionOwner, w: RawWord) -> Option<f64> {
    if let Some(i) = w.as_small() {
        return Some(i as f64);
    }
    heap.with_turn_read(w, |read, bw| read.as_float(bw))
        .flatten()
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
        return match code {
            Opcode::BAdd => RawWord::try_from_i64(a.wrapping_add(b)).ok_or(ATOM_BADARITH),
            Opcode::BSub => RawWord::try_from_i64(a.wrapping_sub(b)).ok_or(ATOM_BADARITH),
            Opcode::BMul => {
                let prod = (a as i128) * (b as i128);
                if prod >= (SMALL_MIN as i128) && prod <= (SMALL_MAX as i128) {
                    Ok(RawWord::small(prod as i64))
                } else {
                    Err(ATOM_BADARITH)
                }
            }
            Opcode::BDiv => {
                if b == 0 {
                    Err(ATOM_BADARITH)
                } else {
                    RawWord::try_from_i64(a / b).ok_or(ATOM_BADARITH)
                }
            }
            Opcode::BRem => {
                if b == 0 {
                    Err(ATOM_BADARITH)
                } else {
                    Ok(RawWord::small(a % b))
                }
            }
            Opcode::BBand => Ok(RawWord(lhs.0 & rhs.0)),
            Opcode::BBor => Ok(RawWord(lhs.0 | rhs.0)),
            Opcode::BBxor => Ok(RawWord(lhs.0 ^ rhs.0)),
            Opcode::BBsl => eval_small_bsl(a, b),
            Opcode::BBsr => eval_small_bsr(a, b),
            _ => Err(ATOM_BADARITH),
        };
    }

    match code {
        Opcode::BAdd | Opcode::BSub | Opcode::BMul => {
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
        _ => Err(ATOM_BADARITH),
    }
}

fn eval_small_bsl(a: i64, shift: i64) -> Result<RawWord, u32> {
    if shift < 0 {
        return eval_small_bsr(a, shift.saturating_neg());
    }
    if a == 0 || shift == 0 {
        return Ok(RawWord::small(a));
    }
    if shift >= 61 {
        return Err(ATOM_BADARITH);
    }
    let shifted = (a as i128) << (shift as u32);
    if shifted >= (SMALL_MIN as i128) && shifted <= (SMALL_MAX as i128) {
        Ok(RawWord::small(shifted as i64))
    } else {
        Err(ATOM_BADARITH)
    }
}

fn eval_small_bsr(a: i64, shift: i64) -> Result<RawWord, u32> {
    if shift < 0 {
        return eval_small_bsl(a, shift.saturating_neg());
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
            if let Some(i) = arg.as_small() {
                return RawWord::try_from_i64(i.wrapping_neg()).ok_or(ATOM_BADARITH);
            }
            let Some(f) = read_as_f64(env.heap, arg) else {
                return Err(ATOM_BADARITH);
            };
            Ok(alloc_float_gc(env, -f))
        }
        Opcode::BBnot => {
            let Some(i) = arg.as_small() else {
                return Err(ATOM_BADARITH);
            };
            Ok(RawWord::small(!i))
        }
        _ => Err(ATOM_BADARITH),
    }
}

/// Evaluates `BBifCall` (`bif0..3` / `gc_bif1..3`) for Erlang guard & core BIFs.
pub fn eval_bif_site(env: &mut InterpTurnEnv<'_, '_>, site: &BifSiteDesc) -> Result<RawWord, u32> {
    let mod_str = env.atoms.and_then(|t| t.resolve(site.mod_atom));
    let fun_str = env.atoms.and_then(|t| t.resolve(site.fun_atom));
    let (Some(m_name), Some(f_name)) = (mod_str.as_deref(), fun_str.as_deref()) else {
        return Err(ATOM_BADARG);
    };
    if m_name != "erlang" {
        return Err(ATOM_BADARG);
    }

    let a0 = if site.arity >= 1 {
        read_op16(env.regs, env.saved_words, env.module, site.args[0])
    } else {
        RawWord::nil()
    };
    let a1 = if site.arity >= 2 {
        read_op16(env.regs, env.saved_words, env.module, site.args[1])
    } else {
        RawWord::nil()
    };

    match (f_name, site.arity) {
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
            if a0.as_small().is_some() || read_as_f64(env.heap, a0).is_some() {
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
            if let Some(i) = a0.as_small() {
                return RawWord::try_from_i64(i.wrapping_abs()).ok_or(ATOM_BADARITH);
            }
            let Some(f) = read_as_f64(env.heap, a0) else {
                return Err(ATOM_BADARG);
            };
            Ok(alloc_float_gc(env, f.abs()))
        }
        ("float", 1) => {
            let Some(f) = read_as_f64(env.heap, a0) else {
                return Err(ATOM_BADARG);
            };
            if a0.as_small().is_none() {
                Ok(a0)
            } else {
                Ok(alloc_float_gc(env, f))
            }
        }
        ("trunc", 1) | ("round", 1) | ("floor", 1) | ("ceil", 1) => {
            if a0.as_small().is_some() {
                return Ok(a0);
            }
            let Some(f) = read_as_f64(env.heap, a0) else {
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
            if v < (SMALL_MIN as f64) || v > (SMALL_MAX as f64) {
                return Err(ATOM_BADARITH);
            }
            Ok(RawWord::small(v as i64))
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
        _ => Err(ATOM_BADARG),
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
    heap.with_turn_read(RawWord::nil(), |read, _| term_eq_exact(read, a, b))
        .unwrap_or(false)
}

pub fn eq_arith(heap: &RegionOwner, a: RawWord, b: RawWord) -> bool {
    if a == b {
        return true;
    }
    heap.with_turn_read(RawWord::nil(), |read, _| term_eq_arith(read, a, b))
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
    heap.with_turn_read(RawWord::nil(), |read, _| term_cmp_erlang(read, atoms, a, b))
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
            _ => None,
        }
    })
    .flatten()
}

/// Raises an Erlang exception (`class_atom`, `reason_word`).
/// In Commit 7 (before `catch`/`try` unwinding in Commit 8), stores `{class, reason}` in
/// `X[0]`/`X[1]` and returns `TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION)`.
pub fn raise_beam_error(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    class_atom: u32,
    reason: RawWord,
) -> TurnOutcome {
    *env.pc = pc as u32;
    *env.reductions_left = reds;
    env.regs[0] = RawWord::atom(class_atom);
    env.regs[1] = reason;
    let _ = NO_FAIL_PC;
    TurnOutcome::fault(FAULT_UNCAUGHT_EXCEPTION)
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
