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
//! ## Callback execution
//!
//! In the interpreter, these operations enter each closure through
//! `BifProcess::setup_closure_entry` and return `NativeOutcome::ApplyFunCall`.
//! The matching continuation resumes the operation after the callback returns.
//! This keeps callbacks preemptible and lets them park on `receive`. Unit-test
//! process stubs use the synchronous `apply_fun` fallback instead.

#![forbid(unsafe_code)]

use dreamvm_bif_traits::BifProcess;
use dreamvm_error::{
    ApplyFunContinuation, DedupState, DedupSub, Exception, MergePhase, MergeSortState,
    NativeOutcome, SortPost,
};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

use crate::construction::{term_to_vec, vec_to_list};
use crate::ho_drivers::{SortStep, sort_start, sort_step};

// ---------------------------------------------------------------------------
// Reborrow helper
// ---------------------------------------------------------------------------

#[inline]
fn reborrow_ctx<'a, C: ?Sized>(ctx: &'a mut Option<&mut C>) -> Option<&'a mut C> {
    ctx.as_deref_mut()
}

fn ok_term() -> Term {
    Term::atom(Atom::from_utf8(b"ok").expect("ok atom"))
}

#[inline]
fn callback_requested_halt<P: BifProcess + ?Sized>(
    process: &P,
    ctx: &Option<&mut P::Ctx<'_>>,
) -> bool {
    process.apply_fun_requested_halt(ctx.as_deref())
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
) -> Result<Option<bool>, Exception> {
    process.charge_reductions(1);
    let result = process.apply_fun(fun, &[a.clone(), b.clone()], reborrow_ctx(ctx))?;
    if callback_requested_halt(process, ctx) {
        return Ok(None);
    }
    scrutinize_ord(result).map(Some)
}

/// Interpret an ordering-fun return value as a boolean, raising
/// `error:{case_clause, V}` on any non-boolean (OTP's `case Fun(X,Y) of ...`).
///
/// Shared between the synchronous `call_ord_fun` and the trap+resume hooks
/// (which receive the closure result directly, without re-dispatching).
fn scrutinize_ord(result: Term) -> Result<bool, Exception> {
    match result.view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" => Ok(true),
        ReprView::Atom(a) if a.atom().as_str() == "false" => Ok(false),
        // Any other value falls through the case in OTP's ordering clauses.
        _ => Err(Exception::case_clause_no_interner(result)),
    }
}

/// Interpret a `lists:filtermap/2` callback return: `false` -> drop,
/// `true` -> keep `elem`, `{true, V}` -> push `V`, else
/// `error:{case_clause, V}`. OTP `lib/stdlib/src/lists.erl:2604`.
fn scrutinize_filtermap(result: Term, elem: &Term) -> Result<Option<Term>, Exception> {
    match result.view() {
        ReprView::Atom(a) if a.atom().as_str() == "false" => Ok(None),
        ReprView::Atom(a) if a.atom().as_str() == "true" => Ok(Some(elem.clone())),
        ReprView::Tuple(parts)
            if parts.len() == 2
                && matches!(parts[0].view(), ReprView::Atom(a) if a.atom().as_str() == "true") =>
        {
            Ok(Some(parts[1].clone()))
        }
        _ => Err(Exception::case_clause_no_interner(result)),
    }
}

/// Set up the closure entry for `Fun(args)` on a real interpreter; returns
/// `Ok(true)` when the trap+resume path is taken (the caller must return
/// `ApplyFunCall`), `Ok(false)` on the synchronous-fallback path (stub
/// processes / external funs).
fn try_setup<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    fun: &Term,
    args: &[Term],
) -> Result<bool, Exception> {
    process.charge_reductions(1);
    Ok(process
        .setup_closure_entry(fun, args, reborrow_ctx(ctx))?
        .is_some())
}

// ---------------------------------------------------------------------------
// lists:sort/2 -- OTP stdlib, line 1876
// ---------------------------------------------------------------------------

/// `lists:sort/2` -- sort `List` using `Fun` as the ordering comparator.
///
/// `Fun(A, B)` must return `true` if `A` is less-than-or-equal to `B`.
///
/// ## Error semantics (OTP 29.0.1 source: `lib/stdlib/src/lists.erl` lines 1882-1887)
///
/// OTP has three head clauses:
///
/// ```erlang
/// sort(Fun, []) when is_function(Fun, 2) -> [];
/// sort(Fun, [_] = L) when is_function(Fun, 2) -> L;
/// sort(Fun, [X, Y | T]) ->
///     case Fun(X, Y) of ...
/// ```
///
/// The empty-list and single-element clauses carry `is_function(Fun, 2)` guards:
/// a non-function `Fun` fails the guard, no other clause matches, and the BEAM
/// raises `error:function_clause`.
///
/// The two-or-more-element clause has NO guard. If `Fun` is not callable the
/// runtime attempts `Fun(X, Y)` and raises `error:{badfun, Fun}`.
///
/// So the error class depends on the list length:
/// - 0 or 1 elements + bad Fun -> `function_clause`
/// - 2+ elements + bad Fun     -> `{badfun, Fun}`
pub fn lists_sort_2_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<NativeOutcome, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun = &args[0];
    let list = &args[1];

    let elems = list_arg_to_vec(list)?;

    // Mirror OTP's per-clause guard behaviour:
    // - Empty / single-element list: the matching clause carries
    //   `is_function(Fun, 2)`; bad Fun -> `function_clause`.
    // - Two-or-more-element list: the matching clause has no guard;
    //   bad Fun -> `{badfun, Fun}` at the call site.
    if !is_fun_arity(fun, 2) {
        if elems.len() < 2 {
            return Err(Exception::function_clause_no_interner());
        } else {
            return Err(Exception::badfun_no_interner(fun.clone()));
        }
    }

    start_resumable_sort(process, &mut ctx, fun, elems, SortPost::Plain)
}

/// Begin a resumable comparator merge-sort. Shared by `sort/2`, `usort/2`,
/// and `maps:iterator/2` (via the maps trap-entry). On a real interpreter the
/// first comparator pair is set up for trap+resume; on a stub process the sort
/// runs synchronously and the `post` step is applied inline.
pub fn start_resumable_sort<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    fun: &Term,
    elems: Vec<Term>,
    post: SortPost,
) -> Result<NativeOutcome, Exception> {
    let (state, step) = sort_start(elems);
    match step {
        SortStep::Done(sorted) => finish_sort(process, ctx, fun, sorted, post),
        SortStep::NeedCompare(a, b) => {
            if try_setup(process, ctx, fun, &[a.clone(), b.clone()])? {
                Ok(NativeOutcome::ApplyFunCall {
                    cont: ApplyFunContinuation::ListsSort {
                        state,
                        fun_term: fun.clone(),
                        post,
                    },
                })
            } else {
                // Synchronous fallback: drive the whole sort inline.
                let mut state = state;
                let mut cur_a = a;
                let mut cur_b = b;
                loop {
                    let Some(take_left) = call_ord_fun(process, ctx, fun, &cur_a, &cur_b)? else {
                        return Ok(NativeOutcome::Return(ok_term()));
                    };
                    match sort_step(&mut state, take_left) {
                        SortStep::Done(sorted) => {
                            return finish_sort(process, ctx, fun, sorted, post);
                        }
                        SortStep::NeedCompare(na, nb) => {
                            cur_a = na;
                            cur_b = nb;
                        }
                    }
                }
            }
        }
    }
}

/// Apply the post-sort handling once the comparator merge-sort completes.
fn finish_sort<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    fun: &Term,
    sorted: Vec<Term>,
    post: SortPost,
) -> Result<NativeOutcome, Exception> {
    match post {
        SortPost::Plain => Ok(NativeOutcome::Return(vec_to_list(sorted))),
        SortPost::MapsIterator { map } => {
            // [SortedKeys | Map] improper list (maps:iterator/2 fun-order).
            Ok(NativeOutcome::Return(Term::cons(vec_to_list(sorted), map)))
        }
        SortPost::Usort(_) => {
            // Begin the dedup pass over the sorted Vec; the continuation keeps
            // the `ListsSort` variant with `post = Usort(Some(dedup))`.
            match start_dedup(process, ctx, fun, &sorted)? {
                DedupStep::Halted => Ok(NativeOutcome::Return(ok_term())),
                DedupStep::Done(survivors) => Ok(NativeOutcome::Return(vec_to_list(survivors))),
                DedupStep::Trapped(dedup) => Ok(NativeOutcome::ApplyFunCall {
                    cont: ApplyFunContinuation::ListsSort {
                        // Park the sorted Vec in `src` so resume can read it.
                        state: dedup_carrier_state(sorted),
                        fun_term: fun.clone(),
                        post: SortPost::Usort(Some(dedup)),
                    },
                }),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Two-call dedup pass (shared by usort/2 and umerge/3)
// ---------------------------------------------------------------------------

/// Outcome of initialising or advancing the dedup pass.
enum DedupStep {
    /// The comparator requested halt through `apply_fun`; the caller must stop.
    Halted,
    /// More comparator calls needed; the closure entry is already set up and
    /// `DedupState` carries the resume position.
    Trapped(DedupState),
    /// Dedup complete; survivors ready.
    Done(Vec<Term>),
}

/// Stash the dedup source Vec in a `MergeSortState` so the `ListsSort`
/// continuation can carry it across the dedup pass (the sort proper is over;
/// only `src` is read by the dedup resume path).
fn dedup_carrier_state(source: Vec<Term>) -> MergeSortState {
    MergeSortState {
        src: source,
        buf: Vec::new(),
        n: 0,
        width: usize::MAX,
        i: 0,
        left: 0,
        mid: 0,
        right: 0,
        ai: 0,
        bi: 0,
        di: 0,
    }
}

/// Begin a dedup pass over `source` (a sorted/merged Vec). The first element
/// always survives (no comparator call); the first comparator call is
/// `Fun(source[0], source[1])`. Returns `Done` immediately for inputs of
/// length <= 1.
fn start_dedup<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    fun: &Term,
    source: &[Term],
) -> Result<DedupStep, Exception> {
    if source.len() <= 1 {
        return Ok(DedupStep::Done(source.to_vec()));
    }
    let result = vec![source[0].clone()];
    // Prime Fun(result.last(), source[1]) == Fun(source[0], source[1]).
    let last = result.last().unwrap().clone();
    let elem = source[1].clone();
    let dedup = DedupState {
        dedup_idx: 1,
        result,
        sub: DedupSub::AwaitLe,
    };
    if try_setup(process, ctx, fun, &[last, elem])? {
        Ok(DedupStep::Trapped(dedup))
    } else {
        // Synchronous fallback: run the whole dedup inline.
        match run_dedup_sync(process, ctx, fun, source, dedup)? {
            Some(survivors) => Ok(DedupStep::Done(survivors)),
            None => Ok(DedupStep::Halted),
        }
    }
}

/// Drive the dedup pass to completion synchronously (stub-process fallback),
/// starting from the given (just-primed) `DedupState`.
fn run_dedup_sync<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    fun: &Term,
    source: &[Term],
    mut dedup: DedupState,
) -> Result<Option<Vec<Term>>, Exception> {
    loop {
        let last = dedup
            .result
            .last()
            .expect("result seeded with source[0]")
            .clone();
        let elem = source[dedup.dedup_idx].clone();
        let (a, b) = match dedup.sub {
            DedupSub::AwaitLe => (last, elem),
            DedupSub::AwaitGe { .. } => (elem, last),
        };
        let Some(cmp) = call_ord_fun(process, ctx, fun, &a, &b)? else {
            return Ok(None);
        };
        if let Some(survivors) = advance_dedup(&mut dedup, source, cmp) {
            return Ok(Some(survivors));
        }
    }
}

/// Apply one comparator result to the dedup state machine.
///
/// Returns `Some(survivors)` when the pass is complete, `None` when another
/// comparator call is needed (state mutated in place).
fn advance_dedup(dedup: &mut DedupState, source: &[Term], cmp: bool) -> Option<Vec<Term>> {
    match dedup.sub {
        DedupSub::AwaitLe => {
            // First of the equivalence pair: stash and await Fun(elem, last).
            dedup.sub = DedupSub::AwaitGe { le: cmp };
            None
        }
        DedupSub::AwaitGe { le } => {
            let is_dup = le && cmp;
            if !is_dup {
                dedup.result.push(source[dedup.dedup_idx].clone());
            }
            dedup.dedup_idx += 1;
            dedup.sub = DedupSub::AwaitLe;
            if dedup.dedup_idx >= source.len() {
                Some(std::mem::take(&mut dedup.result))
            } else {
                None
            }
        }
    }
}

/// Set up the comparator call for the current dedup position (real interp).
/// Returns `Ok(true)` when trap+resume is taken, `Ok(false)` on synchronous
/// fallback.
fn setup_dedup_compare<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    fun: &Term,
    source: &[Term],
    dedup: &DedupState,
) -> Result<bool, Exception> {
    let last = dedup
        .result
        .last()
        .expect("result seeded with source[0]")
        .clone();
    let elem = source[dedup.dedup_idx].clone();
    let (a, b) = match dedup.sub {
        DedupSub::AwaitLe => (last, elem),
        DedupSub::AwaitGe { .. } => (elem, last),
    };
    try_setup(process, ctx, fun, &[a, b])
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
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<NativeOutcome, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun = &args[0];
    let list = &args[1];

    if !is_fun_arity(fun, 2) {
        return Err(Exception::function_clause_no_interner());
    }
    let elems = list_arg_to_vec(list)?;
    start_resumable_sort(process, &mut ctx, fun, elems, SortPost::Usort(None))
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
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<NativeOutcome, Exception> {
    debug_assert_eq!(args.len(), 3);
    let fun = &args[0];
    let list1 = &args[1];
    let list2 = &args[2];

    if !is_fun_arity(fun, 2) {
        return Err(Exception::function_clause_no_interner());
    }
    let a = list_arg_to_vec(list1)?;
    let b = list_arg_to_vec(list2)?;
    start_resumable_merge(process, &mut ctx, fun, a, b, false)
}

/// Begin a resumable two-pointer comparator merge. `dedup` selects plain
/// `merge/3` (false) vs `umerge/3` (true, dedup pass after the merge).
pub(crate) fn start_resumable_merge<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    fun: &Term,
    a: Vec<Term>,
    b: Vec<Term>,
    dedup: bool,
) -> Result<NativeOutcome, Exception> {
    let out: Vec<Term> = Vec::with_capacity(a.len() + b.len());
    let merge = MergeWork {
        a,
        b,
        ai: 0,
        bi: 0,
        out,
        dedup,
    };
    // If either side is empty, drain immediately (no comparator calls) and
    // proceed to dedup-or-finish.
    if merge.ai >= merge.a.len() || merge.bi >= merge.b.len() {
        return merge.drain_and_continue(process, ctx, fun);
    }
    let pa = merge.a[merge.ai].clone();
    let pb = merge.b[merge.bi].clone();
    if try_setup(process, ctx, fun, &[pa, pb])? {
        Ok(NativeOutcome::ApplyFunCall {
            cont: merge.into_continuation(fun, MergePhase::Merge),
        })
    } else {
        merge.run_sync(process, ctx, fun)
    }
}

/// Working state for a resumable two-pointer merge (held only transiently in
/// the trap-entry / sync-fallback; the continuation reconstructs it from
/// `ListsMerge` fields on resume).
struct MergeWork {
    a: Vec<Term>,
    b: Vec<Term>,
    ai: usize,
    bi: usize,
    out: Vec<Term>,
    dedup: bool,
}

impl MergeWork {
    fn into_continuation(self, fun: &Term, phase: MergePhase) -> ApplyFunContinuation {
        ApplyFunContinuation::ListsMerge {
            a: self.a,
            b: self.b,
            ai: self.ai,
            bi: self.bi,
            out: self.out,
            fun_term: fun.clone(),
            dedup: self.dedup,
            phase,
        }
    }

    /// One side is (or just became) exhausted: drain the remaining tail with no
    /// comparator calls, then either finish (`merge/3`) or enter the dedup pass
    /// (`umerge/3`).
    fn drain_and_continue<P: BifProcess + ?Sized>(
        mut self,
        process: &mut P,
        ctx: &mut Option<&mut P::Ctx<'_>>,
        fun: &Term,
    ) -> Result<NativeOutcome, Exception> {
        while self.ai < self.a.len() {
            self.out.push(self.a[self.ai].clone());
            self.ai += 1;
        }
        while self.bi < self.b.len() {
            self.out.push(self.b[self.bi].clone());
            self.bi += 1;
        }
        if !self.dedup {
            return Ok(NativeOutcome::Return(vec_to_list(self.out)));
        }
        // umerge: dedup the merged Vec.
        match start_dedup(process, ctx, fun, &self.out)? {
            DedupStep::Halted => Ok(NativeOutcome::Return(ok_term())),
            DedupStep::Done(survivors) => Ok(NativeOutcome::Return(vec_to_list(survivors))),
            DedupStep::Trapped(dedup) => Ok(NativeOutcome::ApplyFunCall {
                cont: ApplyFunContinuation::ListsMerge {
                    a: Vec::new(),
                    b: Vec::new(),
                    ai: 0,
                    bi: 0,
                    out: self.out,
                    fun_term: fun.clone(),
                    dedup: true,
                    phase: MergePhase::Dedup(dedup),
                },
            }),
        }
    }

    /// Run the whole merge (and umerge dedup) synchronously (stub fallback).
    fn run_sync<P: BifProcess + ?Sized>(
        mut self,
        process: &mut P,
        ctx: &mut Option<&mut P::Ctx<'_>>,
        fun: &Term,
    ) -> Result<NativeOutcome, Exception> {
        while self.ai < self.a.len() && self.bi < self.b.len() {
            let Some(take_a) = call_ord_fun(process, ctx, fun, &self.a[self.ai], &self.b[self.bi])?
            else {
                return Ok(NativeOutcome::Return(ok_term()));
            };
            if take_a {
                self.out.push(self.a[self.ai].clone());
                self.ai += 1;
            } else {
                self.out.push(self.b[self.bi].clone());
                self.bi += 1;
            }
        }
        self.drain_and_continue(process, ctx, fun)
    }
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
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<NativeOutcome, Exception> {
    debug_assert_eq!(args.len(), 3);
    let fun = &args[0];
    let list1 = &args[1];
    let list2 = &args[2];

    if !is_fun_arity(fun, 2) {
        return Err(Exception::function_clause_no_interner());
    }
    let a = list_arg_to_vec(list1)?;
    let b = list_arg_to_vec(list2)?;
    start_resumable_merge(process, &mut ctx, fun, a, b, true)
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
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<NativeOutcome, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun = &args[0];
    let list = &args[1];

    if !is_fun_arity(fun, 1) {
        return Err(Exception::function_clause_no_interner());
    }
    let input = list_arg_to_vec(list)?;
    let out: Vec<Term> = Vec::with_capacity(input.len());
    if input.is_empty() {
        return Ok(NativeOutcome::Return(vec_to_list(out)));
    }
    let pending_elem = input[0].clone();
    if try_setup(process, &mut ctx, fun, std::slice::from_ref(&pending_elem))? {
        Ok(NativeOutcome::ApplyFunCall {
            cont: ApplyFunContinuation::ListsFiltermap {
                input,
                next_idx: 1,
                out,
                pending_elem,
                fun_term: fun.clone(),
            },
        })
    } else {
        // Synchronous fallback (stub processes / external funs).
        lists_filtermap_2_inner(process, ctx, fun, list).map(NativeOutcome::Return)
    }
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
        if callback_requested_halt(process, &ctx) {
            return Ok(ok_term());
        }
        // OTP's `filtermap_1` scrutinises the callback result with
        // `case F(Hd) of true -> ...; {true,Val} -> ...; false -> ... end`,
        // so any other value raises `error:{case_clause, Value}`.
        // OTP source: `lib/stdlib/src/lists.erl:2604-2613`. Verified against
        // live OTP 29.0.1: `lists:filtermap(fun(_) -> ok end, [1]) ->
        // error:{case_clause, ok}`; `{ok,1}` -> `error:{case_clause,{ok,1}}`.
        let keep = match result.view() {
            ReprView::Atom(a) if a.atom().as_str() == "false" => None,
            ReprView::Atom(a) if a.atom().as_str() == "true" => Some(elem),
            ReprView::Tuple(parts)
                if parts.len() == 2
                    && matches!(parts[0].view(), ReprView::Atom(a) if a.atom().as_str() == "true") =>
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
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<NativeOutcome, Exception> {
    debug_assert_eq!(args.len(), 3);
    let fun = &args[0];
    let list1 = &args[1];
    let list2 = &args[2];

    if !is_fun_arity(fun, 2) {
        return Err(Exception::function_clause_no_interner());
    }
    let xs = list_arg_to_vec(list1)?;
    let ys = list_arg_to_vec(list2)?;
    // Default `fail` behaviour: lists must have equal length (checked before
    // any fun call -- stays in the trap-entry, not the resume hook).
    if xs.len() != ys.len() {
        return Err(Exception::function_clause_no_interner());
    }
    let out: Vec<Term> = Vec::with_capacity(xs.len());
    if xs.is_empty() {
        return Ok(NativeOutcome::Return(vec_to_list(out)));
    }
    if try_setup(process, &mut ctx, fun, &[xs[0].clone(), ys[0].clone()])? {
        Ok(NativeOutcome::ApplyFunCall {
            cont: ApplyFunContinuation::ListsZipwith {
                xs,
                ys,
                next_idx: 1,
                out,
                fun_term: fun.clone(),
            },
        })
    } else {
        lists_zipwith_3_inner(process, ctx, fun, list1, list2).map(NativeOutcome::Return)
    }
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
        if callback_requested_halt(process, &ctx) {
            return Ok(ok_term());
        }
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
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<NativeOutcome, Exception> {
    debug_assert_eq!(args.len(), 4);
    let fun = &args[0];
    let list1 = &args[1];
    let list2 = &args[2];
    let list3 = &args[3];

    if !is_fun_arity(fun, 3) {
        return Err(Exception::function_clause_no_interner());
    }
    let xs = list_arg_to_vec(list1)?;
    let ys = list_arg_to_vec(list2)?;
    let zs = list_arg_to_vec(list3)?;
    if xs.len() != ys.len() || xs.len() != zs.len() {
        return Err(Exception::function_clause_no_interner());
    }
    let out: Vec<Term> = Vec::with_capacity(xs.len());
    if xs.is_empty() {
        return Ok(NativeOutcome::Return(vec_to_list(out)));
    }
    if try_setup(
        process,
        &mut ctx,
        fun,
        &[xs[0].clone(), ys[0].clone(), zs[0].clone()],
    )? {
        Ok(NativeOutcome::ApplyFunCall {
            cont: ApplyFunContinuation::ListsZipwith3 {
                xs,
                ys,
                zs,
                next_idx: 1,
                out,
                fun_term: fun.clone(),
            },
        })
    } else {
        lists_zipwith3_4_inner(process, ctx, fun, list1, list2, list3).map(NativeOutcome::Return)
    }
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
        if callback_requested_halt(process, &ctx) {
            return Ok(ok_term());
        }
        out.push(result);
    }

    Ok(vec_to_list(out))
}

// ---------------------------------------------------------------------------
// Resume hooks (#54 -- called by the interp sentinel handler with the closure
// result after each user-fun call returns through the dispatch loop)
// ---------------------------------------------------------------------------

/// Resume `lists:filtermap/2`. Scrutinise the closure result for the in-flight
/// `pending_elem`, append to `out`, and either dispatch the next element or
/// return the final list.
#[allow(clippy::too_many_arguments)]
pub fn resume_lists_filtermap<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    input: Vec<Term>,
    next_idx: usize,
    mut out: Vec<Term>,
    pending_elem: Term,
    fun_term: Term,
    closure_result: Term,
) -> Result<NativeOutcome, Exception> {
    if let Some(value) = scrutinize_filtermap(closure_result, &pending_elem)? {
        out.push(value);
    }
    if next_idx >= input.len() {
        return Ok(NativeOutcome::Return(vec_to_list(out)));
    }
    let next_elem = input[next_idx].clone();
    if try_setup(
        process,
        &mut ctx,
        &fun_term,
        std::slice::from_ref(&next_elem),
    )? {
        Ok(NativeOutcome::ApplyFunCall {
            cont: ApplyFunContinuation::ListsFiltermap {
                input,
                next_idx: next_idx + 1,
                out,
                pending_elem: next_elem,
                fun_term,
            },
        })
    } else {
        // External-fun fallback: finish synchronously.
        let mut idx = next_idx;
        let mut acc = out;
        let mut elem = next_elem;
        loop {
            process.charge_reductions(1);
            let r = process.apply_fun(
                &fun_term,
                std::slice::from_ref(&elem),
                reborrow_ctx(&mut ctx),
            )?;
            if callback_requested_halt(process, &ctx) {
                return Ok(NativeOutcome::Return(ok_term()));
            }
            if let Some(value) = scrutinize_filtermap(r, &elem)? {
                acc.push(value);
            }
            idx += 1;
            if idx >= input.len() {
                return Ok(NativeOutcome::Return(vec_to_list(acc)));
            }
            elem = input[idx].clone();
        }
    }
}

/// Resume `lists:zipwith/3`. Push the closure result to `out` and dispatch the
/// next index, or return the final list.
#[allow(clippy::too_many_arguments)]
pub fn resume_lists_zipwith<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    xs: Vec<Term>,
    ys: Vec<Term>,
    next_idx: usize,
    mut out: Vec<Term>,
    fun_term: Term,
    closure_result: Term,
) -> Result<NativeOutcome, Exception> {
    out.push(closure_result);
    if next_idx >= xs.len() {
        return Ok(NativeOutcome::Return(vec_to_list(out)));
    }
    if try_setup(
        process,
        &mut ctx,
        &fun_term,
        &[xs[next_idx].clone(), ys[next_idx].clone()],
    )? {
        Ok(NativeOutcome::ApplyFunCall {
            cont: ApplyFunContinuation::ListsZipwith {
                xs,
                ys,
                next_idx: next_idx + 1,
                out,
                fun_term,
            },
        })
    } else {
        let mut idx = next_idx;
        let mut acc = out;
        loop {
            process.charge_reductions(1);
            let r = process.apply_fun(
                &fun_term,
                &[xs[idx].clone(), ys[idx].clone()],
                reborrow_ctx(&mut ctx),
            )?;
            if callback_requested_halt(process, &ctx) {
                return Ok(NativeOutcome::Return(ok_term()));
            }
            acc.push(r);
            idx += 1;
            if idx >= xs.len() {
                return Ok(NativeOutcome::Return(vec_to_list(acc)));
            }
        }
    }
}

/// Resume `lists:zipwith3/4`. As `resume_lists_zipwith` but three parallel
/// inputs.
#[allow(clippy::too_many_arguments)]
pub fn resume_lists_zipwith3<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    xs: Vec<Term>,
    ys: Vec<Term>,
    zs: Vec<Term>,
    next_idx: usize,
    mut out: Vec<Term>,
    fun_term: Term,
    closure_result: Term,
) -> Result<NativeOutcome, Exception> {
    out.push(closure_result);
    if next_idx >= xs.len() {
        return Ok(NativeOutcome::Return(vec_to_list(out)));
    }
    if try_setup(
        process,
        &mut ctx,
        &fun_term,
        &[
            xs[next_idx].clone(),
            ys[next_idx].clone(),
            zs[next_idx].clone(),
        ],
    )? {
        Ok(NativeOutcome::ApplyFunCall {
            cont: ApplyFunContinuation::ListsZipwith3 {
                xs,
                ys,
                zs,
                next_idx: next_idx + 1,
                out,
                fun_term,
            },
        })
    } else {
        let mut idx = next_idx;
        let mut acc = out;
        loop {
            process.charge_reductions(1);
            let r = process.apply_fun(
                &fun_term,
                &[xs[idx].clone(), ys[idx].clone(), zs[idx].clone()],
                reborrow_ctx(&mut ctx),
            )?;
            if callback_requested_halt(process, &ctx) {
                return Ok(NativeOutcome::Return(ok_term()));
            }
            acc.push(r);
            idx += 1;
            if idx >= xs.len() {
                return Ok(NativeOutcome::Return(vec_to_list(acc)));
            }
        }
    }
}

/// Resume `lists:merge/3` / `lists:umerge/3`. Drive the two-pointer merge (or
/// the umerge dedup pass) one comparator result at a time.
#[allow(clippy::too_many_arguments)]
pub fn resume_lists_merge<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    a: Vec<Term>,
    b: Vec<Term>,
    ai: usize,
    bi: usize,
    out: Vec<Term>,
    fun_term: Term,
    dedup: bool,
    phase: MergePhase,
    closure_result: Term,
) -> Result<NativeOutcome, Exception> {
    match phase {
        MergePhase::Merge => {
            let take_a = scrutinize_ord(closure_result)?;
            let mut work = MergeWork {
                a,
                b,
                ai,
                bi,
                out,
                dedup,
            };
            // Apply the comparator result to the current pair.
            if take_a {
                work.out.push(work.a[work.ai].clone());
                work.ai += 1;
            } else {
                work.out.push(work.b[work.bi].clone());
                work.bi += 1;
            }
            // Continue merging, or drain if a side is now exhausted.
            if work.ai >= work.a.len() || work.bi >= work.b.len() {
                return work.drain_and_continue(process, &mut ctx, &fun_term);
            }
            let pa = work.a[work.ai].clone();
            let pb = work.b[work.bi].clone();
            if try_setup(process, &mut ctx, &fun_term, &[pa, pb])? {
                Ok(NativeOutcome::ApplyFunCall {
                    cont: work.into_continuation(&fun_term, MergePhase::Merge),
                })
            } else {
                work.run_sync(process, &mut ctx, &fun_term)
            }
        }
        MergePhase::Dedup(mut dedup_state) => {
            // `out` is the merged Vec being deduped.
            let cmp = scrutinize_ord(closure_result)?;
            if let Some(survivors) = advance_dedup(&mut dedup_state, &out, cmp) {
                return Ok(NativeOutcome::Return(vec_to_list(survivors)));
            }
            if setup_dedup_compare(process, &mut ctx, &fun_term, &out, &dedup_state)? {
                Ok(NativeOutcome::ApplyFunCall {
                    cont: ApplyFunContinuation::ListsMerge {
                        a,
                        b,
                        ai,
                        bi,
                        out,
                        fun_term,
                        dedup: true,
                        phase: MergePhase::Dedup(dedup_state),
                    },
                })
            } else {
                match run_dedup_sync(process, &mut ctx, &fun_term, &out, dedup_state)? {
                    Some(survivors) => Ok(NativeOutcome::Return(vec_to_list(survivors))),
                    None => Ok(NativeOutcome::Return(ok_term())),
                }
            }
        }
    }
}

/// Resume `lists:sort/2`, `lists:usort/2`, or `maps:iterator/2` (fun-order).
/// Drive the merge-sort one comparator step at a time, then apply `post`.
pub fn resume_lists_sort<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    mut state: MergeSortState,
    fun_term: Term,
    post: SortPost,
    closure_result: Term,
) -> Result<NativeOutcome, Exception> {
    // The usort dedup pass parks under SortPost::Usort(Some(_)); dispatch it
    // separately (state.src carries the sorted source Vec).
    if let SortPost::Usort(Some(mut dedup)) = post {
        let source = state.src;
        let cmp = scrutinize_ord(closure_result)?;
        if let Some(survivors) = advance_dedup(&mut dedup, &source, cmp) {
            return Ok(NativeOutcome::Return(vec_to_list(survivors)));
        }
        if setup_dedup_compare(process, &mut ctx, &fun_term, &source, &dedup)? {
            return Ok(NativeOutcome::ApplyFunCall {
                cont: ApplyFunContinuation::ListsSort {
                    state: dedup_carrier_state(source),
                    fun_term,
                    post: SortPost::Usort(Some(dedup)),
                },
            });
        }
        return match run_dedup_sync(process, &mut ctx, &fun_term, &source, dedup)? {
            Some(survivors) => Ok(NativeOutcome::Return(vec_to_list(survivors))),
            None => Ok(NativeOutcome::Return(ok_term())),
        };
    }

    // Sort phase: apply the comparator result and advance.
    let take_left = scrutinize_ord(closure_result)?;
    match sort_step(&mut state, take_left) {
        SortStep::Done(sorted) => finish_sort(process, &mut ctx, &fun_term, sorted, post),
        SortStep::NeedCompare(a, b) => {
            if try_setup(process, &mut ctx, &fun_term, &[a.clone(), b.clone()])? {
                Ok(NativeOutcome::ApplyFunCall {
                    cont: ApplyFunContinuation::ListsSort {
                        state,
                        fun_term,
                        post,
                    },
                })
            } else {
                // External-fun fallback: drive the rest synchronously.
                let mut cur_a = a;
                let mut cur_b = b;
                loop {
                    let Some(tl) = call_ord_fun(process, &mut ctx, &fun_term, &cur_a, &cur_b)?
                    else {
                        return Ok(NativeOutcome::Return(ok_term()));
                    };
                    match sort_step(&mut state, tl) {
                        SortStep::Done(sorted) => {
                            return finish_sort(process, &mut ctx, &fun_term, sorted, post);
                        }
                        SortStep::NeedCompare(na, nb) => {
                            cur_a = na;
                            cur_b = nb;
                        }
                    }
                }
            }
        }
    }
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
    match term.view() {
        ReprView::Fun(c) => c.arity == expected_arity,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::{AtomIndex, FunClosure, FunKind};

    // -----------------------------------------------------------------------
    // StubProcess: drives the *_ho entry points through the synchronous
    // fallback (`setup_closure_entry` returns the default `Ok(None)`), so each
    // test exercises the same result-producing code the trap+resume path uses
    // (the sync drain loops in start_resumable_sort / start_resumable_merge /
    // the *_inner fallbacks). The fun's behaviour is selected by its
    // `FunClosure::index` code:
    //   0 / 7 -- (A, B) -> A =< B          (ascending ordering fun)
    //   1     -- (A, B) -> A >= B          (descending ordering fun)
    //   2     -- (X)    -> false           (filtermap drop-all)
    //   3     -- (X)    -> true            (filtermap keep-all)
    //   4     -- (X)    -> {true, X * 2}   (filtermap double)
    //   5     -- (X, Y) -> X + Y           (zipwith add)
    //   6     -- (X,Y,Z)-> X + Y + Z       (zipwith3 add)
    //   8     -- (..)   -> ok              (non-boolean / bad return)
    //   9     -- (X)    -> {ok, X}         (bad filtermap two-tuple)
    // -----------------------------------------------------------------------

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
            let code = match fun_term.view() {
                ReprView::Fun(f) => f.index,
                _ => return Err(Exception::badarg_no_interner()),
            };
            match code {
                0 | 7 => match (args[0].view(), args[1].view()) {
                    (ReprView::Int(a), ReprView::Int(b)) => Ok(bool_term(a <= b)),
                    _ => Err(Exception::badarg_no_interner()),
                },
                1 => match (args[0].view(), args[1].view()) {
                    (ReprView::Int(a), ReprView::Int(b)) => Ok(bool_term(a >= b)),
                    _ => Err(Exception::badarg_no_interner()),
                },
                2 => Ok(false_term()),
                3 => Ok(true_term()),
                4 => match args[0].view() {
                    ReprView::Int(v) => Ok(Term::tuple(vec![true_term(), Term::int(v * 2)])),
                    _ => Err(Exception::badarg_no_interner()),
                },
                5 => match (args[0].view(), args[1].view()) {
                    (ReprView::Int(a), ReprView::Int(b)) => Ok(Term::int(a + b)),
                    _ => Err(Exception::badarg_no_interner()),
                },
                6 => match (args[0].view(), args[1].view(), args[2].view()) {
                    (ReprView::Int(a), ReprView::Int(b), ReprView::Int(c)) => {
                        Ok(Term::int(a + b + c))
                    }
                    _ => Err(Exception::badarg_no_interner()),
                },
                8 => Ok(atom_term("ok")),
                9 => Ok(Term::tuple(vec![atom_term("ok"), args[0].clone()])),
                _ => Err(Exception::badarg_no_interner()),
            }
        }
    }

    fn atom_term(name: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
    }

    fn int(n: i64) -> Term {
        Term::int(n)
    }

    fn list(v: Vec<i64>) -> Term {
        vec_to_list(v.into_iter().map(int).collect())
    }

    /// Build a real `Repr::Fun` of the given arity, stashing the dispatch
    /// `code` in `FunClosure::index` so `StubProcess::apply_fun` can select
    /// the behaviour. A real fun is required so the `is_fun_arity` guard in
    /// the `*_ho` entry points passes.
    fn fun_a(code: u32, arity: u32) -> Term {
        let m = AtomIndex::pack(erly_symbols::Atom::from_utf8(b"stub").unwrap(), 0, 0);
        Term::fun(FunClosure {
            module: m.clone(),
            function: m,
            arity,
            fun_label: 0,
            env: vec![],
            index: code,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        })
    }

    fn true_term() -> Term {
        atom_term("true")
    }
    fn false_term() -> Term {
        atom_term("false")
    }
    fn bool_term(b: bool) -> Term {
        if b { true_term() } else { false_term() }
    }

    /// Run an `*_ho` entry point and unwrap the synchronous `NativeOutcome::Return`.
    fn term_of(result: Result<NativeOutcome, Exception>) -> Term {
        match result.expect("HO BIF must succeed") {
            NativeOutcome::Return(t) => t,
            other => panic!("expected NativeOutcome::Return (sync fallback), got {other:?}"),
        }
    }

    fn assert_list_eq(result: Term, expected: Vec<i64>) {
        let got = term_to_vec(&result).expect("result must be a proper list");
        let exp: Vec<Term> = expected.into_iter().map(int).collect();
        assert_eq!(got, exp, "list mismatch");
    }

    // sort/2 -------------------------------------------------------------

    #[test]
    fn sort_2_ascending() {
        let mut proc = StubProcess;
        let r = lists_sort_2_ho(&mut proc, None, &[fun_a(0, 2), list(vec![3, 1, 2])]);
        assert_list_eq(term_of(r), vec![1, 2, 3]);
    }

    #[test]
    fn sort_2_descending() {
        let mut proc = StubProcess;
        let r = lists_sort_2_ho(&mut proc, None, &[fun_a(1, 2), list(vec![1, 3, 2])]);
        assert_list_eq(term_of(r), vec![3, 2, 1]);
    }

    #[test]
    fn sort_2_empty_and_singleton() {
        let mut proc = StubProcess;
        let r = lists_sort_2_ho(&mut proc, None, &[fun_a(0, 2), list(vec![])]);
        assert_list_eq(term_of(r), vec![]);
        let r = lists_sort_2_ho(&mut proc, None, &[fun_a(0, 2), list(vec![42])]);
        assert_list_eq(term_of(r), vec![42]);
    }

    #[test]
    fn sort_2_larger_input_matches_reference() {
        let mut proc = StubProcess;
        let input = vec![9, 3, 7, 1, 8, 2, 6, 4, 5, 0, 3, 7];
        let mut expected = input.clone();
        expected.sort();
        let r = lists_sort_2_ho(&mut proc, None, &[fun_a(0, 2), list(input)]);
        assert_list_eq(term_of(r), expected);
    }

    // usort/2 ------------------------------------------------------------

    #[test]
    fn usort_2_removes_duplicates() {
        let mut proc = StubProcess;
        let r = lists_usort_2_ho(&mut proc, None, &[fun_a(0, 2), list(vec![3, 1, 2, 1])]);
        assert_list_eq(term_of(r), vec![1, 2, 3]);
    }

    #[test]
    fn usort_2_all_same() {
        let mut proc = StubProcess;
        let r = lists_usort_2_ho(&mut proc, None, &[fun_a(0, 2), list(vec![1, 1, 1])]);
        assert_list_eq(term_of(r), vec![1]);
    }

    #[test]
    fn usort_2_empty_and_singleton() {
        let mut proc = StubProcess;
        let r = lists_usort_2_ho(&mut proc, None, &[fun_a(0, 2), list(vec![])]);
        assert_list_eq(term_of(r), vec![]);
        let r = lists_usort_2_ho(&mut proc, None, &[fun_a(0, 2), list(vec![7])]);
        assert_list_eq(term_of(r), vec![7]);
    }

    // merge/3 ------------------------------------------------------------

    #[test]
    fn merge_3_ascending_disjoint() {
        let mut proc = StubProcess;
        let r = lists_merge_3_ho(
            &mut proc,
            None,
            &[fun_a(0, 2), list(vec![1, 3, 5]), list(vec![2, 4, 6])],
        );
        assert_list_eq(term_of(r), vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn merge_3_empty_lists() {
        let mut proc = StubProcess;
        let r = lists_merge_3_ho(&mut proc, None, &[fun_a(0, 2), list(vec![]), list(vec![])]);
        assert_list_eq(term_of(r), vec![]);
    }

    #[test]
    fn merge_3_stable_takes_left_on_equal() {
        // L1 = [3,5], L2 = [4,5]; equal 5s -> L1's first. Expected [3,4,5,5].
        let mut proc = StubProcess;
        let r = lists_merge_3_ho(
            &mut proc,
            None,
            &[fun_a(0, 2), list(vec![3, 5]), list(vec![4, 5])],
        );
        assert_list_eq(term_of(r), vec![3, 4, 5, 5]);
    }

    // umerge/3 -----------------------------------------------------------

    #[test]
    fn umerge_3_deduplicates_on_merge() {
        let mut proc = StubProcess;
        let r = lists_umerge_3_ho(
            &mut proc,
            None,
            &[fun_a(0, 2), list(vec![1, 2, 3]), list(vec![2, 3, 4])],
        );
        assert_list_eq(term_of(r), vec![1, 2, 3, 4]);
    }

    // filtermap/2 --------------------------------------------------------

    #[test]
    fn filtermap_drop_all() {
        let mut proc = StubProcess;
        let r = lists_filtermap_2_ho(&mut proc, None, &[fun_a(2, 1), list(vec![1, 2, 3])]);
        assert_list_eq(term_of(r), vec![]);
    }

    #[test]
    fn filtermap_keep_all() {
        let mut proc = StubProcess;
        let r = lists_filtermap_2_ho(&mut proc, None, &[fun_a(3, 1), list(vec![1, 2, 3])]);
        assert_list_eq(term_of(r), vec![1, 2, 3]);
    }

    #[test]
    fn filtermap_double_all() {
        let mut proc = StubProcess;
        let r = lists_filtermap_2_ho(&mut proc, None, &[fun_a(4, 1), list(vec![1, 2, 3])]);
        assert_list_eq(term_of(r), vec![2, 4, 6]);
    }

    #[test]
    fn filtermap_empty_list() {
        let mut proc = StubProcess;
        let r = lists_filtermap_2_ho(&mut proc, None, &[fun_a(3, 1), list(vec![])]);
        assert_list_eq(term_of(r), vec![]);
    }

    // zipwith/3 ----------------------------------------------------------

    #[test]
    fn zipwith_add_two_lists() {
        let mut proc = StubProcess;
        let r = lists_zipwith_3_ho(
            &mut proc,
            None,
            &[fun_a(5, 2), list(vec![1, 2, 3]), list(vec![10, 20, 30])],
        );
        assert_list_eq(term_of(r), vec![11, 22, 33]);
    }

    #[test]
    fn zipwith_empty_lists() {
        let mut proc = StubProcess;
        let r = lists_zipwith_3_ho(&mut proc, None, &[fun_a(5, 2), list(vec![]), list(vec![])]);
        assert_list_eq(term_of(r), vec![]);
    }

    #[test]
    fn zipwith_mismatched_lengths_function_clause() {
        let mut proc = StubProcess;
        let err = lists_zipwith_3_ho(
            &mut proc,
            None,
            &[fun_a(5, 2), list(vec![1, 2]), list(vec![10])],
        )
        .unwrap_err();
        assert_function_clause(&err);
    }

    // zipwith3/4 ---------------------------------------------------------

    #[test]
    fn zipwith3_add_three_lists() {
        let mut proc = StubProcess;
        let r = lists_zipwith3_4_ho(
            &mut proc,
            None,
            &[
                fun_a(6, 3),
                list(vec![1, 2]),
                list(vec![10, 20]),
                list(vec![100, 200]),
            ],
        );
        assert_list_eq(term_of(r), vec![111, 222]);
    }

    // -------------------------------------------------------------------
    // OTP error-class fidelity (verified against live OTP 29.0.1)
    // -------------------------------------------------------------------

    use dreamvm_error::Class;

    fn assert_case_clause(exc: &Exception, expected_value: Term) {
        assert_eq!(exc.class, Class::Error, "class must be error");
        let expected = Term::tuple(vec![atom_term("case_clause"), expected_value]);
        assert_eq!(exc.value, expected, "reason must be {{case_clause, V}}");
    }

    fn assert_function_clause(exc: &Exception) {
        assert_eq!(exc.class, Class::Error, "class must be error");
        assert_eq!(exc.value, atom_term("function_clause"));
    }

    // F-0005: ordering fun returning a non-boolean raises {case_clause, V}.
    #[test]
    fn sort_2_non_boolean_ord_fun_raises_case_clause() {
        let mut proc = StubProcess;
        let err = lists_sort_2_ho(&mut proc, None, &[fun_a(8, 2), list(vec![2, 1])]).unwrap_err();
        assert_case_clause(&err, atom_term("ok"));
    }

    #[test]
    fn usort_2_non_boolean_ord_fun_raises_case_clause() {
        let mut proc = StubProcess;
        let err =
            lists_usort_2_ho(&mut proc, None, &[fun_a(8, 2), list(vec![2, 1, 1])]).unwrap_err();
        assert_case_clause(&err, atom_term("ok"));
    }

    #[test]
    fn merge_3_non_boolean_ord_fun_raises_case_clause() {
        let mut proc = StubProcess;
        let err = lists_merge_3_ho(
            &mut proc,
            None,
            &[fun_a(8, 2), list(vec![1]), list(vec![2])],
        )
        .unwrap_err();
        assert_case_clause(&err, atom_term("ok"));
    }

    // F-0006: a non-list argument raises function_clause (NOT badarg).
    #[test]
    fn sort_2_non_list_raises_function_clause() {
        let mut proc = StubProcess;
        let err = lists_sort_2_ho(&mut proc, None, &[fun_a(0, 2), atom_term("foo")]).unwrap_err();
        assert_function_clause(&err);
    }

    #[test]
    fn filtermap_2_non_list_raises_function_clause() {
        let mut proc = StubProcess;
        let err =
            lists_filtermap_2_ho(&mut proc, None, &[fun_a(3, 1), atom_term("foo")]).unwrap_err();
        assert_function_clause(&err);
    }

    #[test]
    fn zipwith_3_non_list_raises_function_clause() {
        let mut proc = StubProcess;
        let err = lists_zipwith_3_ho(
            &mut proc,
            None,
            &[fun_a(5, 2), atom_term("foo"), list(vec![1])],
        )
        .unwrap_err();
        assert_function_clause(&err);
    }

    // F-0007: filtermap callback returning a non-{false,true,{true,V}} value
    // raises {case_clause, V}.
    #[test]
    fn filtermap_2_bad_atom_return_raises_case_clause() {
        let mut proc = StubProcess;
        let err = lists_filtermap_2_ho(&mut proc, None, &[fun_a(8, 1), list(vec![1])]).unwrap_err();
        assert_case_clause(&err, atom_term("ok"));
    }

    #[test]
    fn filtermap_2_bad_tuple_return_raises_case_clause() {
        let mut proc = StubProcess;
        let err = lists_filtermap_2_ho(&mut proc, None, &[fun_a(9, 1), list(vec![1])]).unwrap_err();
        assert_case_clause(&err, Term::tuple(vec![atom_term("ok"), int(1)]));
    }

    // Arity-guard fidelity: a non-fun first arg raises function_clause.
    #[test]
    fn sort_2_non_fun_raises_function_clause() {
        let mut proc = StubProcess;
        let err =
            lists_sort_2_ho(&mut proc, None, &[atom_term("nope"), list(vec![1])]).unwrap_err();
        assert_function_clause(&err);
    }
}
