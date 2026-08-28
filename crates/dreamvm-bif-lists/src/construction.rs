//! Pure construction / traversal BIFs: `reverse/1`, `reverse/2`,
//! `append/1`, `append/2`, `concat/1`, `flatten/1`, `flatten/2`,
//! `last/1`, `nth/2`, `nthtail/2`, `prefix/2`, `suffix/2`,
//! `subtract/2`, `delete/2`, `droplast/1`, `duplicate/2`.

use std::collections::HashMap;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, TermRefListVisit,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::NativeOutcome;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::extra_reductions::charge_extra_reductions;
use dreamvm_error::{Exception, YieldingBifContinuation, YieldingBifStep};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifSeed, YieldingBifStart, YieldingEquality, YieldingListCell, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::RegionSetTermProjectionRejection;
use dreamvm_term::{
    ReprOwned, ReprView, Term, bigint_to_f64 as otp_bigint_to_f64, format_float_scientific,
};
use num_bigint::BigInt as NumBigInt;

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Walk a proper-list `Term` into a `Vec<Term>`, returning `None` if the term
/// is not a proper list (including if the tail is not `Nil`).
///
/// Walks the cons spine by borrow (`view()`), cloning only each head element
/// into the returned `Vec`; no intermediate cons cells are allocated.
pub(crate) fn term_to_vec(list: &Term) -> Option<Vec<Term>> {
    let mut acc = Vec::new();
    let mut cur: &Term = list;
    loop {
        match cur.view() {
            ReprView::Nil => return Some(acc),
            ReprView::Cons(head, tail) => {
                acc.push(head.clone());
                cur = tail;
            }
            _ => return None,
        }
    }
}

fn scan_delete_match(elem: &Term, list: &Term) -> Result<Option<usize>, Exception> {
    let mut cur = list;
    let mut pos = 0;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(None),
            ReprView::Cons(head, tail) => {
                if head == elem {
                    return Ok(Some(pos));
                }
                pos += 1;
                cur = tail;
            }
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

fn split_drop_at_owned_badarg(list: Term, mp: usize) -> Result<(Vec<Term>, Term), Exception> {
    let mut cur = list;
    let mut prefix: Vec<Term> = Vec::with_capacity(mp);
    for _ in 0..mp {
        let (head, tail) = match cur.into_repr_owned() {
            ReprOwned::Cons(h, t) => (h, t),
            _ => return Err(Exception::badarg_no_interner()),
        };
        prefix.push(head);
        cur = tail;
    }
    let suffix = match cur.into_repr_owned() {
        ReprOwned::Cons(_, t) => t,
        _ => return Err(Exception::badarg_no_interner()),
    };
    Ok((prefix, suffix))
}

/// Build a proper list `Term` from a `Vec<Term>` (head-to-tail order).
pub(crate) fn vec_to_list(elems: Vec<Term>) -> Term {
    let mut tail = Term::nil();
    for elem in elems.into_iter().rev() {
        tail = Term::cons(elem, tail);
    }
    tail
}

/// Numeric `Term` addition with BEAM mixed-arithmetic promotion, for the
/// `sum/1` accumulator.
///
/// Mirrors OTP's `erts_mixed_plus`: `Int + Int` stays small when it fits in
/// `i64` and promotes to bignum on overflow; any Float operand yields a Float;
/// a non-number operand raises `badarith`. `lists:sum/1` is the only consumer,
/// so this lives here rather than depending on the `dreamvm-bif-erlang`
/// arithmetic surface.
fn add_terms(acc: &Term, elem: &Term) -> Result<Term, Exception> {
    match (acc.view(), elem.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => {
            if let Some(sum) = x.checked_add(y) {
                Ok(Term::from(sum))
            } else {
                Ok(Term::bigint_or_int(NumBigInt::from(x) + NumBigInt::from(y)))
            }
        }
        (ReprView::Float(fa), ReprView::Float(fb)) => Ok(Term::from(fa + fb)),
        (ReprView::Float(fa), _) => match as_bigint(elem) {
            Some(bi) => Ok(Term::from(fa + bigint_to_f64(&bi))),
            None => Err(Exception::badarith_no_interner()),
        },
        (_, ReprView::Float(fb)) => match as_bigint(acc) {
            Some(ai) => Ok(Term::from(bigint_to_f64(&ai) + fb)),
            None => Err(Exception::badarith_no_interner()),
        },
        _ => match (as_bigint(acc), as_bigint(elem)) {
            (Some(ai), Some(bi)) => Ok(Term::bigint_or_int(ai + bi)),
            _ => Err(Exception::badarith_no_interner()),
        },
    }
}

/// Coerce an integer `Term` (`Int` or `BigInt`) to a `NumBigInt`; `None` for
/// any non-integer variant.
fn as_bigint(t: &Term) -> Option<NumBigInt> {
    match t.view() {
        ReprView::Int(n) => Some(NumBigInt::from(n)),
        ReprView::BigInt(b) => Some((*b).clone()),
        _ => None,
    }
}

/// Convert a `NumBigInt` to `f64` for mixed float arithmetic. Matches OTP's
/// `big_to_double`: out-of-range magnitudes saturate to the signed infinity.
fn bigint_to_f64(n: &NumBigInt) -> f64 {
    use num_bigint::Sign;
    match otp_bigint_to_f64(n) {
        Some(value) => value,
        None => match n.sign() {
            Sign::Minus => f64::NEG_INFINITY,
            _ => f64::INFINITY,
        },
    }
}

/// Cached `false` atom term.
pub(crate) fn false_term() -> Term {
    use std::sync::OnceLock;
    static FALSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = FALSE_ATOM
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"false").expect("false is a valid ASCII atom")
        })
        .clone();
    Term::atom(atom)
}

/// Cached `true` atom term.
pub(crate) fn true_term() -> Term {
    use std::sync::OnceLock;
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = TRUE_ATOM
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("true is a valid ASCII atom"))
        .clone();
    Term::atom(atom)
}

/// Cached `value` atom (used in keysearch return `{value, Tuple}`).
pub(crate) fn value_atom_term() -> Term {
    use std::sync::OnceLock;
    static VALUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = VALUE_ATOM
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"value").expect("value is a valid ASCII atom")
        })
        .clone();
    Term::atom(atom)
}

// ---------------------------------------------------------------------------
// Reduction cost constants
// ---------------------------------------------------------------------------
//
// The classically-*trapping* lists BIFs follow two scheduler shapes.
// `reverse/1,2`, `subtract/2`, and `member/2` retain process-owned continuation
// state and charge completed slices. Other proportional operations declare a
// `#[bif(cost = "len(argN) / D")]` cost (K3 Gap B,
// `docs/design/scheduler/reduction-cost-model.md`) and carry post-return reduction debt.
//
// The constant below is the residual flat charge for the *non-trapping* linear
// lists BIFs (`flatten/1`, `last/1`, `min/1`, `delete/2`, ...) -- the ones OTP
// itself does not make charge proportional reductions. A flat charge there is
// faithful to C BEAM, not an approximation. (The static `BIF_REGISTRY` in
// `dispatch.rs` carries this constant as registry metadata; the
// live reduction charge is the `#[bif]` cost model, not the legacy registry
// field.)

/// Flat reduction charge for the non-trapping O(n) linear list-traversal BIFs.
/// Other linear BIFs use a continuation or `len(argN) / D`; see the module
/// note above.
pub(crate) const LISTS_LINEAR_COST: u32 = 3;

/// Flat reduction charge for O(n log n) sort BIFs. See the module note above.
pub(crate) const LISTS_SORT_COST: u32 = 5;

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("selected lists admission has not installed another terminal")
}

// ---------------------------------------------------------------------------
// lists:reverse/2 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// `lists:reverse/2`: reverse `List1`, appending `Tail` as the new tail.
///
/// Reverses the first argument as a proper list and appends the second
/// argument as the new tail. `reverse([], T)` returns `T` unchanged.
///
/// # Errors
///
/// Raises `badarg` if the first argument is not a proper list.
///
/// OTP bounds each activation of `lists_reverse_alloc` to 40 cells per
/// reduction and traps with the remaining input plus accumulated output.
/// DREAM retains those terms in a process-owned continuation and bounds each
/// activation to one 4,000-reduction slice (160,000 cells).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "reverse",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_reverse_2(list: Term, tail: Term) -> Result<NativeOutcome, Exception> {
    Ok(start_reverse(list, tail))
}

/// Selected lexical `lists:reverse/2` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "reverse",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_reverse_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_reverse(
        YieldingRootSeed::Argument(0),
        YieldingRootSeed::Argument(1),
    ))
}

const REVERSE_CELLS_PER_REDUCTION: usize = 40;
const REVERSE_REDUCTIONS_PER_SLICE: usize = 4_000;
const REVERSE_CELLS_PER_SLICE: usize = REVERSE_CELLS_PER_REDUCTION * REVERSE_REDUCTIONS_PER_SLICE;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_reverse(list: Term, acc: Term) -> NativeOutcome {
    let mut continuation = Box::new(ReverseContinuation { list, acc });
    match continuation.resume() {
        YieldingBifStep::Yielded { reductions } => {
            charge_extra_reductions(reductions);
            NativeOutcome::Yielding(continuation)
        }
        YieldingBifStep::Complete { result, reductions } => {
            charge_extra_reductions(reductions);
            match result {
                Ok(value) => NativeOutcome::Return(value),
                Err(exception) => NativeOutcome::Except(exception),
            }
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct ReverseContinuation {
    list: Term,
    acc: Term,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl ReverseContinuation {
    fn reductions_for(cells: usize) -> u32 {
        (cells / REVERSE_CELLS_PER_REDUCTION)
            .try_into()
            .expect("one reverse slice is bounded to 4,000 reductions")
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for ReverseContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        for scanned in 0..REVERSE_CELLS_PER_SLICE {
            let current = std::mem::replace(&mut self.list, Term::nil());
            match current.into_repr_owned() {
                ReprOwned::Nil => {
                    return YieldingBifStep::Complete {
                        result: Ok(std::mem::replace(&mut self.acc, Term::nil())),
                        reductions: Self::reductions_for(scanned),
                    };
                }
                ReprOwned::Cons(head, tail) => {
                    let acc = std::mem::replace(&mut self.acc, Term::nil());
                    self.acc = Term::cons(head, acc);
                    self.list = tail;
                }
                other => {
                    self.list = Term::from_repr_owned(other);
                    return YieldingBifStep::Complete {
                        result: Err(Exception::badarg_no_interner()),
                        reductions: Self::reductions_for(scanned),
                    };
                }
            }
        }

        let result = match self.list.view() {
            ReprView::Nil => Some(Ok(std::mem::replace(&mut self.acc, Term::nil()))),
            ReprView::Cons(_, _) => None,
            _ => Some(Err(Exception::badarg_no_interner())),
        };
        match result {
            Some(result) => YieldingBifStep::Complete {
                result,
                reductions: REVERSE_REDUCTIONS_PER_SLICE as u32,
            },
            None => YieldingBifStep::Yielded {
                reductions: REVERSE_REDUCTIONS_PER_SLICE as u32,
            },
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new([&mut self.list, &mut self.acc].into_iter())
    }

    fn term_root_count(&self) -> usize {
        2
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_reverse(list: YieldingRootSeed, acc: YieldingRootSeed) -> YieldingBifStart {
    YieldingBifStart::new(ReverseSeed { list, acc })
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ReverseSeed {
    list: YieldingRootSeed,
    acc: YieldingRootSeed,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for ReverseSeed {
    fn root_seed_count(&self) -> usize {
        2
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [self.list, self.acc].get(index).copied()
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let [list, acc] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        Ok(Box::new(ReverseContinuation {
            list: *list,
            acc: *acc,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ReverseContinuation {
    list: YieldingRootId,
    acc: YieldingRootId,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ReverseContinuation {
    fn reductions_for(cells: usize) -> u32 {
        (cells / REVERSE_CELLS_PER_REDUCTION)
            .try_into()
            .expect("one reverse slice is bounded")
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_bool_atom(value: bool) -> erly_symbols::Atom {
    use std::sync::OnceLock;
    static TRUE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static FALSE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    if value {
        TRUE.get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("true is an ASCII atom"))
            .clone()
    } else {
        FALSE
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"false").expect("false is an ASCII atom")
            })
            .clone()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_return_bool(
    context: &mut YieldingResumeContext<'_>,
    value: bool,
) -> Result<(), YieldingResumeFailure> {
    context.return_term(&[], |builder, roots| {
        debug_assert!(roots.is_empty());
        let value = builder.atom(selected_bool_atom(value))?;
        builder.select_result(value)
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_cons_onto(
    context: &mut YieldingResumeContext<'_>,
    target: YieldingRootId,
    head: YieldingRootId,
) -> Result<(), YieldingResumeFailure> {
    context.replace_root(target, &[head, target], |builder, roots| {
        let head = builder.existing(
            roots
                .get(0)
                .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let tail = builder.existing(
            roots
                .get(1)
                .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let list = builder.cons(head, tail)?;
        builder.select_result(list)
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for ReverseContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        for scanned in 0..REVERSE_CELLS_PER_SLICE {
            match context.pop_list_root(self.list)? {
                YieldingListCell::Nil => {
                    context.return_root(self.acc)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions_for(scanned),
                    });
                }
                YieldingListCell::Improper => {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions_for(scanned),
                    });
                }
                YieldingListCell::Cons { head } => {
                    selected_cons_onto(context, self.acc, head)?;
                    context.release_root(head)?;
                }
            }
        }
        Ok(YieldingBifStep::Yielded {
            reductions: REVERSE_REDUCTIONS_PER_SLICE as u32,
        })
    }
}

// ---------------------------------------------------------------------------
// lists:reverse/1 -- OTP stdlib (Erlang-implemented, calls reverse/2)
// ---------------------------------------------------------------------------

/// `lists:reverse/1`: reverse a proper list.
///
/// OTP implements `reverse/1` in Erlang with explicit clauses, not as a thin
/// wrapper over the `reverse/2` BIF:
///
/// ```erlang
/// reverse([] = L) -> L;
/// reverse([_] = L) -> L;
/// reverse([A, B]) -> [B, A];
/// reverse([A, B | L]) -> lists:reverse(L, [B, A]).
/// ```
///
/// The clause structure dictates the exception class for non-conforming
/// inputs (verified on live OTP 28.3):
///
/// - A non-list, or a single-element improper list `[X | Y]` where `Y` is
///   not a list, matches no clause and raises `function_clause`.
/// - A two-or-more-element list with an improper tail (e.g. `[1, 2 | 3]`)
///   matches `[A, B | L]` and delegates to the `reverse/2` BIF, which raises
///   `badarg` on the non-list `L`.
/// - A proper list reverses normally.
///
/// Inputs of two or more cells delegate to the same bounded state machine as
/// `reverse/2`, after preserving these clause-specific edge cases.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "reverse",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_reverse_1(list: Term) -> Result<NativeOutcome, Exception> {
    // Clause 1: reverse([]) -> [].
    let (first, rest) = match list.into_repr_owned() {
        ReprOwned::Nil => return Ok(NativeOutcome::Return(Term::nil())),
        ReprOwned::Cons(cell_h, cell_t) => (cell_h, cell_t),
        // Non-list argument matches no clause.
        _ => return Err(Exception::function_clause_no_interner()),
    };
    // Clause 2: reverse([_]) -> [_] (single element, proper tail).
    let (second, tail) = match rest.into_repr_owned() {
        ReprOwned::Nil => {
            return Ok(NativeOutcome::Return(Term::cons(first, Term::nil())));
        }
        ReprOwned::Cons(cell_h, cell_t) => (cell_h, cell_t),
        // Single-element improper list `[X | Y]` matches no clause.
        _ => return Err(Exception::function_clause_no_interner()),
    };
    // Clauses 3 + 4: 2+ elements. `[A, B]` -> `[B, A]`; `[A, B | L]` ->
    // reverse(L, [B, A]). reverse/2 raises `badarg` on an improper `L`.
    let acc = Term::cons(second, Term::cons(first, Term::nil()));
    Ok(start_reverse(tail, acc))
}

/// Selected lexical `lists:reverse/1` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "reverse",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_reverse_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let visit = args.with_term_ref(0, |list| list.visit_list(2, |_| true));
    match visit {
        Ok(Ok(TermRefListVisit::Proper { elements: 0 | 1 })) => call
            .return_argument(args, 0)
            .unwrap_or_else(|_| selected_raise(call, ExceptionSpec::RustPanic)),
        Ok(Ok(TermRefListVisit::Limit { elements: 2 }))
        | Ok(Ok(TermRefListVisit::Proper { elements: 2 }))
        | Ok(Ok(TermRefListVisit::Improper { elements: 2 })) => {
            dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_reverse(
                YieldingRootSeed::Argument(0),
                YieldingRootSeed::Nil,
            ))
        }
        Ok(Ok(TermRefListVisit::Improper { elements: 0 | 1 })) => {
            selected_raise(call, ExceptionSpec::FunctionClause)
        }
        Ok(Ok(TermRefListVisit::Stopped { .. } | TermRefListVisit::Cycle { .. })) => {
            selected_raise(call, ExceptionSpec::RustPanic)
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_raise(call, ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => selected_raise(call, ExceptionSpec::RustPanic),
        Ok(Ok(
            TermRefListVisit::Proper { .. }
            | TermRefListVisit::Improper { .. }
            | TermRefListVisit::Limit { .. },
        )) => selected_raise(call, ExceptionSpec::RustPanic),
    }
}

// ---------------------------------------------------------------------------
// lists:append/2 -- OTP stdlib (Erlang-implemented as `L1 ++ L2`)
// ---------------------------------------------------------------------------

/// `lists:append/2`: concatenate two lists.
///
/// Equivalent to the `++` operator (`append(L1, L2) -> L1 ++ L2`).
///
/// # Errors
///
/// Raises `badarg` if the first argument is not a proper list.
///
/// OTP walks the LHS of `++` and charges one reduction per 32 elements copied;
/// this BIF uses the same cost shape.
#[dreamvm_bif_macro::bif(module = "lists", name = "append", arity = 2, cost = "len(arg1) / 32")]
pub fn bif_append_2(list1: Term, list2: Term) -> Result<Term, Exception> {
    // Collect list1 into a vector, then build list1 ++ list2.
    let elems = term_to_vec(&list1).ok_or_else(Exception::badarg_no_interner)?;
    let mut acc = list2;
    for elem in elems.into_iter().rev() {
        acc = Term::cons(elem, acc);
    }
    Ok(acc)
}

// ---------------------------------------------------------------------------
// lists:append/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:append/1`: concatenate a list of lists.
///
/// Mirrors OTP's three clauses:
///
/// ```text
/// append([E]) -> E;
/// append([H|T]) -> H ++ append(T);
/// append([]) -> [].
/// ```
///
/// - The LAST element is returned as-is via `append([E]) -> E`. It may be any
///   term, including an improper list or a non-list (verified against OTP
///   28.3: `lists:append([[1|2]]) -> [1|2]`, `lists:append([5]) -> 5`).
/// - Each non-last element `H` is joined via `H ++ append(T)` (`append/2`),
///   which requires `H` to be a proper list and raises `badarg` otherwise. The
///   right operand is taken as-is, so a final improper element flows through:
///   `lists:append([[1,2],[3|4]]) -> [1,2,3|4]`.
/// - A non-list or improper OUTER argument matches no clause and raises
///   `function_clause`.
///
/// # Errors
///
/// `badarg` for a non-proper-list non-last element; `function_clause` for a
/// non-list outer argument.
///
/// `append/1` is repeated `++` (`H ++ append(T)`), so OTP charges the same
/// one-reduction-per-32-joins cost.
#[dreamvm_bif_macro::bif(module = "lists", name = "append", arity = 1, cost = "len(arg1) / 32")]
pub fn bif_append_1(list_of_lists: Term) -> Result<Term, Exception> {
    append_1_inner(list_of_lists)
}

/// Core of `append/1`, mirroring the OTP clauses exactly.
///
/// `H ++ append(T)` is body-recursive, so it grows a stack one frame per
/// element of the outer list. In OTP that stack is on the process heap and is
/// bounded only by memory; putting it on the Rust call stack instead caps the
/// argument at whatever the scheduler thread's stack happens to allow and
/// aborts the OS process past it -- there is no exception to catch. The
/// unvisited spine is therefore held in explicit frames, exactly as
/// `flatten/1` already does.
///
/// The stack is collected first and consumed from the end because
/// `append([E]) -> E` returns the last element verbatim and every earlier
/// element is joined onto the result of the elements after it. Evaluation
/// order is unchanged: the deepest `append/2` still runs first, so an argument
/// with more than one bad element reports the same one it reported before.
fn append_1_inner(term: Term) -> Result<Term, Exception> {
    let mut heads: Vec<Term> = Vec::new();
    let mut cur = term;
    loop {
        match cur.into_repr_owned() {
            // append([]) -> []
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                heads.push(cell_h);
                cur = cell_t;
            }
            // Non-list outer argument, or an improper outer tail: no clause
            // matches -> function_clause.
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
    // append([]) -> []
    let Some(mut acc) = heads.pop() else {
        return Ok(Term::nil());
    };
    // `acc` is now the `append([E]) -> E` element, returned as-is whatever it
    // is. Each remaining element takes the `append([H|T]) -> H ++ append(T)`
    // clause, which requires `H` to be a proper list.
    while let Some(head) = heads.pop() {
        acc = bif_append_2_inner(head, acc)?;
    }
    Ok(acc)
}

// ---------------------------------------------------------------------------
// lists:concat/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:concat/1`: concatenate a list of atoms, integers, and strings into a
/// charlist.
///
/// Equivalent to `flatmap(fun thing_to_list/1, List)`. `thing_to_list/1`
/// converts an integer to its decimal digits, an atom to the codepoints of its
/// name (`atom_to_list/1`, one integer per character), and a list is passed
/// through as-is (assumed to be a string).
///
/// Returns a charlist (a list of integer codepoints), not an atom. For example,
/// `concat([doc, '/', file])` yields `[100,111,99,47,102,105,108,101]` (the
/// charlist `"doc/file"`). Accepts atoms, integers, floats, and string lists,
/// matching OTP's `thing_to_list/1` guards. Floats stringify via
/// `float_to_list/1` in its `[{scientific, 20}]` form, so
/// `concat([hello, 1.5])` is `"hello1.50000000000000000000e+00"`.
///
/// # Errors
///
/// A non-list outer argument and an unsupported element type raise
/// `function_clause`. A list element with an improper tail reaches
/// `flatmap/2`'s append boundary and raises `badarg`.
#[dreamvm_bif_macro::bif(module = "lists", name = "concat", arity = 1, cost = 3)]
pub fn bif_concat_1(things: Term) -> Result<Term, Exception> {
    let elems = term_to_vec(&things).ok_or_else(Exception::function_clause_no_interner)?;
    // Collect all codepoints via thing_to_list for each element.
    let mut codepoints: Vec<Term> = Vec::new();
    for elem in elems {
        thing_to_list(elem, &mut codepoints)?;
    }
    Ok(vec_to_list(codepoints))
}

/// `thing_to_list/1` helper, mirroring OTP's conversion guards.
///
/// Converts one element to its codepoint sequence and appends to `out`:
/// an integer yields its decimal representation, an atom yields one codepoint
/// per character of its name, and a list is appended as-is (string
/// passthrough).
/// Raises `function_clause` on an unsupported type. An improper list remains
/// a list under OTP 29's shallow `is_list/1` test, but fails with `badarg`
/// when `flatmap/2` tries to append it.
fn thing_to_list(elem: Term, out: &mut Vec<Term>) -> Result<(), Exception> {
    match elem.into_repr_owned() {
        ReprOwned::Atom(a) => {
            // CODEPOINTS, not UTF-8 bytes. `thing_to_list(X) when is_atom(X)`
            // is `atom_to_list/1`, which yields one integer per character:
            // `lists:concat(['ätöm'])` is `[228,116,246,109]` on OTP 29.0.5,
            // four elements, not the six bytes of its UTF-8 encoding. Iterating
            // `.bytes()` produced `[195,164,116,195,182,109]` and so a list of
            // the wrong LENGTH as well as the wrong contents, which `length/1`
            // and every pattern match downstream can see.
            for ch in a.atom().as_str().chars() {
                out.push(Term::from(ch as i64));
            }
            Ok(())
        }
        ReprOwned::Int(n) => {
            // integer_to_list semantics: decimal representation.
            let s = format!("{n}");
            for byte in s.bytes() {
                out.push(Term::from(byte as i64));
            }
            Ok(())
        }
        ReprOwned::BigInt(n) => {
            // `thing_to_list(X) when is_integer(X)` holds for bignums too, so a
            // boxed integer takes the same `integer_to_list/1` path as a small
            // one. Probed on the pinned OTP 29.0.5:
            // `lists:concat([1 bsl 62])` is `"4611686018427387904"`.
            let s = n.to_str_radix(10);
            for byte in s.bytes() {
                out.push(Term::from(byte as i64));
            }
            Ok(())
        }
        ReprOwned::Float(f) => {
            // float_to_list/1 semantics: C `%.20e` scientific form.
            // OTP source: `lib/stdlib/src/lists.erl:1285`
            // `thing_to_list(X) when is_float(X) -> float_to_list(X)`.
            let s = format_float_scientific(f, 20);
            for byte in s.bytes() {
                out.push(Term::from(byte as i64));
            }
            Ok(())
        }
        ReprOwned::Nil => {
            // Empty list: nothing to append.
            Ok(())
        }
        ReprOwned::Cons(cell_h, cell_t) => {
            // List element: append as-is (assumed to be a charlist/string).
            // Reconstruct the Cons term and walk it with term_to_vec.
            let list_term = Term::cons(cell_h, cell_t);
            let inner = term_to_vec(&list_term).ok_or_else(Exception::badarg_no_interner)?;
            out.extend(inner);
            Ok(())
        }
        _ => Err(Exception::function_clause_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// lists:flatten/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:flatten/1`: flatten a deep list.
///
/// Iteratively flattens nested lists; non-list elements are kept as-is.
///
/// # Errors
///
/// A non-list top-level argument fails OTP's `is_list(List)` guard and raises
/// `function_clause`, not `badarg` (verified against OTP 29.0.5).
#[dreamvm_bif_macro::bif(module = "lists", name = "flatten", arity = 1, cost = 3)]
pub fn bif_flatten_1(list: Term) -> Result<Term, Exception> {
    let mut result = Vec::new();
    do_flatten(list, &mut result)?;
    Ok(vec_to_list(result))
}

/// Iterative flatten helper: appends flattened elements into `out`.
///
/// Uses an explicit work stack (`Vec<Term>`) rather than recursion so that
/// deeply-nested or very long lists do not blow the Rust call stack. A
/// 100k-element flat list and a 10k-depth nested list are both handled safely.
///
/// The stack holds pending `Term` items to process, in reverse order (last
/// item on the stack is processed first). When we encounter a list element we
/// push its tail first and its head second (so head is processed next).
fn do_flatten(list: Term, out: &mut Vec<Term>) -> Result<(), Exception> {
    // Validate that the top-level input is a list (Nil or Cons).
    // OTP: `flatten(List) when is_list(List)` is the only clause -- a non-list
    // top-level argument fails the guard and raises `function_clause`, not
    // `badarg`. Verified against OTP 29.0.5: `lists:flatten(foo)`.
    match list.view() {
        ReprView::Nil | ReprView::Cons(_, _) => {}
        _ => return Err(Exception::function_clause_no_interner()),
    }
    // Work stack: each item is a Term awaiting processing.
    let mut stack: Vec<Term> = vec![list];
    while let Some(item) = stack.pop() {
        match item.into_repr_owned() {
            ReprOwned::Nil => {
                // End of a (sub)list: nothing to emit.
            }
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                // Push tail first so head is processed next.
                stack.push(tail);
                match head.view() {
                    ReprView::Cons(_, _) | ReprView::Nil => {
                        // Head is itself a list: push it to be flattened.
                        stack.push(head);
                    }
                    _ => {
                        out.push(head);
                    }
                }
            }
            _ => {
                // Non-list item encountered as a (sub)list tail: the input
                // contained an improper-list tail. OTP's `do_flatten` reaches
                // such a value with no matching clause (`[H|T]` / `[]`), which
                // raises `function_clause`, not `badarg`. Verified against OTP
                // 29.0.5: `lists:flatten([1,[2|3]])` and `lists:flatten([a|b])`.
                return Err(Exception::function_clause_no_interner());
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// lists:flatten/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:flatten/2`: flatten a deep list with `Tail` appended.
///
/// # Errors
///
/// OTP 29's `is_list/1` guard is shallow: `[]` and every cons term pass,
/// including an improper list such as `[a|b]`. The tail is therefore retained
/// exactly rather than traversed or repaired. A non-list/non-cons `List` or
/// `Tail` fails the guard and raises `function_clause`, not `badarg`.
#[dreamvm_bif_macro::bif(module = "lists", name = "flatten", arity = 2, cost = 3)]
pub fn bif_flatten_2(list: Term, mut tail: Term) -> Result<Term, Exception> {
    if !matches!(tail.view(), ReprView::Nil | ReprView::Cons(_, _)) {
        return Err(Exception::function_clause_no_interner());
    }
    let mut result = Vec::new();
    // `do_flatten` validates `List` (function_clause on a non-list / improper
    // tail), matching OTP's `is_list(List)` guard + `do_flatten` clauses.
    do_flatten(list, &mut result)?;
    // Build the flattened prefix directly onto the original tail. In
    // particular, `[3|tail]` must remain improper rather than being rejected
    // or reconstructed as a proper list.
    for elem in result.into_iter().rev() {
        tail = Term::cons(elem, tail);
    }
    Ok(tail)
}

// ---------------------------------------------------------------------------
// lists:last/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:last/1`: return the last element of a non-empty list.
///
/// This is a pure-Erlang function whose single head clause pattern-matches
/// `[E|Es]`, so every invalid input (an empty list or a non-list) raises
/// `function_clause`, not `badarg` (verified against OTP 28.3).
#[dreamvm_bif_macro::bif(module = "lists", name = "last", arity = 1, cost = 3)]
pub fn bif_last_1(list: Term) -> Result<Term, Exception> {
    // Must be non-empty.
    let mut cur = list;
    let mut last: Option<Term> = None;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Cons(cell_h, cell_t) => {
                last = Some(cell_h);
                cur = cell_t;
            }
            ReprOwned::Nil => {
                return last.ok_or_else(Exception::function_clause_no_interner);
            }
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:nth/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:nth/2`: return the Nth element of a list (1-indexed).
///
/// `N` is 1-indexed; `nth(1, L)` returns the head. Every invalid input raises
/// `function_clause` (no clause matches), never `badarg`: `N < 1`, a
/// non-integer `N`, a non-list, and `N > length` all fall through the head
/// guards or the recursion base (verified against OTP 28.3).
#[dreamvm_bif_macro::bif(module = "lists", name = "nth", arity = 2, cost = 3)]
pub fn bif_nth_2(n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = match n.view() {
        ReprView::Int(v) if v >= 1 => v as usize,
        _ => return Err(Exception::function_clause_no_interner()),
    };
    let mut cur = list;
    let mut remaining = n_int;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Cons(cell_h, cell_t) => {
                remaining -= 1;
                if remaining == 0 {
                    return Ok(cell_h);
                }
                cur = cell_t;
            }
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:nthtail/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:nthtail/2`: return the list after the first `N` elements (0-indexed).
///
/// `N = 0` returns the list unchanged. There is no `badarg` clause: `N < 0`, a
/// non-integer `N`, `N > length`, a non-list, or an improper tail all fail to
/// match a clause (or the recursion lands on `[]`) and raise `function_clause`
/// (verified against OTP 29.0.5).
#[dreamvm_bif_macro::bif(module = "lists", name = "nthtail", arity = 2, cost = 3)]
pub fn bif_nthtail_2(n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = match n.view() {
        ReprView::Int(v) if v >= 0 => v as usize,
        _ => return Err(Exception::function_clause_no_interner()),
    };
    if n_int == 0 {
        // OTP: nthtail(0, []) -> [] and nthtail(0, [_|_]=L) -> L. A non-list
        // (e.g. an improper or scalar argument) matches neither -> function_clause.
        match list.view() {
            ReprView::Nil | ReprView::Cons(_, _) => return Ok(list),
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
    let mut cur = list;
    let mut remaining = n_int;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Cons(_cell_h, cell_t) => {
                remaining -= 1;
                if remaining == 0 {
                    return Ok(cell_t);
                }
                cur = cell_t;
            }
            // Ran off the end (N > length) or hit an improper tail: OTP's
            // `nthtail_1` finds no matching clause -> function_clause.
            ReprOwned::Nil => return Err(Exception::function_clause_no_interner()),
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:prefix/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:prefix/2`: return `true` if `List1` is a prefix of `List2`.
///
/// Returns `true` or `false`. An improper second argument under an empty first
/// argument is `true`, because the guard OTP applies there is the shallow
/// `is_list/1`.
///
/// # Errors
///
/// Raises `function_clause` when either argument is not a list, and when an
/// improper tail is reached while the heads still match. `lists:prefix/2` is
/// defined by three clauses with no `badarg` path, so an unmatched shape leaves
/// the call with no clause to select.
#[dreamvm_bif_macro::bif(module = "lists", name = "prefix", arity = 2, cost = 3)]
pub fn bif_prefix_2(prefix: Term, list: Term) -> Result<Term, Exception> {
    let mut p = prefix;
    let mut l = list;
    loop {
        match (p.into_repr_owned(), l.into_repr_owned()) {
            (ReprOwned::Nil, ReprOwned::Nil) | (ReprOwned::Nil, ReprOwned::Cons(_, _)) => {
                return Ok(true_term());
            }
            (ReprOwned::Cons(pc_h, pc_t), ReprOwned::Cons(lc_h, lc_t)) => {
                if pc_h != lc_h {
                    return Ok(false_term());
                }
                p = pc_t;
                l = lc_t;
            }
            (ReprOwned::Cons(_, _), ReprOwned::Nil) => return Ok(false_term()),
            // Every remaining shape -- a non-list on either side, or an
            // improper tail reached while the heads matched -- fails all three
            // OTP clauses.
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:suffix/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:suffix/2`: return `true` if `List1` is a suffix of `List2`.
///
/// Computes `Delta = length(List) - length(Suffix)` and tests
/// `Delta >= 0 andalso nthtail(Delta, List) =:= Suffix`. Returns `true` or
/// `false`.
///
/// # Errors
///
/// Raises `badarg` on non-list arguments.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "suffix",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_suffix_2(suffix: Term, list: Term) -> Result<NativeOutcome, Exception> {
    Ok(start_suffix(suffix, list))
}

/// Selected lexical `lists:suffix/2` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "suffix",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_suffix_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_suffix())
}

const SUFFIX_CELLS_PER_REDUCTION: usize = 16;
const SUFFIX_REDUCTIONS_PER_SLICE: usize = 4_000;
const SUFFIX_CELLS_PER_SLICE: usize = SUFFIX_CELLS_PER_REDUCTION * SUFFIX_REDUCTIONS_PER_SLICE;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_suffix(suffix: Term, list: Term) -> NativeOutcome {
    let mut continuation = Box::new(SuffixContinuation {
        stage: SuffixStage::ReverseList,
        list,
        suffix,
        reversed_list: Term::nil(),
        reversed_suffix: Term::nil(),
    });
    match continuation.resume() {
        YieldingBifStep::Yielded { reductions } => {
            charge_extra_reductions(reductions);
            NativeOutcome::Yielding(continuation)
        }
        YieldingBifStep::Complete { result, reductions } => {
            charge_extra_reductions(reductions);
            match result {
                Ok(value) => NativeOutcome::Return(value),
                Err(exception) => NativeOutcome::Except(exception),
            }
        }
    }
}

#[derive(Clone, Copy)]
enum SuffixStage {
    ReverseList,
    ReverseSuffix,
    Compare,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct SuffixContinuation {
    stage: SuffixStage,
    list: Term,
    suffix: Term,
    reversed_list: Term,
    reversed_suffix: Term,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl SuffixContinuation {
    fn complete(result: Result<Term, Exception>, cells: usize) -> YieldingBifStep {
        YieldingBifStep::Complete {
            result,
            reductions: (cells / SUFFIX_CELLS_PER_REDUCTION) as u32,
        }
    }

    fn consume_reverse(cursor: &mut Term, reversed: &mut Term) {
        let current = std::mem::replace(cursor, Term::nil());
        let ReprOwned::Cons(head, tail) = current.into_repr_owned() else {
            unreachable!("caller validated a cons cursor");
        };
        let acc = std::mem::replace(reversed, Term::nil());
        *reversed = Term::cons(head, acc);
        *cursor = tail;
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for SuffixContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        let mut cells = 0;
        loop {
            match self.stage {
                SuffixStage::ReverseList => match self.list.view() {
                    ReprView::Nil => self.stage = SuffixStage::ReverseSuffix,
                    ReprView::Cons(_, _) if cells == SUFFIX_CELLS_PER_SLICE => {
                        return YieldingBifStep::Yielded {
                            reductions: SUFFIX_REDUCTIONS_PER_SLICE as u32,
                        };
                    }
                    ReprView::Cons(_, _) => {
                        Self::consume_reverse(&mut self.list, &mut self.reversed_list);
                        cells += 1;
                    }
                    _ => {
                        return Self::complete(Err(Exception::badarg_no_interner()), cells);
                    }
                },
                SuffixStage::ReverseSuffix => match self.suffix.view() {
                    ReprView::Nil => self.stage = SuffixStage::Compare,
                    ReprView::Cons(_, _) if cells == SUFFIX_CELLS_PER_SLICE => {
                        return YieldingBifStep::Yielded {
                            reductions: SUFFIX_REDUCTIONS_PER_SLICE as u32,
                        };
                    }
                    ReprView::Cons(_, _) => {
                        Self::consume_reverse(&mut self.suffix, &mut self.reversed_suffix);
                        cells += 1;
                    }
                    _ => {
                        return Self::complete(Err(Exception::badarg_no_interner()), cells);
                    }
                },
                SuffixStage::Compare => match self.reversed_suffix.view() {
                    ReprView::Nil => return Self::complete(Ok(true_term()), cells),
                    ReprView::Cons(_, _) if cells == SUFFIX_CELLS_PER_SLICE => {
                        return YieldingBifStep::Yielded {
                            reductions: SUFFIX_REDUCTIONS_PER_SLICE as u32,
                        };
                    }
                    ReprView::Cons(_, _) => {
                        let suffix = std::mem::replace(&mut self.reversed_suffix, Term::nil());
                        let ReprOwned::Cons(suffix_head, suffix_tail) = suffix.into_repr_owned()
                        else {
                            unreachable!("validated reversed suffix changed representation");
                        };
                        let list = std::mem::replace(&mut self.reversed_list, Term::nil());
                        let ReprOwned::Cons(list_head, list_tail) = list.into_repr_owned() else {
                            return Self::complete(Ok(false_term()), cells);
                        };
                        if suffix_head != list_head {
                            return Self::complete(Ok(false_term()), cells + 1);
                        }
                        self.reversed_suffix = suffix_tail;
                        self.reversed_list = list_tail;
                        cells += 1;
                    }
                    _ => unreachable!("reversed suffix is always a proper list"),
                },
            }
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new(
            [
                &mut self.list,
                &mut self.suffix,
                &mut self.reversed_list,
                &mut self.reversed_suffix,
            ]
            .into_iter(),
        )
    }

    fn term_root_count(&self) -> usize {
        4
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_suffix() -> YieldingBifStart {
    YieldingBifStart::new(SuffixSeed)
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SuffixSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SuffixSeed {
    fn root_seed_count(&self) -> usize {
        4
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [
            YieldingRootSeed::Argument(1),
            YieldingRootSeed::Argument(0),
            YieldingRootSeed::Nil,
            YieldingRootSeed::Nil,
        ]
        .get(index)
        .copied()
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let [list, suffix, reversed_list, reversed_suffix] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        Ok(Box::new(SuffixContinuation {
            stage: SuffixStage::ReverseList,
            list: *list,
            suffix: *suffix,
            reversed_list: *reversed_list,
            reversed_suffix: *reversed_suffix,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SuffixContinuation {
    stage: SuffixStage,
    list: YieldingRootId,
    suffix: YieldingRootId,
    reversed_list: YieldingRootId,
    reversed_suffix: YieldingRootId,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SuffixContinuation {
    fn complete(
        context: &mut YieldingResumeContext<'_>,
        value: bool,
        cells: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        selected_return_bool(context, value)?;
        Ok(YieldingBifStep::Complete {
            reductions: (cells / SUFFIX_CELLS_PER_REDUCTION) as u32,
        })
    }

    fn reverse_one(
        context: &mut YieldingResumeContext<'_>,
        cursor: YieldingRootId,
        reversed: YieldingRootId,
    ) -> Result<YieldingListCell, YieldingResumeFailure> {
        let cell = context.pop_list_root(cursor)?;
        if let YieldingListCell::Cons { head } = cell {
            selected_cons_onto(context, reversed, head)?;
            context.release_root(head)?;
        }
        Ok(cell)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SuffixContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut cells = 0;
        loop {
            match self.stage {
                SuffixStage::ReverseList => {
                    match Self::reverse_one(context, self.list, self.reversed_list)? {
                        YieldingListCell::Nil => self.stage = SuffixStage::ReverseSuffix,
                        YieldingListCell::Cons { .. } if cells == SUFFIX_CELLS_PER_SLICE => {
                            unreachable!()
                        }
                        YieldingListCell::Cons { .. } => {
                            cells += 1;
                            if cells == SUFFIX_CELLS_PER_SLICE {
                                return Ok(YieldingBifStep::Yielded {
                                    reductions: SUFFIX_REDUCTIONS_PER_SLICE as u32,
                                });
                            }
                        }
                        YieldingListCell::Improper => {
                            context.raise_badarg()?;
                            return Ok(YieldingBifStep::Complete {
                                reductions: (cells / SUFFIX_CELLS_PER_REDUCTION) as u32,
                            });
                        }
                    }
                }
                SuffixStage::ReverseSuffix => {
                    match Self::reverse_one(context, self.suffix, self.reversed_suffix)? {
                        YieldingListCell::Nil => self.stage = SuffixStage::Compare,
                        YieldingListCell::Cons { .. } => {
                            cells += 1;
                            if cells == SUFFIX_CELLS_PER_SLICE {
                                return Ok(YieldingBifStep::Yielded {
                                    reductions: SUFFIX_REDUCTIONS_PER_SLICE as u32,
                                });
                            }
                        }
                        YieldingListCell::Improper => {
                            context.raise_badarg()?;
                            return Ok(YieldingBifStep::Complete {
                                reductions: (cells / SUFFIX_CELLS_PER_REDUCTION) as u32,
                            });
                        }
                    }
                }
                SuffixStage::Compare => match context.pop_list_root(self.reversed_suffix)? {
                    YieldingListCell::Nil => return Self::complete(context, true, cells),
                    YieldingListCell::Improper => unreachable!("a built reversed suffix is proper"),
                    YieldingListCell::Cons { head: suffix_head } => {
                        match context.pop_list_root(self.reversed_list)? {
                            YieldingListCell::Cons { head: list_head } => {
                                let equal = context.roots_equal(
                                    suffix_head,
                                    list_head,
                                    YieldingEquality::Exact,
                                )?;
                                context.release_root(suffix_head)?;
                                context.release_root(list_head)?;
                                cells += 1;
                                if !equal {
                                    return Self::complete(context, false, cells);
                                }
                                if cells == SUFFIX_CELLS_PER_SLICE {
                                    return Ok(YieldingBifStep::Yielded {
                                        reductions: SUFFIX_REDUCTIONS_PER_SLICE as u32,
                                    });
                                }
                            }
                            YieldingListCell::Nil | YieldingListCell::Improper => {
                                context.release_root(suffix_head)?;
                                return Self::complete(context, false, cells);
                            }
                        }
                    }
                },
            }
        }
    }
}

// ---------------------------------------------------------------------------
// lists:subtract/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:subtract/2`: list difference (`L1 -- L2`).
///
/// Each element in `L2` removes the first matching occurrence in `L1`.
///
/// # Errors
///
/// Raises `badarg` on non-list arguments.
///
/// OTP splits subtraction into independently trapping list-length,
/// removal-set build, and result-sweep stages, with work divisors of 32
/// elements, 16 insertions, and 8 sweep checks per reduction. DREAM follows
/// those divisors in a process-owned continuation. Both input spines are fully
/// validated before a result is exposed, and every retained term remains
/// visible to process GC between scheduler turns.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "subtract",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_subtract_2(list1: Term, list2: Term) -> Result<NativeOutcome, Exception> {
    if !matches!(list1.view(), ReprView::Nil | ReprView::Cons(_, _))
        || !matches!(list2.view(), ReprView::Nil | ReprView::Cons(_, _))
    {
        return Err(Exception::badarg_no_interner());
    }
    Ok(start_subtract(list1, list2))
}

/// Selected lexical `lists:subtract/2` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "subtract",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_subtract_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_subtract())
}

const SUBTRACT_REDUCTIONS_PER_SLICE: usize = 4_000;
const SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION: usize = 32;
const SUBTRACT_INSERTIONS_PER_REDUCTION: usize = 16;
const SUBTRACT_SWEEP_CHECKS_PER_REDUCTION: usize = 8;
// DREAM assembles the kept prefix after the sweep instead of mutating a heap
// tail pointer in place. Bound that extra phase with OTP's conservative
// allocation-path rate used by `lists_append_alloc`/`lists_reverse_alloc`.
const SUBTRACT_RESULT_CELLS_PER_REDUCTION: usize = 40;

#[derive(Clone, Copy)]
enum SubtractStage {
    ValidateLhs,
    CollectRhs,
    BuildRemovals,
    SweepLhs,
    BuildResult,
}

struct RemovalEntry {
    rhs_index: usize,
    remaining: usize,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct SubtractContinuation {
    stage: SubtractStage,
    lhs_original: Term,
    lhs_cursor: Term,
    rhs_cursor: Term,
    rhs_values: Vec<Term>,
    removals: HashMap<u64, Vec<RemovalEntry>>,
    build_index: usize,
    removals_remaining: usize,
    kept: Vec<Term>,
    result: Term,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_subtract(lhs: Term, rhs: Term) -> NativeOutcome {
    let mut continuation = Box::new(SubtractContinuation {
        stage: SubtractStage::ValidateLhs,
        lhs_original: lhs.clone(),
        lhs_cursor: lhs,
        rhs_cursor: rhs,
        rhs_values: Vec::new(),
        removals: HashMap::new(),
        build_index: 0,
        removals_remaining: 0,
        kept: Vec::new(),
        result: Term::nil(),
    });
    match continuation.resume() {
        YieldingBifStep::Yielded { reductions } => {
            charge_extra_reductions(reductions);
            NativeOutcome::Yielding(continuation)
        }
        YieldingBifStep::Complete { result, reductions } => {
            charge_extra_reductions(reductions);
            match result {
                Ok(value) => NativeOutcome::Return(value),
                Err(exception) => NativeOutcome::Except(exception),
            }
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn subtract_term_hash(term: &Term) -> u64 {
    let mut hasher = DefaultHasher::new();
    term.hash(&mut hasher);
    hasher.finish()
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl SubtractContinuation {
    fn operation_limit(reductions: usize, operations_per_reduction: usize) -> usize {
        (SUBTRACT_REDUCTIONS_PER_SLICE - reductions) * operations_per_reduction
    }

    fn charge(reductions: &mut usize, operations: usize, operations_per_reduction: usize) {
        *reductions += operations / operations_per_reduction;
    }

    fn yielded(reductions: usize) -> YieldingBifStep {
        YieldingBifStep::Yielded {
            reductions: reductions
                .try_into()
                .expect("one subtract slice is bounded to 4,000 reductions"),
        }
    }

    fn failed(reductions: usize) -> YieldingBifStep {
        YieldingBifStep::Complete {
            result: Err(Exception::badarg_no_interner()),
            reductions: reductions
                .try_into()
                .expect("one subtract slice is bounded to 4,000 reductions"),
        }
    }

    fn completed(&mut self, reductions: usize) -> YieldingBifStep {
        YieldingBifStep::Complete {
            result: Ok(std::mem::replace(&mut self.result, Term::nil())),
            reductions: reductions
                .try_into()
                .expect("one subtract slice is bounded to 4,000 reductions"),
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for SubtractContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        let mut reductions = 0usize;

        loop {
            match self.stage {
                SubtractStage::ValidateLhs => {
                    if matches!(self.lhs_cursor.view(), ReprView::Nil) {
                        self.stage = SubtractStage::CollectRhs;
                        continue;
                    }
                    if !matches!(self.lhs_cursor.view(), ReprView::Cons(_, _)) {
                        return Self::failed(reductions);
                    }

                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION);
                    if limit == 0 {
                        return Self::yielded(reductions);
                    }
                    let mut scanned = 0usize;
                    while scanned < limit {
                        let current = std::mem::replace(&mut self.lhs_cursor, Term::nil());
                        match current.into_repr_owned() {
                            ReprOwned::Cons(_, tail) => {
                                self.lhs_cursor = tail;
                                scanned += 1;
                            }
                            ReprOwned::Nil => break,
                            other => {
                                self.lhs_cursor = Term::from_repr_owned(other);
                                Self::charge(
                                    &mut reductions,
                                    scanned,
                                    SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION,
                                );
                                return Self::failed(reductions);
                            }
                        }
                    }
                    Self::charge(
                        &mut reductions,
                        scanned,
                        SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION,
                    );
                    match self.lhs_cursor.view() {
                        ReprView::Nil => self.stage = SubtractStage::CollectRhs,
                        ReprView::Cons(_, _) => return Self::yielded(reductions),
                        _ => return Self::failed(reductions),
                    }
                }
                SubtractStage::CollectRhs => {
                    if matches!(self.rhs_cursor.view(), ReprView::Nil) {
                        if self.rhs_values.is_empty()
                            || matches!(self.lhs_original.view(), ReprView::Nil)
                        {
                            self.result = self.lhs_original.clone();
                            return self.completed(reductions);
                        }
                        self.removals_remaining = self.rhs_values.len();
                        self.stage = SubtractStage::BuildRemovals;
                        continue;
                    }
                    if !matches!(self.rhs_cursor.view(), ReprView::Cons(_, _)) {
                        return Self::failed(reductions);
                    }

                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION);
                    if limit == 0 {
                        return Self::yielded(reductions);
                    }
                    let mut scanned = 0usize;
                    while scanned < limit {
                        let current = std::mem::replace(&mut self.rhs_cursor, Term::nil());
                        match current.into_repr_owned() {
                            ReprOwned::Cons(head, tail) => {
                                self.rhs_values.push(head);
                                self.rhs_cursor = tail;
                                scanned += 1;
                            }
                            ReprOwned::Nil => break,
                            other => {
                                self.rhs_cursor = Term::from_repr_owned(other);
                                Self::charge(
                                    &mut reductions,
                                    scanned,
                                    SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION,
                                );
                                return Self::failed(reductions);
                            }
                        }
                    }
                    Self::charge(
                        &mut reductions,
                        scanned,
                        SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION,
                    );
                    match self.rhs_cursor.view() {
                        ReprView::Nil => {}
                        ReprView::Cons(_, _) => return Self::yielded(reductions),
                        _ => return Self::failed(reductions),
                    }
                }
                SubtractStage::BuildRemovals => {
                    if self.build_index == self.rhs_values.len() {
                        self.lhs_cursor = self.lhs_original.clone();
                        self.stage = SubtractStage::SweepLhs;
                        continue;
                    }

                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_INSERTIONS_PER_REDUCTION);
                    if limit == 0 {
                        return Self::yielded(reductions);
                    }
                    let end = self
                        .build_index
                        .saturating_add(limit)
                        .min(self.rhs_values.len());
                    let start = self.build_index;
                    let rhs_values = &self.rhs_values;
                    let removals = &mut self.removals;
                    while self.build_index < end {
                        let rhs_index = self.build_index;
                        let value = &rhs_values[rhs_index];
                        let bucket = removals.entry(subtract_term_hash(value)).or_default();
                        if let Some(entry) = bucket
                            .iter_mut()
                            .find(|entry| rhs_values[entry.rhs_index] == *value)
                        {
                            entry.remaining += 1;
                        } else {
                            bucket.push(RemovalEntry {
                                rhs_index,
                                remaining: 1,
                            });
                        }
                        self.build_index += 1;
                    }
                    Self::charge(
                        &mut reductions,
                        self.build_index - start,
                        SUBTRACT_INSERTIONS_PER_REDUCTION,
                    );
                    if self.build_index < self.rhs_values.len() {
                        return Self::yielded(reductions);
                    }
                }
                SubtractStage::SweepLhs => {
                    if self.removals_remaining == 0 {
                        self.result = std::mem::replace(&mut self.lhs_cursor, Term::nil());
                        self.stage = SubtractStage::BuildResult;
                        continue;
                    }
                    if matches!(self.lhs_cursor.view(), ReprView::Nil) {
                        self.stage = SubtractStage::BuildResult;
                        continue;
                    }

                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_SWEEP_CHECKS_PER_REDUCTION);
                    if limit == 0 {
                        return Self::yielded(reductions);
                    }
                    let mut checked = 0usize;
                    while checked < limit && self.removals_remaining > 0 {
                        let current = std::mem::replace(&mut self.lhs_cursor, Term::nil());
                        let (head, tail) = match current.into_repr_owned() {
                            ReprOwned::Cons(head, tail) => (head, tail),
                            ReprOwned::Nil => break,
                            other => {
                                self.lhs_cursor = Term::from_repr_owned(other);
                                return Self::failed(reductions);
                            }
                        };
                        self.lhs_cursor = tail;
                        let hash = subtract_term_hash(&head);
                        let mut removed = false;
                        if let Some(bucket) = self.removals.get_mut(&hash) {
                            for entry in bucket {
                                if entry.remaining > 0 && self.rhs_values[entry.rhs_index] == head {
                                    entry.remaining -= 1;
                                    self.removals_remaining -= 1;
                                    removed = true;
                                    break;
                                }
                            }
                        }
                        if !removed {
                            self.kept.push(head);
                        }
                        checked += 1;
                    }
                    Self::charge(
                        &mut reductions,
                        checked,
                        SUBTRACT_SWEEP_CHECKS_PER_REDUCTION,
                    );
                    if self.removals_remaining == 0 {
                        self.result = std::mem::replace(&mut self.lhs_cursor, Term::nil());
                        self.stage = SubtractStage::BuildResult;
                    } else {
                        match self.lhs_cursor.view() {
                            ReprView::Nil => self.stage = SubtractStage::BuildResult,
                            ReprView::Cons(_, _) => return Self::yielded(reductions),
                            _ => return Self::failed(reductions),
                        }
                    }
                }
                SubtractStage::BuildResult => {
                    if self.kept.is_empty() {
                        return self.completed(reductions);
                    }
                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_RESULT_CELLS_PER_REDUCTION);
                    if limit == 0 {
                        return Self::yielded(reductions);
                    }
                    let built = limit.min(self.kept.len());
                    for _ in 0..built {
                        let head = self.kept.pop().expect("subtract kept prefix is non-empty");
                        let tail = std::mem::replace(&mut self.result, Term::nil());
                        self.result = Term::cons(head, tail);
                    }
                    Self::charge(&mut reductions, built, SUBTRACT_RESULT_CELLS_PER_REDUCTION);
                    if !self.kept.is_empty() {
                        return Self::yielded(reductions);
                    }
                }
            }
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        let Self {
            lhs_original,
            lhs_cursor,
            rhs_cursor,
            rhs_values,
            kept,
            result,
            ..
        } = self;
        Box::new(
            [lhs_original, lhs_cursor, rhs_cursor, result]
                .into_iter()
                .chain(rhs_values.iter_mut())
                .chain(kept.iter_mut()),
        )
    }

    fn term_root_count(&self) -> usize {
        4 + self.rhs_values.len() + self.kept.len()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_subtract() -> YieldingBifStart {
    YieldingBifStart::new(SubtractSeed)
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SubtractSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SubtractSeed {
    fn root_seed_count(&self) -> usize {
        4
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [
            YieldingRootSeed::Argument(0),
            YieldingRootSeed::Argument(0),
            YieldingRootSeed::Argument(1),
            YieldingRootSeed::Nil,
        ]
        .get(index)
        .copied()
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let [lhs_original, lhs_cursor, rhs_cursor, result] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        Ok(Box::new(SubtractContinuation {
            stage: SubtractStage::ValidateLhs,
            lhs_original: *lhs_original,
            lhs_cursor: *lhs_cursor,
            rhs_cursor: *rhs_cursor,
            rhs_values: Vec::new(),
            removals: HashMap::new(),
            build_index: 0,
            removals_remaining: 0,
            kept: Vec::new(),
            result: *result,
            lhs_was_empty: true,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SubtractContinuation {
    stage: SubtractStage,
    lhs_original: YieldingRootId,
    lhs_cursor: YieldingRootId,
    rhs_cursor: YieldingRootId,
    rhs_values: Vec<YieldingRootId>,
    removals: HashMap<u64, Vec<RemovalEntry>>,
    build_index: usize,
    removals_remaining: usize,
    kept: Vec<YieldingRootId>,
    result: YieldingRootId,
    lhs_was_empty: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SubtractContinuation {
    fn operation_limit(reductions: usize, operations_per_reduction: usize) -> usize {
        (SUBTRACT_REDUCTIONS_PER_SLICE - reductions) * operations_per_reduction
    }
    fn charge(reductions: &mut usize, operations: usize, operations_per_reduction: usize) {
        *reductions += operations / operations_per_reduction;
    }
    fn yielded(reductions: usize) -> YieldingBifStep {
        YieldingBifStep::Yielded {
            reductions: reductions
                .try_into()
                .expect("one subtract slice is bounded"),
        }
    }
    fn failed(
        context: &mut YieldingResumeContext<'_>,
        reductions: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete {
            reductions: reductions
                .try_into()
                .expect("one subtract slice is bounded"),
        })
    }
    fn completed(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reductions: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.return_root(self.result)?;
        Ok(YieldingBifStep::Complete {
            reductions: reductions
                .try_into()
                .expect("one subtract slice is bounded"),
        })
    }
    fn replace_with(
        context: &mut YieldingResumeContext<'_>,
        target: YieldingRootId,
        source: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        context.replace_root(target, &[source], |builder, roots| {
            let value = builder.existing(
                roots
                    .get(0)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            builder.select_result(value)
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SubtractContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut reductions = 0usize;
        loop {
            match self.stage {
                SubtractStage::ValidateLhs => {
                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION);
                    if limit == 0 {
                        return Ok(Self::yielded(reductions));
                    }
                    let mut scanned = 0;
                    while scanned < limit {
                        match context.pop_list_root(self.lhs_cursor)? {
                            YieldingListCell::Cons { head } => {
                                self.lhs_was_empty = false;
                                context.release_root(head)?;
                                scanned += 1;
                            }
                            YieldingListCell::Nil => break,
                            YieldingListCell::Improper => {
                                Self::charge(
                                    &mut reductions,
                                    scanned,
                                    SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION,
                                );
                                return Self::failed(context, reductions);
                            }
                        }
                    }
                    Self::charge(
                        &mut reductions,
                        scanned,
                        SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION,
                    );
                    if scanned < limit {
                        self.stage = SubtractStage::CollectRhs;
                    } else {
                        return Ok(Self::yielded(reductions));
                    }
                }
                SubtractStage::CollectRhs => {
                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION);
                    if limit == 0 {
                        return Ok(Self::yielded(reductions));
                    }
                    let mut scanned = 0;
                    while scanned < limit {
                        self.rhs_values
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        match context.pop_list_root(self.rhs_cursor)? {
                            YieldingListCell::Cons { head } => {
                                self.rhs_values.push(head);
                                scanned += 1;
                            }
                            YieldingListCell::Nil => break,
                            YieldingListCell::Improper => {
                                Self::charge(
                                    &mut reductions,
                                    scanned,
                                    SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION,
                                );
                                return Self::failed(context, reductions);
                            }
                        }
                    }
                    Self::charge(
                        &mut reductions,
                        scanned,
                        SUBTRACT_LENGTH_ELEMENTS_PER_REDUCTION,
                    );
                    if scanned == limit {
                        return Ok(Self::yielded(reductions));
                    }
                    if self.rhs_values.is_empty() || self.lhs_was_empty {
                        Self::replace_with(context, self.result, self.lhs_original)?;
                        return self.completed(context, reductions);
                    }
                    self.removals_remaining = self.rhs_values.len();
                    self.stage = SubtractStage::BuildRemovals;
                }
                SubtractStage::BuildRemovals => {
                    if self.build_index == self.rhs_values.len() {
                        Self::replace_with(context, self.lhs_cursor, self.lhs_original)?;
                        self.stage = SubtractStage::SweepLhs;
                        continue;
                    }
                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_INSERTIONS_PER_REDUCTION);
                    if limit == 0 {
                        return Ok(Self::yielded(reductions));
                    }
                    let end = self
                        .build_index
                        .saturating_add(limit)
                        .min(self.rhs_values.len());
                    let start = self.build_index;
                    while self.build_index < end {
                        let rhs_index = self.build_index;
                        let value = self.rhs_values[rhs_index];
                        let hash = context.root_hash(value)?;
                        self.removals
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        let bucket = self.removals.entry(hash).or_default();
                        bucket
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        let mut found = false;
                        for entry in bucket.iter_mut() {
                            if context.roots_equal(
                                self.rhs_values[entry.rhs_index],
                                value,
                                YieldingEquality::Exact,
                            )? {
                                entry.remaining += 1;
                                found = true;
                                break;
                            }
                        }
                        if !found {
                            bucket.push(RemovalEntry {
                                rhs_index,
                                remaining: 1,
                            });
                        }
                        self.build_index += 1;
                    }
                    Self::charge(
                        &mut reductions,
                        self.build_index - start,
                        SUBTRACT_INSERTIONS_PER_REDUCTION,
                    );
                    if self.build_index < self.rhs_values.len() {
                        return Ok(Self::yielded(reductions));
                    }
                }
                SubtractStage::SweepLhs => {
                    if self.removals_remaining == 0 {
                        Self::replace_with(context, self.result, self.lhs_cursor)?;
                        self.stage = SubtractStage::BuildResult;
                        continue;
                    }
                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_SWEEP_CHECKS_PER_REDUCTION);
                    if limit == 0 {
                        return Ok(Self::yielded(reductions));
                    }
                    let mut checked = 0;
                    let mut ended = false;
                    while checked < limit && self.removals_remaining > 0 {
                        self.kept
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        let head = match context.pop_list_root(self.lhs_cursor)? {
                            YieldingListCell::Cons { head } => head,
                            YieldingListCell::Nil => {
                                ended = true;
                                break;
                            }
                            YieldingListCell::Improper => return Self::failed(context, reductions),
                        };
                        let hash = context.root_hash(head)?;
                        let mut removed = false;
                        if let Some(bucket) = self.removals.get_mut(&hash) {
                            for entry in bucket {
                                if entry.remaining > 0
                                    && context.roots_equal(
                                        self.rhs_values[entry.rhs_index],
                                        head,
                                        YieldingEquality::Exact,
                                    )?
                                {
                                    entry.remaining -= 1;
                                    self.removals_remaining -= 1;
                                    removed = true;
                                    break;
                                }
                            }
                        }
                        if removed {
                            context.release_root(head)?;
                        } else {
                            self.kept.push(head);
                        }
                        checked += 1;
                    }
                    Self::charge(
                        &mut reductions,
                        checked,
                        SUBTRACT_SWEEP_CHECKS_PER_REDUCTION,
                    );
                    if self.removals_remaining == 0 {
                        Self::replace_with(context, self.result, self.lhs_cursor)?;
                        self.stage = SubtractStage::BuildResult;
                    } else if ended {
                        self.stage = SubtractStage::BuildResult;
                    } else {
                        return Ok(Self::yielded(reductions));
                    }
                }
                SubtractStage::BuildResult => {
                    if self.kept.is_empty() {
                        return self.completed(context, reductions);
                    }
                    let limit =
                        Self::operation_limit(reductions, SUBTRACT_RESULT_CELLS_PER_REDUCTION);
                    if limit == 0 {
                        return Ok(Self::yielded(reductions));
                    }
                    let built = limit.min(self.kept.len());
                    for _ in 0..built {
                        let head = self.kept.pop().expect("subtract kept prefix is non-empty");
                        selected_cons_onto(context, self.result, head)?;
                        context.release_root(head)?;
                    }
                    Self::charge(&mut reductions, built, SUBTRACT_RESULT_CELLS_PER_REDUCTION);
                    if !self.kept.is_empty() {
                        return Ok(Self::yielded(reductions));
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// lists:delete/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:delete/2`: remove the first occurrence of `Elem` from `List`.
///
/// Mirrors OTP's `delete(Item, [Item|Rest]) -> Rest;
/// delete(Item, [H|Rest]) -> [H|delete(Item, Rest)]; delete(_, []) -> []`.
/// Returns the list with the first occurrence removed, or the list unchanged
/// if `Elem` is absent.
#[dreamvm_bif_macro::bif(module = "lists", name = "delete", arity = 2, cost = 3)]
pub fn bif_delete_2(elem: Term, list: Term) -> Result<Term, Exception> {
    // OTP returns immediately when the first head matches, even if the
    // remaining tail is improper. It reaches `function_clause` only when the
    // traversal encounters a non-list tail before finding the item.
    let Some(pos) = scan_delete_match(&elem, &list)? else {
        return Ok(list);
    };
    let (prefix, suffix) = split_drop_at_owned_badarg(list, pos)?;
    let mut rest = suffix;
    for p in prefix.into_iter().rev() {
        rest = Term::cons(p, rest);
    }
    Ok(rest)
}

// ---------------------------------------------------------------------------
// lists:droplast/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:droplast/1`: return all but the last element of a list.
///
/// Pure-Erlang clauses with no `[]` head, so every invalid input (an empty
/// list or a non-list) raises `function_clause`, not `badarg` (verified against
/// OTP 28.3).
#[dreamvm_bif_macro::bif(module = "lists", name = "droplast", arity = 1, cost = 3)]
pub fn bif_droplast_1(list: Term) -> Result<Term, Exception> {
    let mut elems = term_to_vec(&list).ok_or_else(Exception::function_clause_no_interner)?;
    if elems.is_empty() {
        return Err(Exception::function_clause_no_interner());
    }
    elems.pop();
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:duplicate/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:duplicate/2`: return a list of `N` copies of `Elem`.
///
/// OTP's only clause guards `is_integer(N), N >= 0`; `N < 0` or a non-integer
/// `N` fails the guard with no `badarg` fall-through and raises
/// `function_clause` (verified against OTP 29.0.5).
///
/// A non-negative *bignum* `N` passes that guard -- `is_integer/1` is true for
/// bignums -- so `function_clause` would be a false report that the guard
/// failed. OTP enters the loop and exhausts memory building the list; the
/// honest equivalent is `system_limit`, the same correctness bound `seq/2,3`
/// applies to a count DREAM cannot build.
#[dreamvm_bif_macro::bif(module = "lists", name = "duplicate", arity = 2, cost = 3)]
pub fn bif_duplicate_2(n: Term, elem: Term) -> Result<Term, Exception> {
    let count = match n.view() {
        ReprView::Int(v) if v >= 0 => v as usize,
        ReprView::BigInt(v) if !matches!(v.sign(), num_bigint::Sign::Minus) => {
            return Err(Exception::system_limit_no_interner());
        }
        _ => return Err(Exception::function_clause_no_interner()),
    };
    let elems: Vec<Term> = (0..count).map(|_| elem.clone()).collect();
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:min/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:min/1`: return the minimum element of a non-empty list.
///
/// Uses BEAM arithmetic term ordering. Numerically equal integers and floats
/// compare equal, and the strict OTP loop therefore retains the first
/// representative. A single head clause matches `[H|T]`, so every invalid
/// input (an empty list or a non-list) raises `function_clause`, not `badarg`.
#[dreamvm_bif_macro::bif(module = "lists", name = "min", arity = 1, cost = 3)]
pub fn bif_min_1(list: Term) -> Result<Term, Exception> {
    extremum(&list, std::cmp::Ordering::Less)
}

/// Shared spine walk for `min/1` and `max/1`.
///
/// `keep` is the comparison against the running extremum that replaces it:
/// `Less` for `min/1`, `Greater` for `max/1`. Both OTP loops test strictly, so
/// a tie keeps the element seen first.
///
/// The walk borrows the spine and holds a borrow of the running extremum,
/// cloning exactly once on the way out. Both earlier shapes did more work than
/// the question needs: materialising into a `Vec<Term>` allocated a vector the
/// size of the input and cloned every element, and consuming the spine through
/// `into_repr_owned` traded that for per-cell ownership churn that measured
/// worse than the vector it replaced.
fn extremum(list: &Term, keep: std::cmp::Ordering) -> Result<Term, Exception> {
    let mut cur: &Term = list;
    let mut best: Option<&Term> = None;
    loop {
        match cur.view() {
            // The terminating clause returns the accumulated extremum. An
            // empty input never reaches an accumulator: `min([])` matches no
            // clause, because the only head is `[H|T]`.
            ReprView::Nil => {
                return best
                    .cloned()
                    .ok_or_else(Exception::function_clause_no_interner);
            }
            ReprView::Cons(head, tail) => {
                best = Some(match best {
                    Some(b) if head.cmp_arith(b) != keep => b,
                    _ => head,
                });
                cur = tail;
            }
            // A non-list argument or an improper tail matches no clause.
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:max/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:max/1`: return the maximum element of a non-empty list.
///
/// Uses BEAM arithmetic term ordering. Numerically equal integers and floats
/// compare equal, and the strict OTP loop therefore retains the first
/// representative. A single head clause matches `[H|T]`, so every invalid
/// input (an empty list or a non-list) raises `function_clause`, not `badarg`.
#[dreamvm_bif_macro::bif(module = "lists", name = "max", arity = 1, cost = 3)]
pub fn bif_max_1(list: Term) -> Result<Term, Exception> {
    extremum(&list, std::cmp::Ordering::Greater)
}

// ---------------------------------------------------------------------------
// lists:sum/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:sum/1`: return the sum of all elements in a numeric list.
///
/// Mirrors OTP's accumulator clauses:
///
/// ```erlang
/// sum(L)          -> sum(L, 0).
/// sum([H|T], Sum) -> sum(T, Sum + H);
/// sum([], Sum)    -> Sum.
/// ```
///
/// # Errors
///
/// The clause structure dictates the exception class (verified on OTP 28.3):
///
/// - A non-number element makes `Sum + H` fail and raises `badarith`.
/// - A non-list argument, or an improper tail (e.g. `[1, 2 | 3]`), reaches a
///   non-`[H|T]`/non-`[]` value in `sum/2`, matches no clause, and raises
///   `function_clause`.
///
/// Float elements promote the accumulator to a float (BEAM mixed arithmetic);
/// integers overflowing `i64` promote to bignum.
#[dreamvm_bif_macro::bif(module = "lists", name = "sum", arity = 1, cost = 3)]
pub fn bif_sum_1(list: Term) -> Result<Term, Exception> {
    // Accumulator starts at the small integer 0, exactly as OTP's `sum(L, 0)`.
    let mut acc = Term::from(0i64);
    let mut cur = list;
    loop {
        match cur.into_repr_owned() {
            // sum([], Sum) -> Sum.
            ReprOwned::Nil => return Ok(acc),
            // sum([H|T], Sum) -> sum(T, Sum + H).
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, rest) = (cell_h, cell_t);
                acc = add_terms(&acc, &head)?;
                cur = rest;
            }
            // A non-list argument or improper tail matches no sum/2 clause.
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:zip/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:zip/2`: zip two equal-length lists into a list of 2-tuples.
///
/// Since OTP 26, `zip` is pure Erlang whose only matching clauses for the
/// default `fail` mode are `zip([X|Xs],[Y|Ys],_)` and `zip([],[],fail)`. Any
/// other shape (unequal lengths, an improper tail, or a non-list argument)
/// matches no clause and raises `function_clause`, not `badarg`. Both spines
/// are walked in lockstep and `function_clause` is raised the moment a
/// clause-match would fail.
#[dreamvm_bif_macro::bif(module = "lists", name = "zip", arity = 2, cost = 3)]
pub fn bif_zip_2(xs: Term, ys: Term) -> Result<Term, Exception> {
    let mut pairs = Vec::new();
    let mut cx: &Term = &xs;
    let mut cy: &Term = &ys;
    loop {
        match (cx.view(), cy.view()) {
            (ReprView::Cons(xh, xt), ReprView::Cons(yh, yt)) => {
                pairs.push(Term::tuple(vec![xh.clone(), yh.clone()]));
                cx = xt;
                cy = yt;
            }
            (ReprView::Nil, ReprView::Nil) => return Ok(vec_to_list(pairs)),
            // Unequal length, improper tail, or non-list arg: no zip clause
            // matches -> function_clause (OTP lists.erl:786-800).
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:unzip/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:unzip/1`: unzip a list of 2-tuples into two lists.
///
/// The only matching clauses are `unzip([{X,Y}|Ts],Xs,Ys)` and
/// `unzip([],Xs,Ys)`. A non-list argument, an improper tail, or an element
/// that is not a 2-tuple matches no clause and raises `function_clause`, not
/// `badarg`.
#[dreamvm_bif_macro::bif(module = "lists", name = "unzip", arity = 1, cost = 3)]
pub fn bif_unzip_1(list: Term) -> Result<Term, Exception> {
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    let mut cur: &Term = &list;
    loop {
        match cur.view() {
            ReprView::Nil => {
                return Ok(Term::tuple(vec![vec_to_list(xs), vec_to_list(ys)]));
            }
            ReprView::Cons(head, tail) => match head.view() {
                ReprView::Tuple(v) if v.len() == 2 => {
                    xs.push(v[0].clone());
                    ys.push(v[1].clone());
                    cur = tail;
                }
                _ => return Err(Exception::function_clause_no_interner()),
            },
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:zip3/3 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:zip3/3`: zip three equal-length lists into a list of 3-tuples.
///
/// As with `zip/2`, the only clauses matching the default `fail` mode are
/// `zip3([X|Xs],[Y|Ys],[Z|Zs],_)` and `zip3([],[],[],fail)`. Unequal lengths,
/// an improper tail, or a non-list argument match no clause and raise
/// `function_clause`, not `badarg`.
#[dreamvm_bif_macro::bif(module = "lists", name = "zip3", arity = 3, cost = 3)]
pub fn bif_zip3_3(xs: Term, ys: Term, zs: Term) -> Result<Term, Exception> {
    let mut triples = Vec::new();
    let mut cx: &Term = &xs;
    let mut cy: &Term = &ys;
    let mut cz: &Term = &zs;
    loop {
        match (cx.view(), cy.view(), cz.view()) {
            (ReprView::Cons(xh, xt), ReprView::Cons(yh, yt), ReprView::Cons(zh, zt)) => {
                triples.push(Term::tuple(vec![xh.clone(), yh.clone(), zh.clone()]));
                cx = xt;
                cy = yt;
                cz = zt;
            }
            (ReprView::Nil, ReprView::Nil, ReprView::Nil) => return Ok(vec_to_list(triples)),
            // Unequal length, improper tail, or non-list arg: no zip3 clause
            // matches -> function_clause (OTP lists.erl:871-873).
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:unzip3/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:unzip3/1`: unzip a list of 3-tuples into three lists.
///
/// The only matching clauses are `unzip3([{X,Y,Z}|Ts],...)` and
/// `unzip3([],...)`. A non-list argument, an improper tail, or an element that
/// is not a 3-tuple matches no clause and raises `function_clause`, not
/// `badarg`.
#[dreamvm_bif_macro::bif(module = "lists", name = "unzip3", arity = 1, cost = 3)]
pub fn bif_unzip3_1(list: Term) -> Result<Term, Exception> {
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    let mut zs = Vec::new();
    let mut cur: &Term = &list;
    loop {
        match cur.view() {
            ReprView::Nil => {
                return Ok(Term::tuple(vec![
                    vec_to_list(xs),
                    vec_to_list(ys),
                    vec_to_list(zs),
                ]));
            }
            ReprView::Cons(head, tail) => match head.view() {
                ReprView::Tuple(v) if v.len() == 3 => {
                    xs.push(v[0].clone());
                    ys.push(v[1].clone());
                    zs.push(v[2].clone());
                    cur = tail;
                }
                _ => return Err(Exception::function_clause_no_interner()),
            },
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}
