//! Higher-order `lists:*` BIFs (v0.6 gap-fill).
//!
//! These BIFs take a `Fun` argument and invoke it via
//! `BifProcess::apply_fun`. Each is generic over `P: BifProcess`.
//! They are registered in `HO_BIF_REGISTRY` in `dispatch.rs`;
//! `HoBifTable::dispatch::<P>` maps the registry index to the
//! matching function.
//!
//! ## OTP sources (`lib/stdlib/src/lists.erl`)
//!
//! - `sort/2`:       line 1876  `sort(Fun, List1) when is_function(Fun, 2)`
//! - `usort/2`:      line 1966  `usort(Fun, List1) when is_function(Fun, 2)`
//! - `merge/3`:      line ~1895 `merge(Fun, L1, L2) when is_function(Fun, 2)`
//! - `umerge/3`:     line ~2001 `umerge(Fun, L1, L2) when is_function(Fun, 2)`
//! - `filtermap/2`:  line 2597  `filtermap(F, List) when is_function(F, 1)`
//! - `zipwith/3`:    line 922   `zipwith(F, Xs, Ys)` (delegates to `zipwith/4` with `fail`)
//! - `zipwith3/4`:   line 982   `zipwith3(F, Xs, Ys, Zs)` (delegates to `zipwith3/5` with `fail`)
//!
//! ## Fun comparator semantics
//!
//! `sort/2` and friends use an ordering function `Fun(A, B) -> bool`: returns
//! `true` if `A` compares less-than-or-equal to `B` in the desired order.
//! This is BEAM's "ordering function" convention -- NOT a 3-way comparator.
//! OTP source: `lib/stdlib/src/lists.erl`, comment at line ~1885.
//!
//! ## Sync-fun path
//!
//! All HO BIFs here use the synchronous `apply_fun` path. The trap-conversion
//! sweep (`apply_fun` -> `BifReturn::Trap`) is deferred and will pick these
//! up when that substrate lands. Until then, funs that park on a receive
//! inside the comparator will trip the apply_fun fault (same as
//! `maps:update_with/{3,4}`).

#![forbid(unsafe_code)]

use dreamvm_bif_traits::BifProcess;
use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::construction::{term_to_vec, vec_to_list};

// ---------------------------------------------------------------------------
// Reborrow helper
// ---------------------------------------------------------------------------

#[inline]
fn reborrow_ctx<'a, C: ?Sized>(ctx: &'a mut Option<&mut C>) -> Option<&'a mut C> {
    ctx.as_deref_mut()
}

/// Convert a list argument to a `Vec`, raising `function_clause` on non-lists.
///
/// The higher-order `lists:*` functions are pure-Erlang wrappers whose head
/// clauses pattern-match the list spine (`[H|T]` / `[]`). A non-list (or
/// improper list) argument matches no clause, so OTP raises
/// `error:function_clause` -- NOT `badarg`. Verified against live OTP 29.0.1:
/// `lists:sort(fun(A,B)->A=<B end, foo) -> error:function_clause`;
/// `lists:zipwith(fun(X,Y)->{X,Y} end, foo, [1]) -> error:function_clause`.
fn list_arg_to_vec(term: &Term) -> Result<Vec<Term>, Exception> {
    term_to_vec(term).ok_or_else(Exception::function_clause_no_interner)
}

// ---------------------------------------------------------------------------
// Fun comparator: call Fun(A, B) -> bool
// ---------------------------------------------------------------------------

/// Call the ordering fun `Fun(A, B)` and interpret the return as a boolean.
///
/// OTP spec: "ordering function" returns `true` if `A =< B` in the ordering.
/// The ordering path scrutinises the result with `case Fun(X, Y) of true ->
/// ...; false -> ... end`, so any return other than the exact atoms `true` /
/// `false` raises `error:{case_clause, Value}`. OTP source:
/// `lib/stdlib/src/lists.erl:1888` (`sort/2`), `:1979` (`usort/2`),
/// `:fmerge2_1` / `:ufmerge2_*` (`merge/3`, `umerge/3`). Verified against live
/// OTP 29.0.1: `lists:sort(fun(_,_) -> ok end, [2,1]) -> error:{case_clause,ok}`.
fn call_ord_fun<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    fun: &Term,
    a: &Term,
    b: &Term,
) -> Result<bool, Exception> {
    process.charge_reductions(1);
    let result = process.apply_fun(fun, &[a.clone(), b.clone()], reborrow_ctx(ctx))?;
    match &result.0 {
        Repr::Atom(a) if a.atom().as_str() == "true" => Ok(true),
        Repr::Atom(a) if a.atom().as_str() == "false" => Ok(false),
        // Any other value falls through the case in OTP's ordering clauses.
        _ => Err(Exception::case_clause_no_interner(result)),
    }
}

// ---------------------------------------------------------------------------
// lists:sort/2 -- OTP stdlib, line 1876
// ---------------------------------------------------------------------------

/// `lists:sort/2` -- sort `List` using `Fun` as the ordering comparator.
///
/// `Fun(A, B)` must return `true` if `A` is less-than-or-equal to `B`.
/// Raises `error:function_clause` if `Fun` is not a 2-arity function or if
/// `List` is not a proper list. Raises `error:{case_clause, V}` if `Fun`
/// returns a non-boolean value.
///
/// OTP source: `lib/stdlib/src/lists.erl` lines 1882-1887.
pub fn lists_sort_2_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun = &args[0];
    let list = &args[1];

    // Guard: is_function(Fun, 2) -- OTP raises function_clause if not.
    if !is_fun_arity(fun, 2) {
        return Err(Exception::function_clause_no_interner());
    }

    lists_sort_2_inner(process, ctx, fun, list)
}

/// Inner implementation of `sort/2`, callable from tests without the arity guard.
pub(crate) fn lists_sort_2_inner<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    fun: &Term,
    list: &Term,
) -> Result<Term, Exception> {
    let mut elems = list_arg_to_vec(list)?;
    merge_sort_by_fun(process, &mut ctx, &mut elems, fun)?;
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:usort/2 -- OTP stdlib, line 1966
// ---------------------------------------------------------------------------

/// `lists:usort/2` -- sort `List` using `Fun` as the ordering comparator,
/// removing duplicates.
///
/// Two elements A, B are considered equal if `Fun(A, B)` is `true` AND
/// `Fun(B, A)` is also `true`. OTP source: `lib/stdlib/src/lists.erl:1979`:
/// `usort_1(Fun, X, [Y | L]) -> case Fun(X, Y) of true -> case Fun(Y, X) of true -> ...`.
///
/// Raises `error:function_clause` if `Fun` is not a 2-arity function.
pub fn lists_usort_2_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun = &args[0];
    let list = &args[1];

    if !is_fun_arity(fun, 2) {
        return Err(Exception::function_clause_no_interner());
    }

    lists_usort_2_inner(process, ctx, fun, list)
}

pub(crate) fn lists_usort_2_inner<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    fun: &Term,
    list: &Term,
) -> Result<Term, Exception> {
    let mut elems = list_arg_to_vec(list)?;
    merge_sort_by_fun(process, &mut ctx, &mut elems, fun)?;

    // Dedup: keep first of any equivalence class (Fun(A,B) && Fun(B,A)).
    let fun_clone = fun.clone();
    let mut out: Vec<Term> = Vec::with_capacity(elems.len());
    for elem in elems {
        let is_dup = if let Some(last) = out.last() {
            let le = call_ord_fun(process, &mut ctx, &fun_clone, last, &elem)?;
            let ge = call_ord_fun(process, &mut ctx, &fun_clone, &elem, last)?;
            le && ge
        } else {
            false
        };
        if !is_dup {
            out.push(elem);
        }
    }

    Ok(vec_to_list(out))
}

// ---------------------------------------------------------------------------
// lists:merge/3 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:merge/3` -- merge two sorted lists `L1` and `L2` using `Fun`.
///
/// Both lists must be sorted according to `Fun` before evaluating this
/// function. When two elements compare equal, the element from `L1` is
/// picked first (stability). OTP source: `lib/stdlib/src/lists.erl` line
/// ~1921: `merge(Fun, L1, L2) when is_function(Fun, 2)`.
///
/// Raises `error:function_clause` if `Fun` is not a 2-arity function.
pub fn lists_merge_3_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let fun = &args[0];
    let list1 = &args[1];
    let list2 = &args[2];

    if !is_fun_arity(fun, 2) {
        return Err(Exception::function_clause_no_interner());
    }

    lists_merge_3_inner(process, ctx, fun, list1, list2)
}

pub(crate) fn lists_merge_3_inner<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    fun: &Term,
    list1: &Term,
    list2: &Term,
) -> Result<Term, Exception> {
    let a = list_arg_to_vec(list1)?;
    let b = list_arg_to_vec(list2)?;
    let result = merge_sorted_vecs_by_fun(process, &mut ctx, a, b, fun)?;
    Ok(vec_to_list(result))
}

// ---------------------------------------------------------------------------
// lists:umerge/3 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:umerge/3` -- merge two sorted, duplicate-free lists using `Fun`,
/// removing duplicates in the result.
///
/// OTP source: `lib/stdlib/src/lists.erl`. Elements are considered equal if
/// `Fun(A, B)` is `true` AND `Fun(B, A)` is also `true`. In case of equality,
/// the element from `L1` is kept.
///
/// Raises `error:function_clause` if `Fun` is not a 2-arity function.
pub fn lists_umerge_3_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let fun = &args[0];
    let list1 = &args[1];
    let list2 = &args[2];

    if !is_fun_arity(fun, 2) {
        return Err(Exception::function_clause_no_interner());
    }

    lists_umerge_3_inner(process, ctx, fun, list1, list2)
}

pub(crate) fn lists_umerge_3_inner<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    fun: &Term,
    list1: &Term,
    list2: &Term,
) -> Result<Term, Exception> {
    let a = list_arg_to_vec(list1)?;
    let b = list_arg_to_vec(list2)?;

    // Merge then dedup (Fun-equivalence: Fun(X,Y) && Fun(Y,X)).
    let merged = merge_sorted_vecs_by_fun(process, &mut ctx, a, b, fun)?;

    let fun_clone = fun.clone();
    let mut out: Vec<Term> = Vec::with_capacity(merged.len());
    for elem in merged {
        let is_dup = if let Some(last) = out.last() {
            let le = call_ord_fun(process, &mut ctx, &fun_clone, last, &elem)?;
            let ge = call_ord_fun(process, &mut ctx, &fun_clone, &elem, last)?;
            le && ge
        } else {
            false
        };
        if !is_dup {
            out.push(elem);
        }
    }

    Ok(vec_to_list(out))
}

// ---------------------------------------------------------------------------
// lists:filtermap/2 -- OTP stdlib, line 2597
// ---------------------------------------------------------------------------

/// `lists:filtermap/2` -- combined filter + map.
///
/// For each element `Elem` in `List`, calls `Fun(Elem)`:
/// - `false`        -> drop the element.
/// - `true`         -> keep `Elem` unchanged.
/// - `{true, Val}`  -> replace `Elem` with `Val`.
///
/// OTP source: `lib/stdlib/src/lists.erl:2597`:
/// `filtermap(F, List) when is_function(F, 1)`.
/// Note: `F` is arity 1, not 2 (unlike the `maps:filtermap/2` which is arity 2).
///
/// Raises `error:function_clause` if `Fun` is not arity 1.
pub fn lists_filtermap_2_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun = &args[0];
    let list = &args[1];

    if !is_fun_arity(fun, 1) {
        return Err(Exception::function_clause_no_interner());
    }

    lists_filtermap_2_inner(process, ctx, fun, list)
}

pub(crate) fn lists_filtermap_2_inner<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    fun: &Term,
    list: &Term,
) -> Result<Term, Exception> {
    let elems = list_arg_to_vec(list)?;
    let mut out: Vec<Term> = Vec::with_capacity(elems.len());

    for elem in elems {
        process.charge_reductions(1);
        let result = process.apply_fun(fun, std::slice::from_ref(&elem), reborrow_ctx(&mut ctx))?;
        // OTP's `filtermap_1` scrutinises the callback result with
        // `case F(Hd) of true -> ...; {true,Val} -> ...; false -> ... end`,
        // so any other value raises `error:{case_clause, Value}`.
        // OTP source: `lib/stdlib/src/lists.erl:2604-2613`. Verified against
        // live OTP 29.0.1: `lists:filtermap(fun(_) -> ok end, [1]) ->
        // error:{case_clause, ok}`; `{ok,1}` -> `error:{case_clause,{ok,1}}`.
        let keep = match &result.0 {
            Repr::Atom(a) if a.atom().as_str() == "false" => None,
            Repr::Atom(a) if a.atom().as_str() == "true" => Some(elem),
            Repr::Tuple(parts)
                if parts.len() == 2
                    && matches!(&parts[0].0, Repr::Atom(a) if a.atom().as_str() == "true") =>
            {
                Some(parts[1].clone())
            }
            _ => return Err(Exception::case_clause_no_interner(result)),
        };
        if let Some(value) = keep {
            out.push(value);
        }
    }

    Ok(vec_to_list(out))
}

// ---------------------------------------------------------------------------
// lists:zipwith/3 -- OTP stdlib, line 922
// ---------------------------------------------------------------------------

/// `lists:zipwith/3` -- apply `Fun(X, Y)` element-wise to `L1` and `L2`,
/// collecting results into a new list.
///
/// OTP source: `lib/stdlib/src/lists.erl:922`:
/// `zipwith(F, Xs, Ys) -> zipwith(F, Xs, Ys, fail)`.
/// Raises `error:function_clause` if `Fun` is not arity 2 or if `L1` and
/// `L2` have different lengths (with the `fail` behaviour OTP's default).
pub fn lists_zipwith_3_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let fun = &args[0];
    let list1 = &args[1];
    let list2 = &args[2];

    if !is_fun_arity(fun, 2) {
        return Err(Exception::function_clause_no_interner());
    }

    lists_zipwith_3_inner(process, ctx, fun, list1, list2)
}

pub(crate) fn lists_zipwith_3_inner<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    fun: &Term,
    list1: &Term,
    list2: &Term,
) -> Result<Term, Exception> {
    let xs = list_arg_to_vec(list1)?;
    let ys = list_arg_to_vec(list2)?;

    // Default `fail` behaviour: lists must have equal length.
    if xs.len() != ys.len() {
        return Err(Exception::function_clause_no_interner());
    }

    let mut out: Vec<Term> = Vec::with_capacity(xs.len());
    for (x, y) in xs.into_iter().zip(ys) {
        process.charge_reductions(1);
        let result = process.apply_fun(fun, &[x, y], reborrow_ctx(&mut ctx))?;
        out.push(result);
    }

    Ok(vec_to_list(out))
}

// ---------------------------------------------------------------------------
// lists:zipwith3/4 -- OTP stdlib, line 982
// ---------------------------------------------------------------------------

/// `lists:zipwith3/4` -- apply `Fun(X, Y, Z)` element-wise to `L1`, `L2`,
/// and `L3`, collecting results into a new list.
///
/// OTP source: `lib/stdlib/src/lists.erl:982`:
/// `zipwith3(F, Xs, Ys, Zs) -> zipwith3(F, Xs, Ys, Zs, fail)`.
/// Raises `error:function_clause` if `Fun` is not arity 3 or if the three
/// lists have different lengths.
pub fn lists_zipwith3_4_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 4);
    let fun = &args[0];
    let list1 = &args[1];
    let list2 = &args[2];
    let list3 = &args[3];

    if !is_fun_arity(fun, 3) {
        return Err(Exception::function_clause_no_interner());
    }

    lists_zipwith3_4_inner(process, ctx, fun, list1, list2, list3)
}

pub(crate) fn lists_zipwith3_4_inner<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    fun: &Term,
    list1: &Term,
    list2: &Term,
    list3: &Term,
) -> Result<Term, Exception> {
    let xs = list_arg_to_vec(list1)?;
    let ys = list_arg_to_vec(list2)?;
    let zs = list_arg_to_vec(list3)?;

    if xs.len() != ys.len() || xs.len() != zs.len() {
        return Err(Exception::function_clause_no_interner());
    }

    let mut out: Vec<Term> = Vec::with_capacity(xs.len());
    for ((x, y), z) in xs.into_iter().zip(ys).zip(zs) {
        process.charge_reductions(1);
        let result = process.apply_fun(fun, &[x, y, z], reborrow_ctx(&mut ctx))?;
        out.push(result);
    }

    Ok(vec_to_list(out))
}

// ---------------------------------------------------------------------------
// Internal: merge sort with Fun comparator
// ---------------------------------------------------------------------------

/// Bottom-up merge sort of `elems` in-place using `Fun(A, B) -> bool`.
///
/// `Fun(A, B)` returns `true` if `A =< B` in the ordering. On `Fun` raising
/// an exception, the sort is aborted and the error is propagated.
fn merge_sort_by_fun<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    elems: &mut Vec<Term>,
    fun: &Term,
) -> Result<(), Exception> {
    let n = elems.len();
    if n <= 1 {
        return Ok(());
    }

    // Bottom-up merge sort: runs of 1, then 2, 4, 8, ... until fully merged.
    let mut buf: Vec<Term> = elems.clone();
    let mut width = 1usize;
    let src = elems;

    while width < n {
        let mut i = 0;
        while i < n {
            let left = i;
            let mid = (i + width).min(n);
            let right = (i + 2 * width).min(n);
            merge_slices(
                process,
                ctx,
                fun,
                &src[left..mid],
                &src[mid..right],
                &mut buf[left..right],
            )?;
            i += 2 * width;
        }
        // Swap src and buf.
        std::mem::swap(src, &mut buf);
        width *= 2;
    }

    Ok(())
}

/// Merge two sorted slices `a` and `b` into `dst` using `Fun`.
///
/// When `Fun(a_elem, b_elem)` is true, `a_elem =< b_elem`; take from `a`.
/// On equal elements (Fun(a,b) && Fun(b,a)), take from `a` first (stability).
fn merge_slices<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    fun: &Term,
    a: &[Term],
    b: &[Term],
    dst: &mut [Term],
) -> Result<(), Exception> {
    let mut ai = 0;
    let mut bi = 0;
    let mut di = 0;

    while ai < a.len() && bi < b.len() {
        // Fun(a[ai], b[bi]): true means a[ai] =< b[bi], so take from a.
        let take_a = call_ord_fun(process, ctx, fun, &a[ai], &b[bi])?;
        if take_a {
            dst[di] = a[ai].clone();
            ai += 1;
        } else {
            dst[di] = b[bi].clone();
            bi += 1;
        }
        di += 1;
    }
    while ai < a.len() {
        dst[di] = a[ai].clone();
        ai += 1;
        di += 1;
    }
    while bi < b.len() {
        dst[di] = b[bi].clone();
        bi += 1;
        di += 1;
    }
    Ok(())
}

/// Stable merge of two pre-sorted `Vec<Term>` using `Fun`.
///
/// Elements from `a` are preferred when `Fun(a_elem, b_elem)` is true
/// (i.e. a_elem =< b_elem), matching OTP's stability contract.
fn merge_sorted_vecs_by_fun<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    a: Vec<Term>,
    b: Vec<Term>,
    fun: &Term,
) -> Result<Vec<Term>, Exception> {
    let total = a.len() + b.len();
    let mut result: Vec<Term> = Vec::with_capacity(total);
    let mut ai = a.into_iter().peekable();
    let mut bi = b.into_iter().peekable();

    loop {
        let take_a = match (ai.peek(), bi.peek()) {
            (Some(x), Some(y)) => call_ord_fun(process, ctx, fun, x, y)?,
            (Some(_), None) => {
                result.extend(ai);
                break;
            }
            (None, Some(_)) => {
                result.extend(bi);
                break;
            }
            (None, None) => break,
        };
        if take_a {
            result.push(ai.next().unwrap());
        } else {
            result.push(bi.next().unwrap());
        }
    }

    Ok(result)
}

// ---------------------------------------------------------------------------
// Fun arity check
// ---------------------------------------------------------------------------

/// Return `true` if `term` is a fun with the given arity.
///
/// Checks `Repr::Fun` (lambda closure, which includes both local and external
/// fun kinds). A non-fun always returns false so callers get
/// `function_clause` matching OTP's `is_function(Fun, Arity)` guard.
///
/// Note: We check the closure arity when it is carried in `FunClosure`;
/// the `FunKind::External` variant uses the same `Repr::Fun` box.
/// OTP raises `error:function_clause` from the `is_function(Fun, Arity)`
/// head-guard when this check fails.
fn is_fun_arity(term: &Term, expected_arity: u32) -> bool {
    match &term.0 {
        Repr::Fun(c) => c.arity == expected_arity,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::Repr;

    // Stub process: Fun dispatch via Int codes.
    //   Int(0) -- (A, B) -> A =< B using natural i64 order (ordering fun for sort/2)
    //   Int(1) -- (A, B) -> A >= B (reversed ordering fun for reverse sort)
    //   Int(2) -- (X) -> false (drop everything for filtermap)
    //   Int(3) -- (X) -> true (keep everything for filtermap)
    //   Int(4) -- (X) -> {true, X * 2} (double and keep for filtermap)
    //   Int(5) -- (X, Y) -> X + Y (zipwith add)
    //   Int(6) -- (X, Y, Z) -> X + Y + Z (zipwith3 add)
    //   Int(7) -- (A, B) -> A =< B (same as 0, used to distinguish sort/usort)
    //   Int(8) -- (..) -> ok (non-boolean atom: bad ordering / filtermap return)
    //   Int(9) -- (X)  -> {ok, X} (bad two-tuple filtermap return)

    struct StubProcess;

    impl BifProcess for StubProcess {
        type Ctx<'a> = ();
        fn set_exception(&mut self, _exc: Exception) {}
        fn charge_reductions(&mut self, _cost: u32) {}

        fn apply_fun(
            &mut self,
            fun_term: &Term,
            args: &[Term],
            _ctx: Option<&mut ()>,
        ) -> Result<Term, Exception> {
            match &fun_term.0 {
                Repr::Int(0) | Repr::Int(7) => {
                    // Ordering: A =< B -> true
                    match (&args[0].0, &args[1].0) {
                        (Repr::Int(a), Repr::Int(b)) => Ok(bool_term(*a <= *b)),
                        _ => Err(Exception::badarg_no_interner()),
                    }
                }
                Repr::Int(1) => {
                    // Reversed ordering: A >= B -> true
                    match (&args[0].0, &args[1].0) {
                        (Repr::Int(a), Repr::Int(b)) => Ok(bool_term(*a >= *b)),
                        _ => Err(Exception::badarg_no_interner()),
                    }
                }
                Repr::Int(2) => Ok(false_term()), // always drop
                Repr::Int(3) => Ok(true_term()),  // always keep
                Repr::Int(4) => {
                    // filtermap: {true, X*2}
                    match &args[0].0 {
                        Repr::Int(v) => Ok(Term(Repr::Tuple(Box::new(vec![
                            true_term(),
                            Term(Repr::Int(v * 2)),
                        ])))),
                        _ => Err(Exception::badarg_no_interner()),
                    }
                }
                Repr::Int(5) => {
                    // zipwith: X + Y
                    match (&args[0].0, &args[1].0) {
                        (Repr::Int(a), Repr::Int(b)) => Ok(Term(Repr::Int(a + b))),
                        _ => Err(Exception::badarg_no_interner()),
                    }
                }
                Repr::Int(6) => {
                    // zipwith3: X + Y + Z
                    match (&args[0].0, &args[1].0, &args[2].0) {
                        (Repr::Int(a), Repr::Int(b), Repr::Int(c)) => {
                            Ok(Term(Repr::Int(a + b + c)))
                        }
                        _ => Err(Exception::badarg_no_interner()),
                    }
                }
                Repr::Int(8) => Ok(atom_term("ok")), // non-boolean return
                Repr::Int(9) => {
                    // bad filtermap two-tuple: {ok, X}
                    Ok(Term(Repr::Tuple(Box::new(vec![
                        atom_term("ok"),
                        args[0].clone(),
                    ]))))
                }
                _ => Err(Exception::badarg_no_interner()),
            }
        }
    }

    fn atom_term(name: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
    }

    fn int(n: i64) -> Term {
        Term(Repr::Int(n))
    }

    fn list(v: Vec<i64>) -> Term {
        vec_to_list(v.into_iter().map(int).collect())
    }

    fn fun(code: i64) -> Term {
        // Stub fun: use Int as a tag for the StubProcess dispatcher.
        // is_fun_arity checks Repr::Fun | Repr::ExportFun, but for unit tests
        // we bypass the check by calling the inner functions directly.
        Term(Repr::Int(code))
    }

    fn true_term() -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(b"true").unwrap())
    }
    fn false_term() -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(b"false").unwrap())
    }
    fn bool_term(b: bool) -> Term {
        if b { true_term() } else { false_term() }
    }

    fn assert_list_eq(result: Term, expected: Vec<i64>) {
        let got = term_to_vec(&result).expect("result must be a proper list");
        let exp: Vec<Term> = expected.into_iter().map(int).collect();
        assert_eq!(got, exp, "list mismatch");
    }

    // -----------------------------------------------------------------------
    // merge_sort_by_fun (internal)
    // -----------------------------------------------------------------------

    #[test]
    fn merge_sort_by_fun_ascending_order() {
        let mut proc = StubProcess;
        let mut elems = vec![int(3), int(1), int(2)];
        let ordering = fun(0);
        let mut ctx = None;
        merge_sort_by_fun(&mut proc, &mut ctx, &mut elems, &ordering).unwrap();
        assert_eq!(elems, vec![int(1), int(2), int(3)]);
    }

    #[test]
    fn merge_sort_by_fun_descending_order() {
        let mut proc = StubProcess;
        let mut elems = vec![int(1), int(3), int(2)];
        let ordering = fun(1);
        let mut ctx = None;
        merge_sort_by_fun(&mut proc, &mut ctx, &mut elems, &ordering).unwrap();
        assert_eq!(elems, vec![int(3), int(2), int(1)]);
    }

    #[test]
    fn merge_sort_by_fun_empty() {
        let mut proc = StubProcess;
        let mut elems: Vec<Term> = vec![];
        let ordering = fun(0);
        let mut ctx = None;
        merge_sort_by_fun(&mut proc, &mut ctx, &mut elems, &ordering).unwrap();
        assert!(elems.is_empty());
    }

    // -----------------------------------------------------------------------
    // sort/2 (inner, bypasses arity guard)
    // -----------------------------------------------------------------------

    #[test]
    fn sort_2_ascending() {
        let mut proc = StubProcess;
        let result = lists_sort_2_inner(&mut proc, None, &fun(0), &list(vec![3, 1, 2])).unwrap();
        assert_list_eq(result, vec![1, 2, 3]);
    }

    #[test]
    fn sort_2_descending() {
        let mut proc = StubProcess;
        let result = lists_sort_2_inner(&mut proc, None, &fun(1), &list(vec![1, 3, 2])).unwrap();
        assert_list_eq(result, vec![3, 2, 1]);
    }

    #[test]
    fn sort_2_empty() {
        let mut proc = StubProcess;
        let result = lists_sort_2_inner(&mut proc, None, &fun(0), &list(vec![])).unwrap();
        assert_list_eq(result, vec![]);
    }

    // -----------------------------------------------------------------------
    // usort/2 (inner, bypasses arity guard)
    // -----------------------------------------------------------------------

    #[test]
    fn usort_2_removes_duplicates() {
        let mut proc = StubProcess;
        let result =
            lists_usort_2_inner(&mut proc, None, &fun(0), &list(vec![3, 1, 2, 1])).unwrap();
        assert_list_eq(result, vec![1, 2, 3]);
    }

    #[test]
    fn usort_2_all_same() {
        let mut proc = StubProcess;
        let result = lists_usort_2_inner(&mut proc, None, &fun(0), &list(vec![1, 1, 1])).unwrap();
        assert_list_eq(result, vec![1]);
    }

    // -----------------------------------------------------------------------
    // merge/3 (inner, bypasses arity guard)
    // -----------------------------------------------------------------------

    #[test]
    fn merge_3_ascending_disjoint() {
        let mut proc = StubProcess;
        let result = lists_merge_3_inner(
            &mut proc,
            None,
            &fun(0),
            &list(vec![1, 3, 5]),
            &list(vec![2, 4, 6]),
        )
        .unwrap();
        assert_list_eq(result, vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn merge_3_empty_lists() {
        let mut proc = StubProcess;
        let result =
            lists_merge_3_inner(&mut proc, None, &fun(0), &list(vec![]), &list(vec![])).unwrap();
        assert_list_eq(result, vec![]);
    }

    // -----------------------------------------------------------------------
    // umerge/3 (inner, bypasses arity guard)
    // -----------------------------------------------------------------------

    #[test]
    fn umerge_3_deduplicates_on_merge() {
        let mut proc = StubProcess;
        // [1,2,3] and [2,3,4] -- 2 and 3 appear in both.
        let result = lists_umerge_3_inner(
            &mut proc,
            None,
            &fun(0),
            &list(vec![1, 2, 3]),
            &list(vec![2, 3, 4]),
        )
        .unwrap();
        assert_list_eq(result, vec![1, 2, 3, 4]);
    }

    // -----------------------------------------------------------------------
    // filtermap/2 (inner, bypasses arity guard)
    // -----------------------------------------------------------------------

    #[test]
    fn filtermap_drop_all() {
        let mut proc = StubProcess;
        let result =
            lists_filtermap_2_inner(&mut proc, None, &fun(2), &list(vec![1, 2, 3])).unwrap();
        assert_list_eq(result, vec![]);
    }

    #[test]
    fn filtermap_keep_all() {
        let mut proc = StubProcess;
        let result =
            lists_filtermap_2_inner(&mut proc, None, &fun(3), &list(vec![1, 2, 3])).unwrap();
        assert_list_eq(result, vec![1, 2, 3]);
    }

    #[test]
    fn filtermap_double_all() {
        let mut proc = StubProcess;
        let result =
            lists_filtermap_2_inner(&mut proc, None, &fun(4), &list(vec![1, 2, 3])).unwrap();
        assert_list_eq(result, vec![2, 4, 6]);
    }

    #[test]
    fn filtermap_empty_list() {
        let mut proc = StubProcess;
        let result = lists_filtermap_2_inner(&mut proc, None, &fun(3), &list(vec![])).unwrap();
        assert_list_eq(result, vec![]);
    }

    // -----------------------------------------------------------------------
    // zipwith/3 (inner, bypasses arity guard)
    // -----------------------------------------------------------------------

    #[test]
    fn zipwith_add_two_lists() {
        let mut proc = StubProcess;
        let result = lists_zipwith_3_inner(
            &mut proc,
            None,
            &fun(5),
            &list(vec![1, 2, 3]),
            &list(vec![10, 20, 30]),
        )
        .unwrap();
        assert_list_eq(result, vec![11, 22, 33]);
    }

    #[test]
    fn zipwith_empty_lists() {
        let mut proc = StubProcess;
        let result =
            lists_zipwith_3_inner(&mut proc, None, &fun(5), &list(vec![]), &list(vec![])).unwrap();
        assert_list_eq(result, vec![]);
    }

    // -----------------------------------------------------------------------
    // zipwith3/4 (inner, bypasses arity guard)
    // -----------------------------------------------------------------------

    #[test]
    fn zipwith3_add_three_lists() {
        let mut proc = StubProcess;
        let result = lists_zipwith3_4_inner(
            &mut proc,
            None,
            &fun(6),
            &list(vec![1, 2]),
            &list(vec![10, 20]),
            &list(vec![100, 200]),
        )
        .unwrap();
        assert_list_eq(result, vec![111, 222]);
    }

    // -----------------------------------------------------------------------
    // merge_sorted_vecs_by_fun (internal)
    // -----------------------------------------------------------------------

    #[test]
    fn merge_sorted_vecs_merges_ascending() {
        let mut proc = StubProcess;
        let mut ctx = None;
        let a = vec![int(1), int(3), int(5)];
        let b = vec![int(2), int(4), int(6)];
        let r = merge_sorted_vecs_by_fun(&mut proc, &mut ctx, a, b, &fun(0)).unwrap();
        assert_eq!(r, vec![int(1), int(2), int(3), int(4), int(5), int(6)]);
    }

    #[test]
    fn merge_sorted_vecs_stable_takes_a_on_equal() {
        // When Fun(a, b) is true for equal elements, a is taken first.
        let mut proc = StubProcess;
        let mut ctx = None;
        // Both lists have element 5; a's 5 should appear before b's 5.
        let a = vec![int(3), int(5)];
        let b = vec![int(4), int(5)];
        let r = merge_sorted_vecs_by_fun(&mut proc, &mut ctx, a, b, &fun(0)).unwrap();
        // Expected: [3, 4, 5, 5] -- a's 5 taken first (Fun(5,5) returns true -> take a).
        assert_eq!(r, vec![int(3), int(4), int(5), int(5)]);
    }

    // -----------------------------------------------------------------------
    // OTP error-class fidelity (verified against live OTP 29.0.1)
    // -----------------------------------------------------------------------

    use dreamvm_error::Class;

    /// Assert the exception is `error:{case_clause, ExpectedValue}`.
    fn assert_case_clause(exc: &Exception, expected_value: Term) {
        assert_eq!(exc.class, Class::Error, "class must be error");
        let expected = Term(Repr::Tuple(Box::new(vec![
            atom_term("case_clause"),
            expected_value,
        ])));
        assert_eq!(
            exc.value, expected,
            "reason must be {{case_clause, V}} carrying the bad fun return"
        );
    }

    /// Assert the exception is `error:function_clause`.
    fn assert_function_clause(exc: &Exception) {
        assert_eq!(exc.class, Class::Error, "class must be error");
        assert_eq!(
            exc.value,
            atom_term("function_clause"),
            "reason must be function_clause"
        );
    }

    // F-0005: ordering fun returning a non-boolean raises {case_clause, V}.
    // OTP: lists:sort(fun(_,_) -> ok end, [2,1]) -> error:{case_clause, ok}.
    #[test]
    fn sort_2_non_boolean_ord_fun_raises_case_clause() {
        let mut proc = StubProcess;
        let err = lists_sort_2_inner(&mut proc, None, &fun(8), &list(vec![2, 1])).unwrap_err();
        assert_case_clause(&err, atom_term("ok"));
    }

    #[test]
    fn usort_2_non_boolean_ord_fun_raises_case_clause() {
        let mut proc = StubProcess;
        let err = lists_usort_2_inner(&mut proc, None, &fun(8), &list(vec![2, 1, 1])).unwrap_err();
        assert_case_clause(&err, atom_term("ok"));
    }

    #[test]
    fn merge_3_non_boolean_ord_fun_raises_case_clause() {
        let mut proc = StubProcess;
        let err = lists_merge_3_inner(&mut proc, None, &fun(8), &list(vec![1]), &list(vec![2]))
            .unwrap_err();
        assert_case_clause(&err, atom_term("ok"));
    }

    // F-0006: a non-list argument raises function_clause (NOT badarg).
    // OTP: lists:sort(fun(A,B)->A=<B end, foo) -> error:function_clause.
    #[test]
    fn sort_2_non_list_raises_function_clause() {
        let mut proc = StubProcess;
        let err = lists_sort_2_inner(&mut proc, None, &fun(0), &atom_term("foo")).unwrap_err();
        assert_function_clause(&err);
    }

    #[test]
    fn filtermap_2_non_list_raises_function_clause() {
        let mut proc = StubProcess;
        let err = lists_filtermap_2_inner(&mut proc, None, &fun(3), &atom_term("foo")).unwrap_err();
        assert_function_clause(&err);
    }

    #[test]
    fn zipwith_3_non_list_raises_function_clause() {
        let mut proc = StubProcess;
        let err =
            lists_zipwith_3_inner(&mut proc, None, &fun(5), &atom_term("foo"), &list(vec![1]))
                .unwrap_err();
        assert_function_clause(&err);
    }

    // F-0007: filtermap callback returning a non-{false,true,{true,V}} value
    // raises {case_clause, V}, NOT function_clause.
    // OTP: lists:filtermap(fun(_) -> ok end, [1]) -> error:{case_clause, ok}.
    #[test]
    fn filtermap_2_bad_atom_return_raises_case_clause() {
        let mut proc = StubProcess;
        let err = lists_filtermap_2_inner(&mut proc, None, &fun(8), &list(vec![1])).unwrap_err();
        assert_case_clause(&err, atom_term("ok"));
    }

    // OTP: lists:filtermap(fun(_) -> {ok,1} end, [1]) -> error:{case_clause, {ok,1}}.
    #[test]
    fn filtermap_2_bad_tuple_return_raises_case_clause() {
        let mut proc = StubProcess;
        let err = lists_filtermap_2_inner(&mut proc, None, &fun(9), &list(vec![1])).unwrap_err();
        let expected = Term(Repr::Tuple(Box::new(vec![atom_term("ok"), int(1)])));
        assert_case_clause(&err, expected);
    }
}
