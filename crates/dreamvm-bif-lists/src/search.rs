//! Search and lookup BIFs: `member/2`, `keyfind/3`, `keysearch/3`,
//! `keymember/3`.
//!
//! `member/2` compares with BEAM `=:=` (exact equality): OTP's `lists_member_2`
//! tests each cell with `(item == term) || (non_immed_key && eq(item, term))`,
//! where `eq()` is exact term equality that does not coerce int versus float.
//! So `member(1, [1.0])` and `member(1.0, [1])` are both `false`. The
//! `non_immed_key` branch is a performance shortcut (immediate keys need only
//! pointer equality); it does not change the result. Exact equality is modelled
//! with Rust `PartialEq` on `Term`.
//!
//! The key family (`keyfind/3`, `keysearch/3`, `keymember/3`) compares the key
//! with BEAM `==` (numeric coercion): OTP uses `CMP_EQ`, so those use
//! `Term::cmp_equiv_eq`. Verified against OTP 28.3:
//! `lists:keyfind(1, 1, [{1.0, a}]) -> {1.0, a}`.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, TermNumber};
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::ReprOwned;
use dreamvm_term::{ReprView, Term};
#[cfg(feature = "term-heap-kernel-migration")]
use num_bigint::Sign;
#[cfg(feature = "term-heap-kernel-migration")]
use num_traits::ToPrimitive;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::construction::{false_term, true_term, value_atom_term};

// ---------------------------------------------------------------------------
// lists:member/2 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// `lists:member/2`: return `true` if `Elem` is a member of `List`.
///
/// Compares with BEAM `=:=` (exact equality, no int/float coercion); see the
/// module-level doc. Returns `true` or `false`.
///
/// # Errors
///
/// Raises `badarg` if `List` is not a proper list.
///
/// OTP bounds each activation of `lists_member_2` to 16 cells per reduction
/// and traps with the unvisited tail when it runs out. DREAM uses the same
/// 16-cells-per-reduction rule and retains the element plus tail in a
/// process-owned continuation. A hit short-circuits with only the work
/// actually completed charged, and a miss cannot scan more than one
/// 4,000-reduction slice in a scheduler turn.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "member",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_member_2(elem: Term, list: Term) -> Result<NativeOutcome, Exception> {
    Ok(start_member(elem, list))
}

/// Selected lexical `lists:member/2` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "member",
    arity = 2,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_member_2_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_member())
}

const MEMBER_CELLS_PER_REDUCTION: usize = 16;
const MEMBER_REDUCTIONS_PER_SLICE: usize = 4_000;
const MEMBER_CELLS_PER_SLICE: usize = MEMBER_CELLS_PER_REDUCTION * MEMBER_REDUCTIONS_PER_SLICE;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_member(elem: Term, list: Term) -> NativeOutcome {
    let mut continuation = Box::new(MemberContinuation { elem, list });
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
struct MemberContinuation {
    elem: Term,
    list: Term,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl MemberContinuation {
    fn reductions_for(cells: usize) -> u32 {
        cells
            .div_ceil(MEMBER_CELLS_PER_REDUCTION)
            .try_into()
            .expect("one member slice is bounded to 4,000 reductions")
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for MemberContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        for scanned in 0..MEMBER_CELLS_PER_SLICE {
            let current = std::mem::replace(&mut self.list, Term::nil());
            match current.into_repr_owned() {
                ReprOwned::Nil => {
                    return YieldingBifStep::Complete {
                        result: Ok(false_term()),
                        reductions: Self::reductions_for(scanned),
                    };
                }
                ReprOwned::Cons(head, tail) => {
                    self.list = tail;
                    // BEAM `=:=` (exact): Rust `PartialEq` on `Term` is `=:=`.
                    if head == self.elem {
                        return YieldingBifStep::Complete {
                            result: Ok(true_term()),
                            reductions: Self::reductions_for(scanned + 1),
                        };
                    }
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
            ReprView::Nil => Some(Ok(false_term())),
            ReprView::Cons(_, _) => None,
            _ => Some(Err(Exception::badarg_no_interner())),
        };
        match result {
            Some(result) => YieldingBifStep::Complete {
                result,
                reductions: MEMBER_REDUCTIONS_PER_SLICE as u32,
            },
            None => YieldingBifStep::Yielded {
                reductions: MEMBER_REDUCTIONS_PER_SLICE as u32,
            },
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new([&mut self.elem, &mut self.list].into_iter())
    }

    fn term_root_count(&self) -> usize {
        2
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_member() -> YieldingBifStart {
    YieldingBifStart::new(MemberSeed)
}

#[cfg(feature = "term-heap-kernel-migration")]
struct MemberSeed;

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for MemberSeed {
    fn root_seed_count(&self) -> usize {
        2
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [YieldingRootSeed::Argument(0), YieldingRootSeed::Argument(1)]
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
        let [elem, list] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        Ok(Box::new(MemberContinuation {
            elem: *elem,
            list: *list,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct MemberContinuation {
    elem: YieldingRootId,
    list: YieldingRootId,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl MemberContinuation {
    fn reductions_for(cells: usize) -> u32 {
        cells
            .div_ceil(MEMBER_CELLS_PER_REDUCTION)
            .try_into()
            .expect("one member slice is bounded")
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn bool_atom(value: bool) -> erly_symbols::Atom {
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
fn return_bool(
    context: &mut YieldingResumeContext<'_>,
    value: bool,
) -> Result<(), YieldingResumeFailure> {
    context.return_term(&[], |builder, roots| {
        debug_assert!(roots.is_empty());
        let value = builder.atom(bool_atom(value))?;
        builder.select_result(value)
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for MemberContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        for scanned in 0..MEMBER_CELLS_PER_SLICE {
            match context.pop_list_root(self.list)? {
                YieldingListCell::Nil => {
                    return_bool(context, false)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions_for(scanned),
                    });
                }
                YieldingListCell::Cons { head } => {
                    let equal = context.roots_equal(head, self.elem, YieldingEquality::Exact)?;
                    context.release_root(head)?;
                    if equal {
                        return_bool(context, true)?;
                        return Ok(YieldingBifStep::Complete {
                            reductions: Self::reductions_for(scanned + 1),
                        });
                    }
                }
                YieldingListCell::Improper => {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions_for(scanned),
                    });
                }
            }
        }
        Ok(YieldingBifStep::Yielded {
            reductions: MEMBER_REDUCTIONS_PER_SLICE as u32,
        })
    }
}

// ---------------------------------------------------------------------------
// lists:keyfind/3 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// `lists:keyfind/3`: find the first tuple whose Nth element equals `Key`.
///
/// `N` is 1-indexed. Returns the tuple if found, `false` otherwise. Non-tuple
/// elements are skipped silently: OTP's loop checks `if (is_tuple(term))` and
/// only inspects tuples, so a non-tuple never causes a failure on its own.
///
/// # Errors
///
/// Raises `badarg` if `N < 1`, `N` is not an integer, or `List` is an
/// improper list.
///
/// OTP bounds each activation of the shared keyfind loop to
/// `10 * CONTEXT_REDS` cells and traps with the key, position, and unvisited
/// tail. DREAM mirrors that 40,000-cell bound with a process-owned
/// continuation; only the key and remaining list are term roots, and the
/// validated position is scalar state.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "keyfind",
    arity = 3,
    cost = 3,
    charge_owner = "continuation"
)]
pub fn bif_keyfind_3(key: Term, n: Term, list: Term) -> Result<NativeOutcome, Exception> {
    let n_int = extract_key_pos(&n)?;
    Ok(start_keyfind(key, n_int, list))
}

/// Selected lexical `lists:keyfind/3` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "keyfind",
    arity = 3,
    cost = 3,
    charge_owner = "continuation"
)]
pub fn bif_keyfind_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_key_admission(call, args, KeyOutcome::Tuple)
}

const KEYFIND_REDUCTIONS_PER_SLICE: u32 = 4_000;
const KEYFIND_CELLS_PER_SLICE: usize = 10 * KEYFIND_REDUCTIONS_PER_SLICE as usize;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_keyfind(key: Term, pos: usize, list: Term) -> NativeOutcome {
    let mut continuation = Box::new(KeyfindContinuation { key, pos, list });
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
struct KeyfindContinuation {
    key: Term,
    pos: usize,
    list: Term,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for KeyfindContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        for _ in 0..KEYFIND_CELLS_PER_SLICE {
            let current = std::mem::replace(&mut self.list, Term::nil());
            match current.into_repr_owned() {
                ReprOwned::Nil => {
                    return YieldingBifStep::Complete {
                        result: Ok(false_term()),
                        reductions: 0,
                    };
                }
                ReprOwned::Cons(elem, tail) => {
                    self.list = tail;
                    let matches = match elem.view() {
                        ReprView::Tuple(values) if values.len() >= self.pos => {
                            values[self.pos - 1].cmp_equiv_eq(&self.key)
                        }
                        _ => false,
                    };
                    if matches {
                        return YieldingBifStep::Complete {
                            result: Ok(elem),
                            reductions: 0,
                        };
                    }
                }
                other => {
                    self.list = Term::from_repr_owned(other);
                    return YieldingBifStep::Complete {
                        result: Err(Exception::badarg_no_interner()),
                        reductions: 0,
                    };
                }
            }
        }

        let result = match self.list.view() {
            ReprView::Nil => Some(Ok(false_term())),
            ReprView::Cons(_, _) => None,
            _ => Some(Err(Exception::badarg_no_interner())),
        };
        match result {
            Some(result) => YieldingBifStep::Complete {
                result,
                reductions: 0,
            },
            None => YieldingBifStep::Yielded {
                reductions: KEYFIND_REDUCTIONS_PER_SLICE,
            },
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new([&mut self.key, &mut self.list].into_iter())
    }

    fn term_root_count(&self) -> usize {
        2
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn start_key(pos: usize, outcome: KeyOutcome) -> YieldingBifStart {
    YieldingBifStart::new(KeySeed { pos, outcome })
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum KeyOutcome {
    Tuple,
    Search,
    Boolean,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl KeyOutcome {
    fn cells_per_slice(self) -> usize {
        match self {
            Self::Tuple => KEYFIND_CELLS_PER_SLICE,
            Self::Search => KEYSEARCH_CELLS_PER_SLICE,
            Self::Boolean => KEYMEMBER_CELLS_PER_SLICE,
        }
    }

    fn reductions_per_slice(self) -> u32 {
        match self {
            Self::Tuple => KEYFIND_REDUCTIONS_PER_SLICE,
            Self::Search => KEYSEARCH_REDUCTIONS_PER_SLICE,
            Self::Boolean => KEYMEMBER_REDUCTIONS_PER_SLICE,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct KeySeed {
    pos: usize,
    outcome: KeyOutcome,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for KeySeed {
    fn root_seed_count(&self) -> usize {
        2
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [YieldingRootSeed::Argument(0), YieldingRootSeed::Argument(2)]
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
        let [key, list] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        Ok(Box::new(KeyContinuation {
            key: *key,
            pos: self.pos,
            list: *list,
            outcome: self.outcome,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct KeyContinuation {
    key: YieldingRootId,
    pos: usize,
    list: YieldingRootId,
    outcome: KeyOutcome,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn value_atom() -> erly_symbols::Atom {
    use std::sync::OnceLock;
    static VALUE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    VALUE
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"value").expect("value is an ASCII atom"))
        .clone()
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for KeyContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        for _ in 0..self.outcome.cells_per_slice() {
            match context.pop_list_root(self.list)? {
                YieldingListCell::Nil => {
                    return_bool(context, false)?;
                    return Ok(YieldingBifStep::Complete { reductions: 0 });
                }
                YieldingListCell::Improper => {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete { reductions: 0 });
                }
                YieldingListCell::Cons { head } => {
                    let matched = if context
                        .tuple_arity(head)?
                        .is_some_and(|arity| arity >= self.pos)
                    {
                        let field = context.retain_tuple_element(head, self.pos - 1)?;
                        let matched =
                            context.roots_equal(field, self.key, YieldingEquality::Equivalent)?;
                        context.release_root(field)?;
                        matched
                    } else {
                        false
                    };
                    if matched {
                        match self.outcome {
                            KeyOutcome::Tuple => context.return_root(head)?,
                            KeyOutcome::Boolean => {
                                context.release_root(head)?;
                                return_bool(context, true)?;
                            }
                            KeyOutcome::Search => {
                                context.return_term(&[head], |builder, roots| {
                                    let value = builder.atom(value_atom())?;
                                    let tuple = builder.existing(roots.get(0).ok_or(
                                        dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                    )?)?;
                                    let result = builder.tuple(&[value, tuple])?;
                                    builder.select_result(result)
                                })?;
                            }
                        }
                        return Ok(YieldingBifStep::Complete { reductions: 0 });
                    }
                    context.release_root(head)?;
                }
            }
        }
        Ok(YieldingBifStep::Yielded {
            reductions: self.outcome.reductions_per_slice(),
        })
    }
}

// ---------------------------------------------------------------------------
// lists:keysearch/3 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// `lists:keysearch/3`: find a tuple by key, returning `{value, Tuple}` or
/// `false`.
///
/// Like `keyfind/3` but wraps a match in `{value, Tuple}`. `N` is 1-indexed.
/// Non-tuple elements are skipped silently (as `keyfind/3` does).
///
/// # Errors
///
/// Raises `badarg` if `N < 1`, `N` is not an integer, or `List` is an
/// improper list.
///
/// OTP calls the shared keyfind loop, which bounds each activation to
/// `10 * CONTEXT_REDS` cells and traps with the key, position, and unvisited
/// tail. DREAM mirrors that 40,000-cell bound with a process-owned
/// continuation; the `{value, Tuple}` wrapper is allocated only after the
/// first match.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "keysearch",
    arity = 3,
    cost = 3,
    charge_owner = "continuation"
)]
pub fn bif_keysearch_3(key: Term, n: Term, list: Term) -> Result<NativeOutcome, Exception> {
    let n_int = extract_key_pos(&n)?;
    Ok(start_keysearch(key, n_int, list))
}

/// Selected lexical `lists:keysearch/3` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "keysearch",
    arity = 3,
    cost = 3,
    charge_owner = "continuation"
)]
pub fn bif_keysearch_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_key_admission(call, args, KeyOutcome::Search)
}

const KEYSEARCH_REDUCTIONS_PER_SLICE: u32 = 4_000;
const KEYSEARCH_CELLS_PER_SLICE: usize = 10 * KEYSEARCH_REDUCTIONS_PER_SLICE as usize;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_keysearch(key: Term, pos: usize, list: Term) -> NativeOutcome {
    let mut continuation = Box::new(KeysearchContinuation { key, pos, list });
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
struct KeysearchContinuation {
    key: Term,
    pos: usize,
    list: Term,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for KeysearchContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        for _ in 0..KEYSEARCH_CELLS_PER_SLICE {
            let current = std::mem::replace(&mut self.list, Term::nil());
            match current.into_repr_owned() {
                ReprOwned::Nil => {
                    return YieldingBifStep::Complete {
                        result: Ok(false_term()),
                        reductions: 0,
                    };
                }
                ReprOwned::Cons(elem, tail) => {
                    self.list = tail;
                    let matches = match elem.view() {
                        ReprView::Tuple(values) if values.len() >= self.pos => {
                            values[self.pos - 1].cmp_equiv_eq(&self.key)
                        }
                        _ => false,
                    };
                    if matches {
                        return YieldingBifStep::Complete {
                            result: Ok(Term::tuple(vec![value_atom_term(), elem])),
                            reductions: 0,
                        };
                    }
                }
                other => {
                    self.list = Term::from_repr_owned(other);
                    return YieldingBifStep::Complete {
                        result: Err(Exception::badarg_no_interner()),
                        reductions: 0,
                    };
                }
            }
        }

        let result = match self.list.view() {
            ReprView::Nil => Some(Ok(false_term())),
            ReprView::Cons(_, _) => None,
            _ => Some(Err(Exception::badarg_no_interner())),
        };
        match result {
            Some(result) => YieldingBifStep::Complete {
                result,
                reductions: 0,
            },
            None => YieldingBifStep::Yielded {
                reductions: KEYSEARCH_REDUCTIONS_PER_SLICE,
            },
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new([&mut self.key, &mut self.list].into_iter())
    }

    fn term_root_count(&self) -> usize {
        2
    }
}

// ---------------------------------------------------------------------------
// lists:keymember/3 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// `lists:keymember/3`: return `true` if any tuple's Nth element equals `Key`.
///
/// `N` is 1-indexed. Non-tuple elements are skipped silently (as `keyfind/3`
/// does).
///
/// # Errors
///
/// Raises `badarg` if `N < 1`, `N` is not an integer, or `List` is an
/// improper list.
///
/// OTP calls the shared keyfind loop, which bounds each activation to
/// `10 * CONTEXT_REDS` cells and traps with the key, position, and unvisited
/// tail. DREAM mirrors that 40,000-cell bound with a process-owned
/// continuation; a first match returns `true`, and a proper-list miss returns
/// `false` without allocating an intermediate collection.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "keymember",
    arity = 3,
    cost = 3,
    charge_owner = "continuation"
)]
pub fn bif_keymember_3(key: Term, n: Term, list: Term) -> Result<NativeOutcome, Exception> {
    let n_int = extract_key_pos(&n)?;
    Ok(start_keymember(key, n_int, list))
}

/// Selected lexical `lists:keymember/3` admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "lists",
    name = "keymember",
    arity = 3,
    cost = 3,
    charge_owner = "continuation"
)]
pub fn bif_keymember_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_key_admission(call, args, KeyOutcome::Boolean)
}

const KEYMEMBER_REDUCTIONS_PER_SLICE: u32 = 4_000;
const KEYMEMBER_CELLS_PER_SLICE: usize = 10 * KEYMEMBER_REDUCTIONS_PER_SLICE as usize;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn start_keymember(key: Term, pos: usize, list: Term) -> NativeOutcome {
    let mut continuation = Box::new(KeymemberContinuation { key, pos, list });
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
struct KeymemberContinuation {
    key: Term,
    pos: usize,
    list: Term,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl YieldingBifContinuation for KeymemberContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        for _ in 0..KEYMEMBER_CELLS_PER_SLICE {
            let current = std::mem::replace(&mut self.list, Term::nil());
            match current.into_repr_owned() {
                ReprOwned::Nil => {
                    return YieldingBifStep::Complete {
                        result: Ok(false_term()),
                        reductions: 0,
                    };
                }
                ReprOwned::Cons(elem, tail) => {
                    self.list = tail;
                    let matches = match elem.view() {
                        ReprView::Tuple(values) if values.len() >= self.pos => {
                            values[self.pos - 1].cmp_equiv_eq(&self.key)
                        }
                        _ => false,
                    };
                    if matches {
                        return YieldingBifStep::Complete {
                            result: Ok(true_term()),
                            reductions: 0,
                        };
                    }
                }
                other => {
                    self.list = Term::from_repr_owned(other);
                    return YieldingBifStep::Complete {
                        result: Err(Exception::badarg_no_interner()),
                        reductions: 0,
                    };
                }
            }
        }

        let result = match self.list.view() {
            ReprView::Nil => Some(Ok(false_term())),
            ReprView::Cons(_, _) => None,
            _ => Some(Err(Exception::badarg_no_interner())),
        };
        match result {
            Some(result) => YieldingBifStep::Complete {
                result,
                reductions: 0,
            },
            None => YieldingBifStep::Yielded {
                reductions: KEYMEMBER_REDUCTIONS_PER_SLICE,
            },
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new([&mut self.key, &mut self.list].into_iter())
    }

    fn term_root_count(&self) -> usize {
        2
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_key_admission<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    outcome: KeyOutcome,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let position = match args.with_term_ref(1, |position| position.as_number()) {
        Ok(Ok(Some(TermNumber::Integer(position)))) if position.sign() == Sign::Plus => {
            position.to_usize().unwrap_or(usize::MAX)
        }
        Ok(Ok(_)) => return selected_raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_raise(call, ExceptionSpec::RustPanic),
    };
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(start_key(position, outcome))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("selected key admission has not installed another terminal")
}

// ---------------------------------------------------------------------------
// Internal helper
// ---------------------------------------------------------------------------

/// Extract a valid 1-based tuple-key position from a `Term`.
///
/// Validates that `n` is a positive integer. Returns `Err(badarg)` otherwise.
fn extract_key_pos(n: &Term) -> Result<usize, Exception> {
    match n.view() {
        ReprView::Int(v) if v >= 1 => Ok(v as usize),
        _ => Err(Exception::badarg_no_interner()),
    }
}
