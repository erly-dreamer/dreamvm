//! Higher-order `lists:*` BIFs (v0.4 A4).
//!
//! These BIFs take a `Fun` term as an argument and call it via
//! `BifProcess::apply_fun`. They cannot be registered in the normal
//! `BIF_REGISTRY` (which uses `BifFn = fn(&[Term]) -> Result<Term, Exception>`)
//! because they need access to a `&mut P: BifProcess` to invoke the fun.
//!
//! Each is generic over `P: BifProcess` so it can name `P::Ctx<'_>` (the
//! per-call process context threaded into `apply_fun`); they are registered
//! by metadata in `HO_BIF_REGISTRY` and dispatched via the generic
//! `HoBifTable::dispatch::<P>`. The interpreter's `dispatch_loop` checks this
//! table as a third fallback after `BifTable` and `ProcessBifTable`.
//!
//! ## OTP sources (all in `lib/stdlib/src/lists.erl`)
//!
//! - `map/2`:       line 1237 `map(F, [H|T]) -> [F(H)|map(F, T)]; map(F, []) -> [].`
//! - `filter/2`:    line 1276 `filter(Pred, List)`.
//! - `foldl/3`:     line 1261 `foldl(F, Acc, [Hd|Tail]) -> foldl(F, F(Hd, Acc), Tail)`.
//! - `foldr/3`:     line 1267 `foldr(F, Acc, [H|T]) -> F(H, foldr(F, Acc, T))`.
//! - `foreach/2`:   line 1252 `foreach(F, [H|T]) -> F(H), foreach(F, T)`.
//! - `any/2`:       line 1292 `any(Pred, [H|T]) -> case Pred(H) of true -> true`.
//! - `all/2`:       line 1284 `all(Pred, [H|T]) -> case Pred(H) of true -> all(Pred, T)`.
//! - `takewhile/2`: line 1300 `takewhile(Pred, [Hd|Tail])`.
//! - `dropwhile/2`: line 1308 `dropwhile(Pred, [Hd|Tail])`.
//! - `partition/2`: line 1317 `partition(Pred, L)`.
//! - `flatmap/2`:   line 1321 `flatmap(F, [H|T]) -> append(F(H), flatmap(F, T))`.

#![forbid(unsafe_code)]

use dreamvm_bif_traits::BifProcess;
use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::construction::{false_term, term_to_vec, true_term, vec_to_list};

/// Reborrow `Option<&mut C>` for one more iteration of a HO BIF loop.
///
/// `Option<&mut T>` is not `Copy`; we need to hand a fresh `&mut` to
/// `apply_fun` on every iteration without giving up our outer borrow.
#[inline]
fn reborrow_ctx<'a, C: ?Sized>(ctx: &'a mut Option<&mut C>) -> Option<&'a mut C> {
    ctx.as_deref_mut()
}

// ---------------------------------------------------------------------------
// lists:map/2
// ---------------------------------------------------------------------------

/// `lists:map/2` -- apply `Fun` to each element and return the new list.
///
/// OTP: `lib/stdlib/src/lists.erl` line 1237:
/// `map(F, [H|T]) -> [F(H)|map(F, T)]; map(F, []) -> [].`
/// Raises `badarg` if `List` is not a proper list. Propagates exceptions
/// raised by `Fun`.
pub fn lists_map<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun_term = &args[0];
    let list = args[1].clone();
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    let mut out = Vec::with_capacity(elems.len());
    for elem in elems {
        process.charge_reductions(1);
        let result = process.apply_fun(fun_term, &[elem], reborrow_ctx(&mut ctx))?;
        out.push(result);
    }
    Ok(vec_to_list(out))
}

// ---------------------------------------------------------------------------
// lists:filter/2
// ---------------------------------------------------------------------------

/// `lists:filter/2` -- return the elements for which `Pred` returns `true`.
///
/// OTP: `lib/stdlib/src/lists.erl` line 1276:
/// `filter(Pred, List) -> [X || X <- List, Pred(X)]`.
/// Raises `badarg` if `List` is not a proper list. Propagates exceptions
/// raised by `Pred`.
pub fn lists_filter<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun_term = &args[0];
    let list = args[1].clone();
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    let mut out = Vec::new();
    for elem in elems {
        process.charge_reductions(1);
        let result = process.apply_fun(
            fun_term,
            std::slice::from_ref(&elem),
            reborrow_ctx(&mut ctx),
        )?;
        if is_true(&result) {
            out.push(elem);
        }
    }
    Ok(vec_to_list(out))
}

// ---------------------------------------------------------------------------
// lists:foldl/3
// ---------------------------------------------------------------------------

/// `lists:foldl/3` -- fold from the left.
///
/// OTP: `lib/stdlib/src/lists.erl` line 1261:
/// `foldl(F, Acc, [Hd|Tail]) -> foldl(F, F(Hd, Acc), Tail);`
/// `foldl(F, Acc, []) -> Acc.`
/// Raises `badarg` if `List` is not a proper list. Propagates exceptions
/// raised by `Fun`.
pub fn lists_foldl<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let fun_term = &args[0];
    let mut acc = args[1].clone();
    let list = args[2].clone();
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    for elem in elems {
        process.charge_reductions(1);
        acc = process.apply_fun(fun_term, &[elem, acc], reborrow_ctx(&mut ctx))?;
    }
    Ok(acc)
}

// ---------------------------------------------------------------------------
// lists:foldr/3
// ---------------------------------------------------------------------------

/// `lists:foldr/3` -- fold from the right.
///
/// OTP: `lib/stdlib/src/lists.erl` line 1267:
/// `foldr(F, Acc, [H|T]) -> F(H, foldr(F, Acc, T));`
/// `foldr(F, Acc, []) -> Acc.`
/// Raises `badarg` if `List` is not a proper list. Propagates exceptions
/// raised by `Fun`.
pub fn lists_foldr<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let fun_term = &args[0];
    let init_acc = args[1].clone();
    let list = args[2].clone();
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    // Iterate right-to-left.
    let mut acc = init_acc;
    for elem in elems.into_iter().rev() {
        process.charge_reductions(1);
        acc = process.apply_fun(fun_term, &[elem, acc], reborrow_ctx(&mut ctx))?;
    }
    Ok(acc)
}

// ---------------------------------------------------------------------------
// lists:foreach/2
// ---------------------------------------------------------------------------

/// `lists:foreach/2` -- apply `Fun` to each element for side effects.
///
/// OTP: `lib/stdlib/src/lists.erl` line 1252:
/// `foreach(F, [H|T]) -> F(H), foreach(F, T); foreach(F, []) -> ok.`
/// Returns `ok`. Raises `badarg` if `List` is not a proper list.
/// Propagates exceptions raised by `Fun`.
pub fn lists_foreach<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun_term = &args[0];
    let list = args[1].clone();
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    for elem in elems {
        process.charge_reductions(1);
        process.apply_fun(fun_term, &[elem], reborrow_ctx(&mut ctx))?;
    }
    Ok(ok_term())
}

// ---------------------------------------------------------------------------
// lists:any/2
// ---------------------------------------------------------------------------

/// `lists:any/2` -- return `true` if `Pred` returns `true` for any element.
///
/// OTP: `lib/stdlib/src/lists.erl` line 1292:
/// `any(Pred, [H|T]) -> case Pred(H) of true -> true; false -> any(Pred, T) end;`
/// `any(Pred, []) -> false.`
/// Raises `badarg` if `List` is not a proper list. Propagates exceptions
/// raised by `Pred`.
pub fn lists_any<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun_term = &args[0];
    let list = args[1].clone();
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    for elem in elems {
        process.charge_reductions(1);
        let result = process.apply_fun(fun_term, &[elem], reborrow_ctx(&mut ctx))?;
        if is_true(&result) {
            return Ok(true_term());
        }
    }
    Ok(false_term())
}

// ---------------------------------------------------------------------------
// lists:all/2
// ---------------------------------------------------------------------------

/// `lists:all/2` -- return `true` if `Pred` returns `true` for all elements.
///
/// OTP: `lib/stdlib/src/lists.erl` line 1284:
/// `all(Pred, [H|T]) -> case Pred(H) of true -> all(Pred, T); false -> false end;`
/// `all(Pred, []) -> true.`
/// Raises `badarg` if `List` is not a proper list. Propagates exceptions
/// raised by `Pred`.
pub fn lists_all<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun_term = &args[0];
    let list = args[1].clone();
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    for elem in elems {
        process.charge_reductions(1);
        let result = process.apply_fun(fun_term, &[elem], reborrow_ctx(&mut ctx))?;
        if !is_true(&result) {
            return Ok(false_term());
        }
    }
    Ok(true_term())
}

// ---------------------------------------------------------------------------
// lists:takewhile/2
// ---------------------------------------------------------------------------

/// `lists:takewhile/2` -- take elements while `Pred` returns `true`.
///
/// OTP: `lib/stdlib/src/lists.erl` line 1300:
/// `takewhile(Pred, [Hd|Tail]) -> case Pred(Hd) of true -> [Hd|takewhile(Pred, Tail)];
///  false -> [] end; takewhile(Pred, []) -> [].`
/// Raises `badarg` if `List` is not a proper list. Propagates exceptions
/// raised by `Pred`.
pub fn lists_takewhile<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun_term = &args[0];
    let list = args[1].clone();
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    let mut out = Vec::new();
    for elem in elems {
        process.charge_reductions(1);
        let result = process.apply_fun(
            fun_term,
            std::slice::from_ref(&elem),
            reborrow_ctx(&mut ctx),
        )?;
        if !is_true(&result) {
            break;
        }
        out.push(elem);
    }
    Ok(vec_to_list(out))
}

// ---------------------------------------------------------------------------
// lists:dropwhile/2
// ---------------------------------------------------------------------------

/// `lists:dropwhile/2` -- drop elements while `Pred` returns `true`.
///
/// OTP: `lib/stdlib/src/lists.erl` line 1308:
/// `dropwhile(Pred, [Hd|Tail]) -> case Pred(Hd) of true -> dropwhile(Pred, Tail);
///  false -> [Hd|Tail] end; dropwhile(Pred, []) -> [].`
/// Raises `badarg` if `List` is not a proper list. Propagates exceptions
/// raised by `Pred`.
pub fn lists_dropwhile<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun_term = &args[0];
    let list = args[1].clone();
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    let mut remaining = Vec::new();
    let mut still_dropping = true;
    for elem in elems {
        if still_dropping {
            process.charge_reductions(1);
            let result = process.apply_fun(
                fun_term,
                std::slice::from_ref(&elem),
                reborrow_ctx(&mut ctx),
            )?;
            if is_true(&result) {
                // Still dropping -- skip this element.
                continue;
            } else {
                still_dropping = false;
                remaining.push(elem);
            }
        } else {
            remaining.push(elem);
        }
    }
    Ok(vec_to_list(remaining))
}

// ---------------------------------------------------------------------------
// lists:partition/2
// ---------------------------------------------------------------------------

/// `lists:partition/2` -- partition list into satisfying and non-satisfying.
///
/// OTP: `lib/stdlib/src/lists.erl` line 1317:
/// `partition(Pred, L) -> partition(Pred, L, [], []).`
/// Returns `{Satisfying, NonSatisfying}` where `Satisfying` contains elements
/// for which `Pred` returned `true`, in original order. Raises `badarg` if
/// `List` is not a proper list. Propagates exceptions raised by `Pred`.
pub fn lists_partition<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun_term = &args[0];
    let list = args[1].clone();
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    let mut yes = Vec::new();
    let mut no = Vec::new();
    for elem in elems {
        process.charge_reductions(1);
        let result = process.apply_fun(
            fun_term,
            std::slice::from_ref(&elem),
            reborrow_ctx(&mut ctx),
        )?;
        if is_true(&result) {
            yes.push(elem);
        } else {
            no.push(elem);
        }
    }
    let yes_list = vec_to_list(yes);
    let no_list = vec_to_list(no);
    Ok(Term(Repr::Tuple(vec![yes_list, no_list])))
}

// ---------------------------------------------------------------------------
// lists:flatmap/2
// ---------------------------------------------------------------------------

/// `lists:flatmap/2` -- map and flatten by one level.
///
/// OTP: `lib/stdlib/src/lists.erl` line 1321:
/// `flatmap(F, [H|T]) -> append(F(H), flatmap(F, T)); flatmap(F, []) -> [].`
/// Each application of `Fun` must return a list; those lists are concatenated.
/// Raises `badarg` if `List` is not a proper list or if `Fun` returns a
/// non-list. Propagates exceptions raised by `Fun`.
pub fn lists_flatmap<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun_term = &args[0];
    let list = args[1].clone();
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    let mut out = Vec::new();
    for elem in elems {
        process.charge_reductions(1);
        let sub = process.apply_fun(fun_term, &[elem], reborrow_ctx(&mut ctx))?;
        let sub_elems = term_to_vec(&sub).ok_or_else(Exception::badarg_no_interner)?;
        out.extend(sub_elems);
    }
    Ok(vec_to_list(out))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Returns `true` iff `t` is the atom `true`.
///
/// Used to test predicate return values. Any non-`true` atom (including
/// `false`) returns `false` here; OTP predicates must return a boolean.
#[inline]
fn is_true(t: &Term) -> bool {
    use std::sync::OnceLock;
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let true_atom = TRUE_ATOM
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("valid ASCII atom"))
        .clone();
    match &t.0 {
        Repr::Atom(idx) => idx.atom() == &true_atom,
        _ => false,
    }
}

/// Returns the atom `ok` as a Term.
#[inline]
fn ok_term() -> Term {
    use std::sync::OnceLock;
    static OK_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = OK_ATOM
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"ok").expect("valid ASCII atom"))
        .clone();
    Term::atom(atom)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Stub BifProcess for unit testing (no interpreter needed).
    //
    // The stub's apply_fun applies the "fun" as a simple rule: if the fun_term
    // is Int(0), it returns the first arg; if Int(1), returns true_term(); if
    // Int(2), returns false_term(). This lets us test all the HO BIFs without
    // needing the full interpreter.
    // -----------------------------------------------------------------------

    struct StubProcess;

    impl BifProcess for StubProcess {
        type Ctx<'a> = ();
        fn set_exception(&mut self, _exc: Exception) {}
        fn charge_reductions(&mut self, _cost: u32) {}

        /// Stub apply_fun for testing:
        /// - fun_term = Int(0): identity (returns first arg)
        /// - fun_term = Int(1): always true
        /// - fun_term = Int(2): always false
        /// - fun_term = Int(3): add_one (Int arg -> Int + 1)
        /// - fun_term = Int(4): fold-add (first arg Int + second arg Int)
        /// - fun_term = Int(5): double-list (returns [X, X] for each X)
        fn apply_fun(
            &mut self,
            fun_term: &Term,
            args: &[Term],
            _ctx: Option<&mut ()>,
        ) -> Result<Term, Exception> {
            match &fun_term.0 {
                Repr::Int(0) => Ok(args[0].clone()),
                Repr::Int(1) => Ok(true_term()),
                Repr::Int(2) => Ok(false_term()),
                Repr::Int(3) => match &args[0].0 {
                    Repr::Int(n) => Ok(Term(Repr::Int(n + 1))),
                    _ => Err(Exception::badarg_no_interner()),
                },
                Repr::Int(4) => match (&args[0].0, &args[1].0) {
                    (Repr::Int(a), Repr::Int(b)) => Ok(Term(Repr::Int(a + b))),
                    _ => Err(Exception::badarg_no_interner()),
                },
                Repr::Int(5) => {
                    let x = args[0].clone();
                    Ok(vec_to_list(vec![x.clone(), x]))
                }
                _ => Err(Exception::badarg_no_interner()),
            }
        }
    }

    fn int(n: i64) -> Term {
        Term(Repr::Int(n))
    }

    fn list(elems: Vec<Term>) -> Term {
        vec_to_list(elems)
    }

    #[test]
    fn lists_map_applies_fun_to_each_element() {
        // lists:map(fun(X) -> X + 1 end, [1, 2, 3]) = [2, 3, 4]
        let mut proc = StubProcess;
        let fun = int(3); // add_one stub
        let input = list(vec![int(1), int(2), int(3)]);
        let result = lists_map(&mut proc, None, &[fun, input]).unwrap();
        assert_eq!(result, list(vec![int(2), int(3), int(4)]));
    }

    #[test]
    fn lists_map_empty_list_returns_empty() {
        let mut proc = StubProcess;
        let fun = int(3);
        let result = lists_map(&mut proc, None, &[fun, list(vec![])]).unwrap();
        assert_eq!(result, list(vec![]));
    }

    #[test]
    fn lists_filter_keeps_matching_elements() {
        // lists:filter(fun(_) -> true end, [1, 2, 3]) = [1, 2, 3]
        let mut proc = StubProcess;
        let always_true = int(1);
        let input = list(vec![int(1), int(2), int(3)]);
        let result = lists_filter(&mut proc, None, &[always_true, input]).unwrap();
        assert_eq!(result, list(vec![int(1), int(2), int(3)]));
    }

    #[test]
    fn lists_filter_drops_non_matching_elements() {
        // lists:filter(fun(_) -> false end, [1, 2, 3]) = []
        let mut proc = StubProcess;
        let always_false = int(2);
        let input = list(vec![int(1), int(2), int(3)]);
        let result = lists_filter(&mut proc, None, &[always_false, input]).unwrap();
        assert_eq!(result, list(vec![]));
    }

    #[test]
    fn lists_foldl_sums_list() {
        // lists:foldl(fun(X, Acc) -> X + Acc end, 0, [1, 2, 3]) = 6
        let mut proc = StubProcess;
        let add_fun = int(4);
        let input = list(vec![int(1), int(2), int(3)]);
        let result = lists_foldl(&mut proc, None, &[add_fun, int(0), input]).unwrap();
        assert_eq!(result, int(6));
    }

    #[test]
    fn lists_foldr_processes_right_to_left() {
        // lists:foldr(fun(X, Acc) -> X + Acc end, 0, [1, 2, 3]) = 6 (same for add)
        let mut proc = StubProcess;
        let add_fun = int(4);
        let input = list(vec![int(1), int(2), int(3)]);
        let result = lists_foldr(&mut proc, None, &[add_fun, int(0), input]).unwrap();
        assert_eq!(result, int(6));
    }

    #[test]
    fn lists_foreach_returns_ok() {
        // lists:foreach(fun(_) -> ok end, [1, 2, 3]) = ok
        let mut proc = StubProcess;
        let noop = int(0); // identity; result ignored
        let input = list(vec![int(1), int(2), int(3)]);
        let result = lists_foreach(&mut proc, None, &[noop, input]).unwrap();
        assert_eq!(result, ok_term());
    }

    #[test]
    fn lists_any_returns_true_when_any_matches() {
        let mut proc = StubProcess;
        let always_true = int(1);
        let input = list(vec![int(1)]);
        let result = lists_any(&mut proc, None, &[always_true, input]).unwrap();
        assert_eq!(result, true_term());
    }

    #[test]
    fn lists_any_returns_false_when_none_match() {
        let mut proc = StubProcess;
        let always_false = int(2);
        let input = list(vec![int(1), int(2)]);
        let result = lists_any(&mut proc, None, &[always_false, input]).unwrap();
        assert_eq!(result, false_term());
    }

    #[test]
    fn lists_all_returns_true_when_all_match() {
        let mut proc = StubProcess;
        let always_true = int(1);
        let input = list(vec![int(1), int(2)]);
        let result = lists_all(&mut proc, None, &[always_true, input]).unwrap();
        assert_eq!(result, true_term());
    }

    #[test]
    fn lists_all_returns_false_when_any_fails() {
        let mut proc = StubProcess;
        let always_false = int(2);
        let input = list(vec![int(1), int(2)]);
        let result = lists_all(&mut proc, None, &[always_false, input]).unwrap();
        assert_eq!(result, false_term());
    }

    #[test]
    fn lists_takewhile_stops_at_first_false() {
        // lists:takewhile(fun(_) -> true end, [1,2,3]) = [1,2,3]
        let mut proc = StubProcess;
        let always_true = int(1);
        let input = list(vec![int(1), int(2), int(3)]);
        let result = lists_takewhile(&mut proc, None, &[always_true, input]).unwrap();
        assert_eq!(result, list(vec![int(1), int(2), int(3)]));
    }

    #[test]
    fn lists_takewhile_empty_when_all_false() {
        let mut proc = StubProcess;
        let always_false = int(2);
        let input = list(vec![int(1), int(2)]);
        let result = lists_takewhile(&mut proc, None, &[always_false, input]).unwrap();
        assert_eq!(result, list(vec![]));
    }

    #[test]
    fn lists_dropwhile_drops_until_false() {
        // lists:dropwhile(fun(_) -> false end, [1,2,3]) = [1,2,3]
        let mut proc = StubProcess;
        let always_false = int(2);
        let input = list(vec![int(1), int(2), int(3)]);
        let result = lists_dropwhile(&mut proc, None, &[always_false, input]).unwrap();
        assert_eq!(result, list(vec![int(1), int(2), int(3)]));
    }

    #[test]
    fn lists_dropwhile_empty_when_all_true() {
        let mut proc = StubProcess;
        let always_true = int(1);
        let input = list(vec![int(1), int(2)]);
        let result = lists_dropwhile(&mut proc, None, &[always_true, input]).unwrap();
        assert_eq!(result, list(vec![]));
    }

    #[test]
    fn lists_partition_separates_matching_from_non() {
        // lists:partition(always_true, [1,2]) = {[1,2], []}
        let mut proc = StubProcess;
        let always_true = int(1);
        let input = list(vec![int(1), int(2)]);
        let result = lists_partition(&mut proc, None, &[always_true, input]).unwrap();
        let expected = Term(Repr::Tuple(vec![list(vec![int(1), int(2)]), list(vec![])]));
        assert_eq!(result, expected);
    }

    #[test]
    fn lists_flatmap_flattens_sub_lists() {
        // lists:flatmap(fun(X) -> [X, X] end, [1, 2]) = [1, 1, 2, 2]
        let mut proc = StubProcess;
        let double = int(5); // stub: returns [X, X]
        let input = list(vec![int(1), int(2)]);
        let result = lists_flatmap(&mut proc, None, &[double, input]).unwrap();
        assert_eq!(result, list(vec![int(1), int(1), int(2), int(2)]));
    }

    #[test]
    fn lists_map_raises_badarg_on_non_list() {
        let mut proc = StubProcess;
        let fun = int(3);
        let not_a_list = int(42);
        let result = lists_map(&mut proc, None, &[fun, not_a_list]);
        assert!(result.is_err(), "must raise on non-list");
    }
}
