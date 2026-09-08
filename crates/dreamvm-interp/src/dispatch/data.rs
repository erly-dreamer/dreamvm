//! Data-construction and -deconstruction opcodes: cons/tuple builders
//! (`put_list`, `put_tuple`), tuple/list accessors (`get_tuple_element`,
//! `get_hd`, `get_tl`, `get_list`), and `swap`.
//!
//! These are pure register data movement: evaluate the source operand(s),
//! build or extract a term, write the destination register(s), advance the
//! instruction pointer. On a shape mismatch they return an exception (or, for
//! the unguarded tuple-index path, `UnsupportedInstruction`) directly as `Err`
//! -- never through the `raise_exc!` catch/try machinery -- and they never
//! touch the loop's active-module binding. So they extract on the same
//! `&mut ProcessImpl` contract as the guard and map groups, with no `module`
//! parameter needed (none of them resolve a label).

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_ir::{Operand, Register};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::ReprView;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::eval_register;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::peek_operand;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::{
    ActiveExecutionModule as DreamModule, InterpError, ProcessImpl, SchedulingPolicy, eval_operand,
    store_register,
};

/// Charge `words` heap words to the process's cumulative allocated-word counter
/// for `call_memory` accounting, but only while a `call_memory` trace session is
/// active. The `any_call_memory_active()` gate is one relaxed atomic load, so a
/// non-profiled run pays essentially nothing on the allocation hot path.
///
/// The `words` are the OTP shallow heap-word cost of the allocation just made
/// (the NEW cell only -- sub-terms were charged when they were built), so the
/// cumulative total mirrors OTP's `htop` advance: a cons is 2 words, a tuple of
/// arity N is N+1 (arity word + N element slots). See `beam_bp.c`
/// (`get_allocated_words`) for the OTP quantity this feeds.
#[inline(always)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn charge_alloc_words<P: SchedulingPolicy>(process: &mut ProcessImpl<P>, words: u64) {
    if dreamvm_bif_erlang::trace::any_call_memory_active() {
        process.alloc_words = process.alloc_words.saturating_add(words);
    }
}

/// put_list {head, tail, dst} -- build a cons cell.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn put_list<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    head: &Operand,
    tail: &Operand,
    dst: Register,
) -> Result<(), InterpError> {
    let h = eval_operand(head, process, module)?;
    let t = eval_operand(tail, process, module)?;
    let cons = Term::cons(h, t);
    store_register(dst, cons, process)?;
    // OTP heap cost of a cons cell: 2 words (head + tail).
    charge_alloc_words(process, 2);
    process.ip += 1;
    Ok(())
}

/// put_tuple {dst, elements} -- build a tuple.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn put_tuple<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    dst: Register,
    elements: &[Operand],
) -> Result<(), InterpError> {
    let tuple = match elements {
        [a, b] => Term::tuple2(
            eval_operand(a, process, module)?,
            eval_operand(b, process, module)?,
        ),
        [a, b, c] => Term::tuple3(
            eval_operand(a, process, module)?,
            eval_operand(b, process, module)?,
            eval_operand(c, process, module)?,
        ),
        [a, b, c, d] => Term::tuple4(
            eval_operand(a, process, module)?,
            eval_operand(b, process, module)?,
            eval_operand(c, process, module)?,
            eval_operand(d, process, module)?,
        ),
        _ => {
            let mut terms = Vec::with_capacity(elements.len());
            for elem in elements {
                terms.push(eval_operand(elem, process, module)?);
            }
            Term::tuple(terms)
        }
    };
    store_register(dst, tuple, process)?;
    // OTP heap cost of a tuple of arity N: N+1 words (arity header + N slots).
    charge_alloc_words(process, elements.len() as u64 + 1);
    process.ip += 1;
    Ok(())
}

/// get_tuple_element {src, index, dst} -- read the `index`-th tuple element.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn get_tuple_element<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    src: &Operand,
    index: u32,
    dst: Register,
) -> Result<(), InterpError> {
    // Borrow the source tuple, clone out only the selected element. Cloning the
    // whole tuple via `eval_operand` first (a boxed deep-copy / Arc bump of
    // every element) is wasted -- the opcode keeps exactly one element.
    let elem = match peek_operand(src, process, module)?.view() {
        ReprView::Tuple(elems) => {
            let idx = index as usize;
            elems
                .get(idx)
                .cloned()
                .ok_or_else(|| InterpError::UnsupportedInstruction {
                    opcode: 66, // get_tuple_element
                    name: "get_tuple_element: index out of bounds",
                })?
        }
        _other => {
            return Err(InterpError::UnsupportedInstruction {
                opcode: 66, // get_tuple_element
                name: "get_tuple_element: source is not a tuple",
            });
        }
    };
    store_register(dst, elem, process)?;
    process.ip += 1;
    Ok(())
}

/// get_hd {src, dst} -- extract the head of a cons cell.
///
/// OTP source: erts/emulator/beam/emu/instrs.tab get_hd/2.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn get_hd<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    src: &Operand,
    dst: Register,
) -> Result<(), InterpError> {
    // Borrow the source cons, clone out only the head. Cloning the whole cons
    // via `eval_operand` (a full O(n) spine rebuild under the default collector)
    // and then taking its head is pure waste -- the opcode keeps only the head.
    let head = match peek_operand(src, process, module)?.view() {
        ReprView::Cons(pair_h, _pair_t) => pair_h.clone(),
        // Cold mismatch path: clone the term to build the badmatch reason.
        _ => {
            let v = eval_operand(src, process, module)?;
            return Err(InterpError::Exception(
                dreamvm_error::Exception::badmatch_no_interner(v),
            ));
        }
    };
    store_register(dst, head, process)?;
    process.ip += 1;
    Ok(())
}

/// get_tl {src, dst} -- extract the tail of a cons cell.
///
/// OTP source: erts/emulator/beam/emu/instrs.tab get_tl/2.
/// Semantics: `$Tl = CDR(list_val($Src));`
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn get_tl<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    src: &Operand,
    dst: Register,
) -> Result<(), InterpError> {
    // Borrow the source cons, clone out only the tail. Cloning the whole cons
    // first and then taking its tail is pure waste.
    let tail = match peek_operand(src, process, module)?.view() {
        ReprView::Cons(_pair_h, pair_t) => pair_t.clone(),
        // Cold mismatch path: clone the term to build the badmatch reason.
        _ => {
            let v = eval_operand(src, process, module)?;
            return Err(InterpError::Exception(
                dreamvm_error::Exception::badmatch_no_interner(v),
            ));
        }
    };
    store_register(dst, tail, process)?;
    process.ip += 1;
    Ok(())
}

/// get_list {src, hd, tl} -- split a cons cell into head and tail.
///
/// OTP source: erts/emulator/beam/emu/instrs.tab get_list/3.
/// Semantics: `$Hd = CAR(list_val($Src)); $Tl = CDR(list_val($Src));`
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn get_list<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    module: &DreamModule,
    src: &Operand,
    hd: Register,
    tl: Register,
) -> Result<(), InterpError> {
    // Borrow the source cons, clone out only head and tail. Cloning the whole
    // cons via `eval_operand` (a full O(n) spine rebuild) before destructuring
    // it is pure waste.
    let (head, tail) = match peek_operand(src, process, module)?.view() {
        ReprView::Cons(pair_h, pair_t) => (pair_h.clone(), pair_t.clone()),
        // Cold mismatch path: clone the term to build the badmatch reason.
        _ => {
            let v = eval_operand(src, process, module)?;
            return Err(InterpError::Exception(
                dreamvm_error::Exception::badmatch_no_interner(v),
            ));
        }
    };
    store_register(hd, head, process)?;
    store_register(tl, tail, process)?;
    process.ip += 1;
    Ok(())
}

/// swap {a, b} -- exchange the contents of two registers.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn swap<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    a: Register,
    b: Register,
) -> Result<(), InterpError> {
    // Read both, write both.
    let va = eval_register(a, process)?;
    let vb = eval_register(b, process)?;
    store_register(a, vb, process)?;
    store_register(b, va, process)?;
    process.ip += 1;
    Ok(())
}
