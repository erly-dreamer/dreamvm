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

use dreamvm_error::{
    Exception, NativeOutcome, YieldingBifContinuation, YieldingBifStep,
    extra_reductions::charge_extra_reductions,
};
use dreamvm_term::{ReprOwned, ReprView, Term};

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

const MEMBER_CELLS_PER_REDUCTION: usize = 16;
const MEMBER_REDUCTIONS_PER_SLICE: usize = 4_000;
const MEMBER_CELLS_PER_SLICE: usize = MEMBER_CELLS_PER_REDUCTION * MEMBER_REDUCTIONS_PER_SLICE;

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

struct MemberContinuation {
    elem: Term,
    list: Term,
}

impl MemberContinuation {
    fn reductions_for(cells: usize) -> u32 {
        cells
            .div_ceil(MEMBER_CELLS_PER_REDUCTION)
            .try_into()
            .expect("one member slice is bounded to 4,000 reductions")
    }
}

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

const KEYFIND_REDUCTIONS_PER_SLICE: u32 = 4_000;
const KEYFIND_CELLS_PER_SLICE: usize = 10 * KEYFIND_REDUCTIONS_PER_SLICE as usize;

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

struct KeyfindContinuation {
    key: Term,
    pos: usize,
    list: Term,
}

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

const KEYSEARCH_REDUCTIONS_PER_SLICE: u32 = 4_000;
const KEYSEARCH_CELLS_PER_SLICE: usize = 10 * KEYSEARCH_REDUCTIONS_PER_SLICE as usize;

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

struct KeysearchContinuation {
    key: Term,
    pos: usize,
    list: Term,
}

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

const KEYMEMBER_REDUCTIONS_PER_SLICE: u32 = 4_000;
const KEYMEMBER_CELLS_PER_SLICE: usize = 10 * KEYMEMBER_REDUCTIONS_PER_SLICE as usize;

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

struct KeymemberContinuation {
    key: Term,
    pos: usize,
    list: Term,
}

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
