//! Type-test and comparison guard opcodes.
//!
//! These are the cleanest, most uniform arms in the dispatch loop. Every one of
//! them follows the same shape: evaluate one or two source operands, compute a
//! boolean predicate, and then either advance to the next instruction (predicate
//! passed) or branch to the `fail` label (predicate failed). When the `fail`
//! label is [`Label::NO_FAIL`] -- the marker for a guard used in a boolean
//! context with no branch target -- a failing guard surfaces
//! [`InterpError::GuardFailedNoBranch`] instead of branching.
//!
//! The single [`branch_on`] helper captures that shared advance/branch/no-branch
//! decision so each per-opcode function reduces to "compute the predicate."
//! These handlers never raise through the catch/try machinery and never mutate
//! the loop's active-module binding, so they live cleanly outside the main match.
//!
//! `is_function2` and `select_tuple_arity` deliberately stay in the main match:
//! the former can raise `badarg` through `raise_exc!` on a non-integer arity
//! operand, and the latter has its own multi-way branch shape.

use dreamvm_ir::{DreamModule, Label, Operand};
use dreamvm_term::ReprView;

use crate::{InterpError, ProcessImpl, SchedulingPolicy, eval_operand, resolve_label};

/// Apply the shared guard advance/branch decision.
///
/// `passed` is the opcode's already-computed predicate. On success the
/// instruction pointer advances by one; on failure it branches to `fail`, or --
/// when `fail` is [`Label::NO_FAIL`] -- yields [`InterpError::GuardFailedNoBranch`].
///
/// This mirrors the `if passed { ip += 1 } else if fail == NO_FAIL { Err } else
/// { ip = resolve_label(fail) }` shape that every guard arm repeated verbatim.
#[inline]
fn branch_on<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    passed: bool,
) -> Result<(), InterpError> {
    if passed {
        process.ip += 1;
    } else if fail == Label::NO_FAIL {
        return Err(InterpError::GuardFailedNoBranch);
    } else {
        process.ip = resolve_label(module, fail)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Comparison guards
// ---------------------------------------------------------------------------

/// is_eq_exact {fail, a, b} -- exact equality (BEAM `=:=`); branch if a =/= b.
pub(crate) fn is_eq_exact<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    a: &Operand,
    b: &Operand,
) -> Result<(), InterpError> {
    let av = eval_operand(a, process)?;
    let bv = eval_operand(b, process)?;
    branch_on(process, module, fail, av == bv)
}

/// is_ne_exact {fail, a, b} -- exact inequality (BEAM `=/=`); branch if equal.
pub(crate) fn is_ne_exact<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    a: &Operand,
    b: &Operand,
) -> Result<(), InterpError> {
    let av = eval_operand(a, process)?;
    let bv = eval_operand(b, process)?;
    branch_on(process, module, fail, av != bv)
}

/// is_eq {fail, a, b} -- structural equality (BEAM `==`, numeric coercion);
/// branch to fail if a /= b. OTP opcode 41. Uses `Term::cmp_equiv_eq`.
pub(crate) fn is_eq<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    a: &Operand,
    b: &Operand,
) -> Result<(), InterpError> {
    let av = eval_operand(a, process)?;
    let bv = eval_operand(b, process)?;
    let equal = dreamvm_term::Term::cmp_equiv_eq(&av, &bv);
    branch_on(process, module, fail, equal)
}

/// is_ne {fail, a, b} -- structural inequality (BEAM `/=`); branch if a == b.
/// OTP opcode 42.
pub(crate) fn is_ne<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    a: &Operand,
    b: &Operand,
) -> Result<(), InterpError> {
    let av = eval_operand(a, process)?;
    let bv = eval_operand(b, process)?;
    let equal = dreamvm_term::Term::cmp_equiv_eq(&av, &bv);
    branch_on(process, module, fail, !equal)
}

/// is_ge {fail, a, b} -- branch to fail if a < b.
pub(crate) fn is_ge<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    a: &Operand,
    b: &Operand,
) -> Result<(), InterpError> {
    let av = eval_operand(a, process)?;
    let bv = eval_operand(b, process)?;
    branch_on(process, module, fail, av >= bv)
}

/// is_lt {fail, a, b} -- branch to fail if a >= b.
pub(crate) fn is_lt<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    a: &Operand,
    b: &Operand,
) -> Result<(), InterpError> {
    let av = eval_operand(a, process)?;
    let bv = eval_operand(b, process)?;
    branch_on(process, module, fail, av < bv)
}

// ---------------------------------------------------------------------------
// Single-operand type-test guards
// ---------------------------------------------------------------------------

/// is_integer {fail, src}
pub(crate) fn is_integer<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    // Term::is_integer is the single source of truth (Int | BigInt). An
    // inlined Int-only match silently failed `is_integer/1` guards for
    // bignums.
    branch_on(process, module, fail, v.is_integer())
}

/// is_atom {fail, src}
pub(crate) fn is_atom<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    branch_on(process, module, fail, matches!(v.view(), ReprView::Atom(_)))
}

/// is_pid {fail, src}
pub(crate) fn is_pid<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    branch_on(process, module, fail, matches!(v.view(), ReprView::Pid(_)))
}

/// is_list {fail, src} -- nil or cons.
pub(crate) fn is_list<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    branch_on(
        process,
        module,
        fail,
        matches!(v.view(), ReprView::Nil | ReprView::Cons(_, _)),
    )
}

/// is_nil {fail, src}
pub(crate) fn is_nil<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    branch_on(process, module, fail, matches!(v.view(), ReprView::Nil))
}

/// is_nonempty_list {fail, src} -- cons only.
pub(crate) fn is_nonempty_list<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    branch_on(
        process,
        module,
        fail,
        matches!(v.view(), ReprView::Cons(_, _)),
    )
}

/// is_map {fail, src}
pub(crate) fn is_map<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    // Term::is_map is the single source of truth (Map | HamtMap). An
    // inlined Map-only match made every >MAP_SMALL_MAP_LIMIT map fail
    // `is_map/1` guards -- io_ansi's capability map (>32 keys) crashed
    // user_drv's prompt redraw with {badmap, Map} through exactly this.
    branch_on(process, module, fail, v.is_map())
}

/// is_tuple {fail, src}.
///
/// OTP source: erts/emulator/beam/emu/instrs.tab is_tuple/2.
pub(crate) fn is_tuple<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    branch_on(
        process,
        module,
        fail,
        matches!(v.view(), ReprView::Tuple(_)),
    )
}

/// is_float {fail, src}. OTP opcode 46.
pub(crate) fn is_float<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    branch_on(
        process,
        module,
        fail,
        matches!(v.view(), ReprView::Float(_)),
    )
}

/// is_number {fail, src} -- int, bigint, or float. OTP opcode 47.
pub(crate) fn is_number<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    branch_on(
        process,
        module,
        fail,
        matches!(
            v.view(),
            ReprView::Int(_) | ReprView::BigInt(_) | ReprView::Float(_)
        ),
    )
}

/// is_reference {fail, src}. OTP opcode 50.
///
/// Accepts both ordinary references and NIF resources: in OTP a resource is a
/// magic reference (`_TAG_HEADER_REF`), so `is_ref()` -- which backs the
/// `is_reference/1` guard -- returns true for it.
/// OTP ref: `erl_term.h:1001-1002` (`is_ref_thing_header`), `erl_term.h:1024`
/// (magic ref header = `_TAG_HEADER_REF`).
pub(crate) fn is_reference<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    branch_on(
        process,
        module,
        fail,
        matches!(v.view(), ReprView::Ref(_) | ReprView::Resource(_)),
    )
}

/// is_port {fail, src}. OTP opcode 51.
pub(crate) fn is_port<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    branch_on(process, module, fail, matches!(v.view(), ReprView::Port(_)))
}

/// is_binary {fail, src}. OTP opcode 53.
pub(crate) fn is_binary<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    branch_on(
        process,
        module,
        fail,
        matches!(v.view(), ReprView::Binary(_)),
    )
}

/// `is_bitstring {fail, src}` -- bitstring test (OTP opcode 122).
///
/// Branches to `fail` if `src` is not a bitstring; falls through if it is.
/// A bitstring is either a byte-aligned binary (`Repr::Binary`) or a
/// sub-byte bitstring (`Repr::BitBinary`). This is the superset of the
/// `is_binary` test, which accepts only `Repr::Binary`.
///
/// OTP source: `erts/emulator/beam/emu/instrs.tab` opcode 122 (`is_bitstring`);
/// the test calls `is_bitstring(Src)` which covers both `BIN_REF_SUBTAG` and
/// `SUB_BITS_SUBTAG` shapes -- the DREAM analogue is `Repr::Binary |
/// Repr::BitBinary`.
/// Probed on OTP 29.0.1: `is_bitstring(<<5:3>>) = true`,
/// `is_bitstring(<<"abc">>) = true`, `is_bitstring(42) = false`.
pub(crate) fn is_bitstring<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    branch_on(
        process,
        module,
        fail,
        matches!(v.view(), ReprView::Binary(_) | ReprView::BitBinary(_)),
    )
}

/// is_function {fail, src} -- arity-agnostic fun test. OTP opcode 77.
pub(crate) fn is_function<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    branch_on(process, module, fail, matches!(v.view(), ReprView::Fun(_)))
}

/// is_boolean {fail, src} -- branch to fail if src is not `true`/`false`.
/// OTP opcode 114.
pub(crate) fn is_boolean<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    let is_bool = match v.view() {
        ReprView::Atom(idx) => {
            let name = idx.atom().as_str();
            name == "true" || name == "false"
        }
        _ => false,
    };
    branch_on(process, module, fail, is_bool)
}

// ---------------------------------------------------------------------------
// Tuple-shape guards
// ---------------------------------------------------------------------------

/// is_tagged_tuple {fail, src, arity, tag} -- tuple of the given arity whose
/// first element is the tag atom.
pub(crate) fn is_tagged_tuple<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
    arity: u32,
    tag: &dreamvm_term::AtomIndex,
) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;
    let passed = match v.view() {
        ReprView::Tuple(elems) => {
            elems.len() == arity as usize
                && elems
                    .first()
                    .map(|t| matches!(t.view(), ReprView::Atom(a) if a == tag))
                    .unwrap_or(false)
        }
        _ => false,
    };
    branch_on(process, module, fail, passed)
}

/// test_arity {fail, src, arity} -- tuple of exactly the given arity.
pub(crate) fn test_arity<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    fail: Label,
    src: &Operand,
    arity: u32,
) -> Result<(), InterpError> {
    let val = eval_operand(src, process)?;
    let passed = matches!(val.view(), ReprView::Tuple(elems) if elems.len() == arity as usize);
    branch_on(process, module, fail, passed)
}
