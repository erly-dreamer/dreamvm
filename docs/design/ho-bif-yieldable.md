# Native HO BIFs yieldable on long inputs -- implementation spec

## Status

LANDED (all ten BIFs converted to trap+resume; differential oracle at 40
vectors; three latent interp bugs fixed). This doc is the implemented
spec. Implements the plan.md landmine "multi-item apply_fun
trap+resume" and the backlog entry **"Native HO BIFs yieldable on long
inputs"** (`docs/process/backlog.md`, ## Stdlib BIFs). No users / no
backcompat constraints (pre-1.0).

## Problem

The native higher-order `lists:*` and `maps:*` BIFs registered in the
two `HoBifTable`s call the user-supplied fun via the **synchronous**
`BifProcess::apply_fun` in a Rust loop. `apply_fun` runs the closure
body through a recursive, **non-preemptible** `dispatch_loop` call (see
the `apply_fun_inner` doc comment at `dreamvm-interp/src/lib.rs:5242`
and `APPLY_FUN_MAX_DEPTH`). Consequences on a long input:

1. **Scheduler starvation.** The whole loop runs inside one BIF call,
   inside one slot, without ever returning to the run loop. A
   `lists:sort/2` over a 1e6-element list freezes the scheduler thread:
   every other BEAM process on that scheduler stalls until the sort
   finishes. This violates BEAM preemption semantics.
2. **No reduction accounting across fun calls.** The loop charges
   reductions (`process.charge_reductions(1)` per call) but never
   yields when the budget (`SLOT_BUDGET = 4000`,
   `dreamvm-interp/src/lib.rs:921`) is exhausted, because control never
   leaves the BIF body to reach the run loop's budget check.
3. **Closures that park are faulted.** A fun that does `receive` (or
   any async trap) inside the comparator/combiner trips the
   `apply_fun_interp_fault` (the exact failure mode the `EtsFold`
   migration fixed for `ets:foldl/3` -- see
   `crates/dreamvm/tests/ets_foldl_receive_park.rs`).

## What OTP actually does (the authority)

**None of the named BIFs are C BIFs and none of them `BIF_TRAP`.** They
are ordinary pure-Erlang functions in `lib/stdlib/src/{lists,maps}.erl`.
Confirmed against the pinned OTP checkout (`~/github/erlang/otp`):

- `erts/emulator/beam/bif.tab` contains **no** entry for any of
  `lists:{sort/2,usort/2,merge/3,umerge/3,filtermap/2,zipwith/3,
  zipwith3/4}` or `maps:{merge_with/3,intersect_with/3,iterator/2}`.
- `erts/emulator/beam/erl_bif_lists.c` implements only `append/2`,
  `++`, `--`/`subtract/2`, `member/2`, `reverse/2` as C BIFs. The
  user-fun-driven ones are absent.
- The Erlang clauses:
  - `lists:sort/2` -- `lib/stdlib/src/lists.erl:1882` (`sort(Fun, [])`),
    `:1886` (`sort(Fun, [X, Y | T])`). Recursive 2-way/N-way merge in
    Erlang.
  - `lists:usort/2` -- `lib/stdlib/src/lists.erl` `usort(Fun, ...)`.
  - `lists:merge/3` -- `:1921` (`merge(Fun, L1, L2)`).
  - `lists:umerge/3` -- `umerge(Fun, L1, L2)`.
  - `lists:filtermap/2` -- `:2604` (`filtermap(F, List)`).
  - `lists:zipwith/3` -- `:932` (delegates to `zipwith/4` with `fail`),
    element clause `:965`.
  - `lists:zipwith3/4` -- delegates to `zipwith3/5` with `fail`.
  - `maps:merge_with/3` -- `lib/stdlib/src/maps.erl:384`.
  - `maps:intersect_with/3` -- `:255`.
  - `maps:iterator/2` (fun-order) -- `:1070`
    (`iterator(M, CmpFun) when is_map(M), is_function(CmpFun, 2)`),
    body `Keys = lists:sort(CmpFun, maps:keys(M)), [Keys | M]`.

**How OTP yields:** every `Fun(...)` call inside these functions is a
normal Erlang call that consumes a reduction. When the process exhausts
its reduction budget mid-traversal, the scheduler preempts it at that
call boundary exactly as it would any other Erlang recursion. There is
no special trap machinery -- the recursion *is* the yield point.

**Therefore DREAM matches OTP by making each user-fun call a normal
reduction-counted dispatch step**, i.e. the trap+resume substrate. The
RESULTS are identical to today's synchronous path (the migration is
purely about *when* control returns to the scheduler, never about *what*
value is produced). That is the differential invariant the test plan
pins.

A second consequence of "they are pure Erlang": there is a legitimate
fallback. If the autoloaded `.beam` bodies of `lists`/`maps` are
present, the call could in principle run through the user-module body
(like the dropped `maps:map/2` intercept did). We do **not** take that
route here -- the native intercepts exist for these specific BIFs and we
keep them, converting them to trap+resume so they stay native *and*
preemptible. (Dropping the intercepts entirely is a larger,
separately-scoped change; out of scope for this spec.)

## The working template: `EtsFold`

`ets:foldl/3` and `ets:foldr/3` already do exactly this. Read these
together; the new variants are modelled on them verbatim:

- The continuation variant: `ApplyFunContinuation::EtsFold { objects,
  next_idx, acc, fun_term, kind }` -- `dreamvm-error/src/lib.rs:108`.
- The trap entry (first iteration): `fold_objects` --
  `dreamvm-ets/src/registry.rs:1989`. Calls
  `proc.setup_closure_entry(fun_term, &first_args, ...)`; on `Some(())`
  returns `Ok(BifReturn::ApplyFunCall { cont: EtsFold { ... } })`; on
  `None` (stub / external fun) runs the synchronous loop as fallback.
- The resume hook: `resume_ets_fold` --
  `dreamvm-ets/src/registry.rs:2053`. Threads `closure_result` into the
  acc, and either re-traps (more items) via another
  `setup_closure_entry` + `ApplyFunCall`, or returns
  `BifReturn::Term(acc)`.
- The dispatcher wiring: the `op_call_ext` ETS HO arm at
  `dreamvm-interp/src/lib.rs:10638` (non-tail) and the `op_call_ext_only`
  tail arm; the sentinel handler arm
  `handle_sentinel_with_pending_apply_fun` at `:7437`; the
  `InterpError::ApplyFunRequested` exit at `:1208` / `:10690`.

`maps:update_with/{3,4}` is the *single-call* version of the same
template (`MapsUpdateWith3/4` -- `dreamvm-error/src/lib.rs:87`,
`maps_update_with_3_ho` -- `dreamvm-bif-maps/src/higher_order.rs:99`,
`resume_maps_update_with_3` -- `:264`). Note its `HoBifTable::dispatch`
**already** returns `Result<BifReturn, Exception>`
(`dreamvm-bif-maps/src/dispatch.rs:464`); the maps call-sites are
already adapted. The lists table is the one still returning
`Result<Term, Exception>` (`dreamvm-bif-lists/src/dispatch.rs:582`).

---

## 1. Inventory and continuation-shape grouping

The crux: these BIFs are **not** uniform. Three of them
(filtermap/2, zipwith/3, zipwith3/4) are linear single-pass maps and map
cleanly onto the `EtsFold` list-tail+acc shape. The sort/merge family
has non-linear control flow (a merge-sort recursion tree, a two-pointer
merge) and needs an explicit resumable state machine. The `iterator/2`
fun-order case is `sort/2` wearing a hat.

### Group A -- single-list linear map (acc = output Vec)

The fun is called once per element, left to right, result appended to an
output Vec. Direct analogue of `EtsFold` (acc is the growing output
instead of a threaded scalar).

| BIF | fun arity | per-call shape | result map |
|-----|-----------|----------------|------------|
| `lists:filtermap/2` | 1 | `Fun(Elem)` -> `false` / `true` / `{true,V}` | `false`->drop, `true`->keep `Elem`, `{true,V}`->push `V`, else `{case_clause,V}` |

Current loop: `lists_filtermap_2_inner`
(`dreamvm-bif-lists/src/higher_order.rs:324`). The result scrutiny
(`false`/`true`/`{true,V}`/else->case_clause) must move into the resume
hook because it runs on each fun *return*.

Continuation state needed: `input: Vec<Term>` (the source elements,
snapshotted at entry), `next_idx: usize`, `out: Vec<Term>` (the
accumulated output), `fun_term: Term`.

### Group B -- two/three-list zip (acc = output Vec, parallel tails)

The fun is called once per index across N parallel lists; result pushed
to output. Like Group A but the per-iteration argument set is drawn from
N synchronized cursors.

| BIF | fun arity | per-call shape |
|-----|-----------|----------------|
| `lists:zipwith/3` | 2 | `Fun(X, Y)` -> `V`, push `V` |
| `lists:zipwith3/4` | 3 | `Fun(X, Y, Z)` -> `V`, push `V` |

Current loops: `lists_zipwith_3_inner` (`:389`), `lists_zipwith3_4_inner`
(`:443`). Length check (`xs.len() != ys.len()` -> `function_clause`)
happens **before** any fun call -- it stays in the trap-entry function,
not the resume hook.

Continuation state needed: `lists: Vec<Vec<Term>>` (2 or 3 parallel
input Vecs) OR a fixed `xs/ys[/zs]` tuple, `next_idx: usize`,
`out: Vec<Term>`, `fun_term: Term`. Two parallel inputs and three
parallel inputs are distinct variants (different fun arity, different
arg-assembly) -- do not over-generalise into one `Vec<Vec<Term>>`
variant; that buys nothing and obscures the arg shape. (Simplicity
discipline: 3 similar lines beat a premature abstraction.)

### Group C -- merge of two pre-sorted lists (two-pointer state machine)

The fun is the ordering comparator `Fun(A, B) -> bool`. The merge walks
two cursors; each comparator call decides which side advances. This is
**not** a linear fold: the next argument pair depends on the previous
comparator result. The continuation must carry both cursors and the
output so far.

| BIF | fun arity | per-call shape | post-merge |
|-----|-----------|----------------|------------|
| `lists:merge/3` | 2 (ord) | `Fun(a[ai], b[bi])` -> bool; true->take a, advance ai; false->take b, advance bi | none |
| `lists:umerge/3` | 2 (ord) | same merge | then dedup pass (also fun-driven) |

Current loops: `merge_sorted_vecs_by_fun`
(`dreamvm-bif-lists/src/higher_order.rs:562`) for the merge;
`lists_umerge_3_inner` (`:261`) adds a dedup pass that itself calls the
comparator twice per surviving element (`Fun(last,elem)` &&
`Fun(elem,last)`).

Continuation state needed (merge phase): `a: Vec<Term>`, `b: Vec<Term>`,
`ai: usize`, `bi: usize`, `out: Vec<Term>`, `fun_term: Term`, plus the
comparator result is consumed on resume to decide the advance. When one
side is exhausted, the remaining tail of the other is appended with **no
further fun calls** -- so the resume hook must detect exhaustion and
either drain-and-return, or (umerge) drain then enter the dedup phase.

**umerge dedup phase** is itself a fun-driven pass over the merged Vec
(Group-C-equivalence: `Fun(last, elem) && Fun(elem, last)`). It is a
second state machine with two comparator calls per element. See
"Sharp edges -> umerge two-call dedup" below for why this needs a
sub-phase marker in the continuation.

### Group D -- merge-sort by comparator (recursion-tree state machine)

`sort/2`, `usort/2`, and `maps:iterator/2` (fun-order) all bottom out in
`merge_sort_by_fun` (`dreamvm-bif-lists/src/higher_order.rs:477`;
`merge_sort_by_fun_maps`, `dreamvm-bif-maps/src/higher_order.rs:474` is a
verbatim copy). Bottom-up merge sort: runs of width 1, 2, 4, ... each
"pass" merges adjacent runs via `merge_slices`. Every `merge_slices` is a
two-pointer comparator walk (Group C). So a sort is a *sequence of
Group-C merges* with bookkeeping (current `width`, current run offset
`i`, src/buf swap state).

| BIF | fun arity | shape | post |
|-----|-----------|-------|------|
| `lists:sort/2` | 2 (ord) | bottom-up merge sort | none |
| `lists:usort/2` | 2 (ord) | merge sort | then dedup pass (Group-C-equivalence) |
| `maps:iterator/2` fun | 2 (ord) | merge sort the **keys** | wrap as `[SortedKeys | Map]` |

Continuation state needed (sort phase): the full bottom-up merge-sort
control state -- `src: Vec<Term>`, `buf: Vec<Term>`, `n: usize`,
`width: usize`, `i: usize` (current run offset within the pass), and the
inner merge cursors (`left/mid/right`, `ai/bi/di`) for the
currently-active `merge_slices`, plus `fun_term`. On each comparator
return, advance the inner merge by one step; when the inner merge
completes, advance `i`; when the pass completes, swap src/buf and double
`width`; when `width >= n`, the sort is done -> proceed to the
post-phase (return list / dedup / wrap-as-iterator).

This is the most involved variant. **Design decision:** rather than
explode the bottom-up loop variables into the continuation enum, model
the sort state as a single owned struct `MergeSortState` (defined in
`dreamvm-bif-lists`, re-exported through the continuation) that has a
`fn step(&mut self, last_cmp: Option<bool>) -> SortStep` driver where
`SortStep` is `{ NeedCompare(Term, Term) | Done(Vec<Term>) }`. The
continuation variant then carries `MergeSortState` + `fun_term` + a
`post: SortPost` discriminator (`Plain` / `Usort` / `MapsIterator(map)`).
This keeps the gnarly index arithmetic in one tested place and the
continuation enum readable. The struct lives in `dreamvm-error`'s
`ApplyFunContinuation`? No -- see the layering note in section 3: the
state struct is **owned by** `dreamvm-bif-lists`; the continuation
variant in `dreamvm-error` carries it. That requires `dreamvm-error` to
name the type. Resolve by defining the small plain-data state structs in
`dreamvm-error` alongside `ApplyFunContinuation` (it already holds
`EtsFoldKind` for exactly this reason -- the doc comment at
`dreamvm-error/src/lib.rs:55` says so), and the *driver methods*
(`step`) as inherent impls in `dreamvm-bif-lists` on the re-exported
type. `dreamvm-bif-lists` already depends on `dreamvm-error`.

### Group summary

| Group | BIFs | continuation shape |
|-------|------|--------------------|
| A linear map | `lists:filtermap/2` | input Vec + idx + out Vec |
| B zip | `lists:zipwith/3`, `lists:zipwith3/4` | 2/3 parallel Vecs + idx + out Vec |
| C two-pointer merge | `lists:merge/3`, `lists:umerge/3` | a,b Vecs + ai,bi cursors + out + (umerge) dedup sub-phase |
| D merge-sort | `lists:sort/2`, `lists:usort/2`, `maps:iterator/2` fun | `MergeSortState` + post-discriminator |

`maps:merge_with/3` and `maps:intersect_with/3` are **Group A-like** but
keyed: a linear pass over the collision/intersection keys, one combiner
call per shared key, threading a result Vec. They get their own variants
(`MapsMergeWith`, `MapsIntersectWith`) carrying the work-list of
pending `(key, v1, v2)` triples + idx + partial result map pairs. See
the per-BIF detail in section 3.

---

## 2. `HoBifTable::dispatch` signature change + call-site blast radius

### lists `HoBifTable::dispatch`

Change the return type at `dreamvm-bif-lists/src/dispatch.rs:582` from:

```rust
pub fn dispatch<P: BifProcess + ?Sized>(...) -> Result<Term, Exception>
```

to:

```rust
pub fn dispatch<P: BifProcess + ?Sized>(...) -> Result<BifReturn, Exception>
```

Each match arm body changes from `Result<Term, Exception>` to
`Result<BifReturn, Exception>`. The seven HO functions
(`lists_sort_2_ho`, `lists_usort_2_ho`, `lists_merge_3_ho`,
`lists_umerge_3_ho`, `lists_filtermap_2_ho`, `lists_zipwith_3_ho`,
`lists_zipwith3_4_ho` -- `dreamvm-bif-lists/src/higher_order.rs`) change
their signatures to return `Result<BifReturn, Exception>` and implement
the trap+resume + sync-fallback pattern (section 3). Add
`use dreamvm_error::BifReturn;` to `dispatch.rs` (already imported in
`higher_order.rs` via the maps pattern; mirror it).

The maps table already returns `BifReturn`
(`dreamvm-bif-maps/src/dispatch.rs:464`); `merge_with/3`,
`intersect_with/3`, `iterator/2` currently do `.map(BifReturn::Term)`
(`:484`-`:488`). Those three function bodies change to emit
`ApplyFunCall` directly (drop the `.map(BifReturn::Term)` wrapper since
they now return `BifReturn` natively).

### Call-site enumeration

`grep` for `lists_ho_bif_table` / `maps_ho_bif_table` dispatch in
`dreamvm-interp/src/lib.rs`:

**lists table -- 2 call-sites (both currently assume `Ok(Term)`):**

1. `op_call_ext` non-tail HO-lists arm, **`:10478`** -- currently:
   ```rust
   match result {
       Ok(result) => { self.process.x_regs[0] = result; self.process.ip += 1; }
       Err(exc) => return Err(InterpError::Exception(exc)),
   }
   ```
   becomes the three-arm `BifReturn` match (mirror the maps arm at
   `:10510`): `Term` -> set X0 + `ip = outer_resume_ip`; `ApplyFunCall`
   -> `InterpError::ApplyFunRequested { closure_entry_ip, resume_ip:
   outer_resume_ip, cont }`; `Trap` -> `unreachable!`. Capture
   `outer_resume_ip = self.process.ip + 1` before dispatch (the maps arm
   already does, `:10498`).
2. `op_call_ext_only` (tail) HO-lists arm, **`:11482`** -- currently:
   ```rust
   Ok(result) => { self.process.x_regs[0] = result; return self.tail_return_step(); }
   ```
   becomes the tail three-arm match (mirror the maps tail arm at
   `:11513`, including the `call_stack.pop()` resume-IP recovery for the
   `ApplyFunCall` case -- see Sharp edges -> tail-call resume IP).

**maps table -- 2 call-sites (already adapted, NO change needed):**

3. `op_call_ext` non-tail HO-maps arm, `:10504` -- already full
   `BifReturn` match.
4. `op_call_ext_only` tail HO-maps arm, `:11507` -- already full
   `BifReturn` match with `call_stack.pop()` recovery.

The maps sites compile unchanged once `merge_with`/`intersect_with`/
`iterator` emit `ApplyFunCall` instead of always `Term` -- the
`ApplyFunCall` arm is already wired.

**Apply path (`erlang:apply/3`):** the lists/maps HO tables are **not**
consulted on the `apply/3` path -- `static_bif_ref` there resolves
against `self.bif_table` (the erlang BIF table) only
(`dreamvm-interp/src/lib.rs:9268`), and `apply(lists, sort, [...])`
falls through to autoloading `lists.beam`. So **no apply-path call-site
needs to change** for these BIFs. (The generic `ApplyFunCall` arms at
`:9343` / `:9410` already exist for the BIFs that do route there; they
remain untouched.)

**Net blast radius: 2 call-sites to edit (both lists), in
`dreamvm-interp/src/lib.rs`** (`:10478`, `:11482`), plus the lists
`dispatch` signature and the seven lists HO function bodies, plus the
three maps HO function bodies (`merge_with`/`intersect_with`/`iterator`).
The interp's `match result` arms are the only interp edits.

No other crate calls `ListsHoBifTable::dispatch` or
`MapsHoBifTable::dispatch` (confirmed: the only `dispatch::<ProcessImpl<P>>`
HO-lists/maps call-sites are the four enumerated above; tests call the
`*_inner` helpers directly, bypassing `dispatch`).

---

## 3. New `ApplyFunContinuation` variants

All variants are added to `ApplyFunContinuation`
(`dreamvm-error/src/lib.rs:81`). Plain-data only (the enum derives
`Debug, Clone, PartialEq`); driver logic lives in the BIF crates. Field
types are `dreamvm_term::Term` / `Vec<...>` / `usize` -- same as
`EtsFold`.

### Group A -- `ListsFiltermap`

```rust
/// lists:filtermap/2 -- single-list linear filter+map.
ListsFiltermap {
    input: Vec<dreamvm_term::Term>,   // source elements, snapshot at entry
    next_idx: usize,                  // index of the elem whose Fun(Elem) just returned
    out: Vec<dreamvm_term::Term>,     // accumulated output
    fun_term: dreamvm_term::Term,
},
```
Note: `next_idx` names the element the *outstanding* call was made for
(consistent with `EtsFold`, where `next_idx` is the next to dispatch and
the in-flight one is `next_idx - 1`). Pick one convention and document
it on the variant; the EtsFold convention is "`next_idx` = the next to
dispatch; the in-flight call is for `objects[next_idx-1]`". Mirror it:
store `next_idx` = next-to-dispatch, and stash the in-flight element via
`out`/recompute. For filtermap the in-flight element's *value* is needed
on resume (the `{true, ...}` / `true` arms reference `Elem`), so carry
it explicitly:
```rust
    pending_elem: dreamvm_term::Term,  // the Elem whose Fun(Elem) is in flight
```

### Group B -- `ListsZipwith` and `ListsZipwith3`

```rust
/// lists:zipwith/3 -- two-list element-wise map.
ListsZipwith {
    xs: Vec<dreamvm_term::Term>,
    ys: Vec<dreamvm_term::Term>,
    next_idx: usize,                  // next index to dispatch
    out: Vec<dreamvm_term::Term>,
    fun_term: dreamvm_term::Term,
},
/// lists:zipwith3/4 -- three-list element-wise map.
ListsZipwith3 {
    xs: Vec<dreamvm_term::Term>,
    ys: Vec<dreamvm_term::Term>,
    zs: Vec<dreamvm_term::Term>,
    next_idx: usize,
    out: Vec<dreamvm_term::Term>,
    fun_term: dreamvm_term::Term,
},
```
Zip results push `closure_result` directly (no scrutiny), so no
`pending_elem` is needed -- the resume hook appends `closure_result` to
`out` and dispatches `next_idx` (or returns).

### Group C -- `ListsMerge` (+ umerge sub-phase)

```rust
/// lists:merge/3 and lists:umerge/3 -- two-pointer comparator merge.
ListsMerge {
    a: Vec<dreamvm_term::Term>,
    b: Vec<dreamvm_term::Term>,
    ai: usize,                        // cursor into a
    bi: usize,                        // cursor into b
    out: Vec<dreamvm_term::Term>,
    fun_term: dreamvm_term::Term,
    phase: MergePhase,                // Merge | Dedup { dedup_idx, result }
},
```
where (defined in `dreamvm-error`, plain data):
```rust
pub enum MergePhase {
    /// Plain merge/3: when both cursors land, emit out and finish.
    Merge,
    /// umerge/3 dedup pass over the merged Vec (Group-C-equivalence).
    /// `dedup_idx` walks `out` (the merged result); `result` accumulates
    /// survivors; `sub` tracks the two comparator calls per element.
    Dedup { dedup_idx: usize, result: Vec<dreamvm_term::Term>, sub: DedupSub },
}
pub enum DedupSub {
    /// Awaiting Fun(last, elem) -- the first of the equivalence pair.
    AwaitLe,
    /// Awaiting Fun(elem, last) -- carries the result of Fun(last, elem).
    AwaitGe { le: bool },
}
```
The comparator-result interpretation (`Fun(a,b)` true -> take `a`) and
the case-clause-on-non-boolean rule (`call_ord_fun`,
`dreamvm-bif-lists/src/higher_order.rs:76`) move into the resume hook.

### Group D -- `ListsSort`

```rust
/// lists:sort/2, lists:usort/2, maps:iterator/2 (fun-order) -- comparator
/// merge-sort. The bottom-up merge-sort control state is a single owned
/// struct so the continuation enum stays readable.
ListsSort {
    state: MergeSortState,            // src/buf/n/width/i + inner merge cursors
    fun_term: dreamvm_term::Term,
    post: SortPost,
},
```
where (plain data in `dreamvm-error`; driver `impl` in
`dreamvm-bif-lists`):
```rust
pub struct MergeSortState {
    pub src: Vec<dreamvm_term::Term>,
    pub buf: Vec<dreamvm_term::Term>,
    pub n: usize,
    pub width: usize,
    pub i: usize,                     // current run-pair offset in this pass
    // inner merge_slices cursors for the active run-pair:
    pub left: usize, pub mid: usize, pub right: usize,
    pub ai: usize, pub bi: usize, pub di: usize,
}
pub enum SortPost {
    /// sort/2: return vec_to_list(sorted).
    Plain,
    /// usort/2: dedup pass after the sort (re-uses MergePhase::Dedup logic).
    Usort { dedup: Option<DedupState> },
    /// maps:iterator/2 fun-order: wrap as [SortedKeys | Map].
    MapsIterator { map: dreamvm_term::Term },
}
```
`DedupState` is the same `{ dedup_idx, result, sub }` shape as
`MergePhase::Dedup` (factor it into one `DedupState` struct shared by
`MergePhase::Dedup` and `SortPost::Usort` to avoid duplication -- it is a
genuine repeated shape, not premature abstraction).

The `MergeSortState::step(&mut self, last_cmp: bool) -> SortStep` driver
(in `dreamvm-bif-lists`) applies `last_cmp` to the active `merge_slices`,
advances `ai/bi/di`; on inner-merge completion advances `i`; on
pass-completion swaps `src`/`buf` and doubles `width`; returns
`SortStep::NeedCompare(a_elem, b_elem)` for the next comparator call or
`SortStep::Done(sorted_vec)` when `width >= n`. The **first** comparator
pair is produced by a `MergeSortState::start()` that initialises width=1
and finds the first run-pair that actually needs a compare (runs of
length 0/1 against an empty right side are appended without a call --
mirror `merge_slices`' tail-drain loops).

### maps Group-A-keyed -- `MapsMergeWith`, `MapsIntersectWith`

```rust
/// maps:merge_with/3 -- combiner over colliding keys.
MapsMergeWith {
    result: Vec<(dreamvm_term::Term, dreamvm_term::Term)>, // seeded with map1 pairs (sorted)
    collisions: Vec<(usize, dreamvm_term::Term, dreamvm_term::Term, dreamvm_term::Term)>,
        // (idx_in_result, key, v1, v2) for each shared key, in iteration order
    next_idx: usize,                  // next collision to combine
    fun_term: dreamvm_term::Term,
},
/// maps:intersect_with/3 -- combiner over shared keys.
MapsIntersectWith {
    shared: Vec<(dreamvm_term::Term, dreamvm_term::Term, dreamvm_term::Term)>, // (key, v1, v2)
    next_idx: usize,
    result: Vec<(dreamvm_term::Term, dreamvm_term::Term)>, // (key, combined) accumulated, sorted
    fun_term: dreamvm_term::Term,
},
```
Rationale: in `maps_merge_with_3_ho`
(`dreamvm-bif-maps/src/higher_order.rs:311`) the keys-only-in-map2 are
inserted with **no** combiner call -- do that work in the trap-entry
function (pre-compute `result` seeded with map1 and all
non-colliding map2 keys spliced in), and carry only the *colliding* keys
as the pending work-list. Each resume splices `closure_result` into
`result[idx]`. This keeps the fun-call sequence and the
`merge_with`/`intersect_with` argument order (`Fun(K, V1, V2)`, V1 from
map1) byte-identical to today's synchronous loop.

---

## 4. Resume handlers in `handle_sentinel_with_pending_apply_fun`

Add one match arm per new variant in
`handle_sentinel_with_pending_apply_fun`
(`dreamvm-interp/src/lib.rs:7428`). Each delegates to a `resume_*` hook
in the owning BIF crate (mirror the `EtsFold` arm at `:7437`), which
returns `Result<BifReturn, Exception>`. The outer `match bif_result`
(`:7459`) already routes `Term` (done -> X0 + `resume_ip`),
`ApplyFunCall` (re-trap -> push `PendingApplyFun`, continue), and `Trap`
(`unreachable!`). **No change to the outer match is needed** -- the new
arms only add `bif_result` producers.

### Resume hook contracts (all in the owning BIF crate)

**`resume_lists_filtermap(input, next_idx, out, pending_elem,
fun_term, closure_result) -> Result<BifReturn, Exception>`**
(dreamvm-bif-lists). Scrutinise `closure_result`: `false` -> drop;
`true` -> push `pending_elem`; `{true, V}` -> push `V`; else
`Err(case_clause(closure_result))` (the exact OTP rule from
`lists_filtermap_2_inner`). Then if `next_idx >= input.len()` return
`Term(vec_to_list(out))`; else `setup_closure_entry(fun_term,
[input[next_idx]])` and return `ApplyFunCall { ListsFiltermap {
next_idx: next_idx+1, pending_elem: input[next_idx], ... } }`. On
`setup_closure_entry` -> `None` (external fun), run the rest of the loop
synchronously and return `Term` (the EtsFold fallback discipline).

**`resume_lists_zipwith` / `resume_lists_zipwith3`** (dreamvm-bif-lists).
Push `closure_result` to `out`; if `next_idx >= xs.len()` return
`Term(vec_to_list(out))`; else set up `Fun(xs[next_idx], ys[next_idx]
[, zs[next_idx]])` and re-trap with `next_idx+1`.

**`resume_lists_merge(... phase ..., closure_result)`**
(dreamvm-bif-lists). In `MergePhase::Merge`: interpret `closure_result`
as the ordering bool (true -> push `a[ai]`, `ai+=1`; false -> push
`b[bi]`, `bi+=1`; non-boolean -> `case_clause`). If both cursors still
in range, set up `Fun(a[ai], b[bi])` and re-trap. If a side is exhausted,
**drain the remaining tail with no fun calls**, then: `merge/3` -> return
`Term(vec_to_list(out))`; `umerge/3` -> switch `phase` to
`Dedup { dedup_idx: 0, result: [], sub: AwaitLe }`, prime the first
comparator (or short-circuit if `out.len() <= 1`), and re-trap. In
`MergePhase::Dedup`: drive the two-call equivalence check (`AwaitLe` ->
stash `le`, set up `Fun(elem, last)`, go `AwaitGe { le }`; `AwaitGe` ->
`is_dup = le && ge`; push `elem` to `result` unless dup; advance
`dedup_idx`; re-trap or return `Term(vec_to_list(result))`).

**`resume_lists_sort(state, fun_term, post, closure_result)`**
(dreamvm-bif-lists). Interpret `closure_result` as the ordering bool
(non-boolean -> `case_clause`); call `state.step(bool)`. On
`SortStep::NeedCompare(a, b)` set up `Fun(a, b)` and re-trap with the
mutated `state`. On `SortStep::Done(sorted)` apply `post`:
- `Plain` -> `Term(vec_to_list(sorted))`.
- `Usort { dedup }` -> if `dedup` is `None`, initialise the dedup pass
  over `sorted` and re-trap; otherwise drive the dedup state machine as
  in `MergePhase::Dedup` and return `Term` when done.
- `MapsIterator { map }` -> `Term(Term::cons(vec_to_list(sorted),
  map))` (the `[SortedKeys | Map]` improper list, matching
  `maps_iterator_2_fun_ho`, `dreamvm-bif-maps/src/higher_order.rs:469`).
  Lives in dreamvm-bif-maps? The sort driver is in lists; the wrap is
  trivial -- keep the whole sort resume in lists and let the maps
  trap-entry construct the `ListsSort` continuation with
  `post: MapsIterator { map }`. The resume hook (lists) handles the wrap.
  This means `dreamvm-bif-maps`'s `iterator/2` reuses the lists sort
  machinery; that is acceptable -- the algorithm is already duplicated
  today (`merge_sort_by_fun_maps`), and consolidating onto the lists
  driver *removes* the copy. (Net simplification.)

**`resume_maps_merge_with(result, collisions, next_idx, fun_term,
closure_result)`** (dreamvm-bif-maps). Splice `closure_result` into
`result[collisions[next_idx].0]`; if `next_idx+1 >= collisions.len()`
return `Term(make_map_sorted(result))`; else set up `Fun(k, v1, v2)`
for the next collision and re-trap.

**`resume_maps_intersect_with(shared, next_idx, result, fun_term,
closure_result)`** (dreamvm-bif-maps). Push `(shared[next_idx].0,
closure_result)` to `result`; advance; re-trap or
`Term(make_map_sorted(result))`.

Each new arm in the interp imports the resume hook (e.g.
`use dreamvm_bif_lists::resume_lists_sort;`) and threads
`self.proc_ctx.as_deref_mut()` for the `setup_closure_entry` inside the
hook (exactly as the EtsFold arm passes `ctx`, `:7444`).

---

## 5. Test plan

### 5.1 Preemption proof (the headline -- a long-input `.beam` fixture)

A fixture that proves a HO BIF over a large list **interleaves** with
another process rather than monopolising the scheduler. Model it on
`crates/dreamvm/tests/ets_foldl_receive_park.rs` (the working
park+resume pin) but for the new BIFs and for *interleaving*, not just
park-survival.

New fixture `ho_bif_preempt.erl` (compiled against `mise.toml` OTP,
committed `.beam`):

```erlang
%% A long-running lists:sort/2 must yield the scheduler so a sibling
%% process makes progress concurrently. Without trap+resume the sort
%% monopolises the slot and the sibling's marker arrives only after the
%% sort completes.
interleave_sort() ->
    Parent = self(),
    %% Sibling: bumps a shared counter via the parent's mailbox repeatedly.
    Sib = spawn(fun() -> sib_loop(Parent, 0) end),
    Big = lists:seq(1, 200000),
    %% Comparator that does real work each call (so each call costs a reduction).
    Sorted = lists:sort(fun(A, B) -> A =< B end, Big),
    Sib ! stop,
    {hd(Sorted), lists:last(Sorted), drain_markers(0)}.
```

Assertion strategy (single-scheduler, deterministic): the test does not
race on wall-clock. Instead it asserts the **observable preemption
boundary** -- with a multi-scheduler run loop (R1-R3 substrate), the
sibling's markers are present in the parent mailbox when the sort
returns (proving concurrency); and on the single-scheduler policy, a
trace/counter shows the sort process was descheduled and rescheduled at
least `ceil(comparator_calls / SLOT_BUDGET)` times. Concretely:

- Pin the **reduction yield** directly: run `interleave_sort/0` under a
  policy with a small `SLOT_BUDGET`, and assert via the scheduler's
  reschedule counter (or a `DREAMVM_TRACE` hook) that the sort process
  yielded > 1 time. Pre-fix it yields 0 times (one giant BIF call);
  post-fix it yields O(n / budget) times. This is the failing-test-first
  artefact: write it against the current code, watch it report "0
  yields", then implement.
- A second, simpler fixture `sort_receive_park/0`: a comparator that
  does `receive after 0 -> ok end` (the EtsFold-style park). Pre-fix:
  `apply_fun_interp_fault`. Post-fix: returns the sorted list. One per
  group (filtermap, zipwith, merge, umerge, sort, merge_with,
  intersect_with, iterator-fun) so every continuation variant's park
  path is exercised. These mirror
  `ets_foldl_closure_receive_after_zero_parks_and_resumes`.

### 5.2 Differential: RESULTS unchanged vs C BEAM (ADR 0008)

The migration must not change any output. Extend the HO oracle
(`crates/dreamvm/tests/ho_bif_oracle.rs`, currently 22+ entries) with
entries for all ten BIFs on inputs that exercise:
- non-trivial orderings (reverse comparator, ties for stability),
- the `{true,V}` / `true` / `false` filtermap arms,
- collision and non-collision keys for merge_with/intersect_with,
- the `[Keys|Map]` iterator-fun shape,
- empty inputs and single-element inputs (the `n<=1` short-circuits).

Each oracle entry's expected value is the OTP-29.0.1-canonical result
recorded in `sources/ho_bif_oracle.erl` (the existing convention).
Because the trap+resume path and the sync fallback compute the same
values, the oracle passing **before and after** the change is the
regression guarantee. Add the new oracle entries first (against the
current sync impl); they pass; then implement trap+resume; they still
pass -- proving result-invariance.

Also extend the xtask oracle generators (`crates/xtask/src/oracle/
lists.rs`, `maps.rs`) with the new sort/2, merge/3, filtermap/2,
zipwith/3 entries (the lists.rs file already has `lists:sort/2` smoke
entries at `:211`) so fixture regeneration stays in sync.

### 5.3 Unit tests (continuation drivers, no interpreter)

The `*_inner` helpers and the new `MergeSortState::step` /
`DedupState` drivers get unit tests with the existing `StubProcess`
pattern (`dreamvm-bif-lists/src/higher_order.rs:638`,
`dreamvm-bif-maps/src/higher_order.rs:567`). Because `StubProcess::
setup_closure_entry` returns `Ok(None)` (default trait impl), the BIF
bodies exercise the **synchronous fallback** -- so the existing
`*_inner` tests keep passing unchanged and prove the fallback path. Add
direct `MergeSortState::step` tests that feed a scripted sequence of
comparator booleans and assert the emitted `NeedCompare` pairs and final
`Done(sorted)` for a known input (the resumable sort produces the same
order as the in-place `merge_sort_by_fun`). Add `DedupState` tests for
the two-call equivalence logic.

### 5.4 Existing tests that must stay green

- `ets_foldl_receive_park.rs` (the template -- untouched).
- The lists/maps `higher_order.rs` unit suites (sync fallback path).
- The HO oracle (`ho_bif_oracle.rs`) before/after.
- `just preflight` (fmt + clippy + build + test + check-layers).

---

## 6. Sharp edges

### 6.1 Mid-iteration fun exception (the big one)

If the user fun raises on item N, the exception must surface with the
**OTP-matching class, reason, and stacktrace** -- exactly as if the fun
were called from the equivalent Erlang body. With trap+resume this is
**handled for free by the substrate** and is in fact *more* faithful
than the old sync path: the closure runs through the normal dispatch
loop, so a raise inside it propagates through the normal exception
machinery (`InterpError::Exception`), unwinds the
`APPLY_FUN_RETURN_SENTINEL` frame, and the `pending_apply_fun` entry is
discarded -- the HO BIF's continuation never resumes. The stacktrace
shows the fun's own frames (and the closure entry), matching OTP where
the fun is a genuine call frame.

Contrast the **sync** path: `apply_fun` returns `Err(exc)` and the BIF
loop `?`-propagates it, but the stacktrace is whatever `apply_fun_inner`
synthesised -- it does **not** show the comparator as a proper call
frame the way OTP does. So the migration *fixes* a latent stacktrace
divergence. Pin it: a differential test `sort_comparator_raises/0`
(`lists:sort(fun(_,_) -> error(boom) end, [2,1])`) asserting
`error:boom` with a stacktrace whose top frame is the fun, matching OTP
29.0.1. Verify the OTP stacktrace shape first (`erl -eval ... ;
erlang:get_stacktrace` style or a `try/catch` capturing `Stk`).

**Partial-result safety:** on a mid-iteration raise the partially-built
`out`/`result`/`MergeSortState` is simply dropped with the discarded
continuation -- no partial map/list escapes, matching OTP (the whole
call raises; no value is produced). Confirm the
`pending_apply_fun.pop()` + frame-unwind path discards cleanly (the
EtsFold path already does; the new variants inherit it).

### 6.2 Ordering / stability guarantees

- **merge/umerge stability:** OTP takes from L1 on `Fun(a,b)==true`
  (a `=<` b), so equal elements keep L1 first. The resume hook's "true
  -> take a" rule preserves this. Pin with a tie fixture
  (`merge_sorted_vecs_stable_takes_a_on_equal` already exists as a unit
  test at `:954`; add the differential equivalent).
- **sort/2 stability:** bottom-up merge sort with "take left on `=<`" is
  stable. `MergeSortState::step` must take from the left run when the
  comparator returns true (matching `merge_slices`, `:535`). Pin with a
  stable-sort fixture (records sharing a sort key, asserting input order
  preserved among equals) against OTP.
- **usort/2 dedup definition:** two elements are equal iff
  `Fun(A,B) && Fun(B,A)` -- the two-call `DedupSub` logic. Pin the
  cross-type case OTP exercises.

### 6.3 `maps:iterator/2` fun-order

OTP body: `iterator(M, CmpFun) when is_map(M), is_function(CmpFun, 2) ->
Keys = lists:sort(CmpFun, maps:keys(M)), [Keys | M]`
(`lib/stdlib/src/maps.erl:1070`). So the fun-order iterator is **exactly
a `lists:sort/2` on the keys** plus a cons wrap. The spec reuses the
`ListsSort` continuation with `SortPost::MapsIterator { map }`; the maps
trap-entry (`maps_iterator_2_fun_ho`,
`dreamvm-bif-maps/src/higher_order.rs:444`) extracts the keys, builds the
`ListsSort` continuation (post = `MapsIterator { map: map.clone() }`),
and emits `ApplyFunCall`. This removes the duplicated
`merge_sort_by_fun_maps` / `merge_slices_maps` copy
(`dreamvm-bif-maps/src/higher_order.rs:474`-`:544`) -- delete it.
Error semantics unchanged: non-map -> `badarg` (NOT badmap),
wrong-arity fun -> `badarg`, both checked in the trap-entry **before**
any sort step (`:455`-`:458`). Pin the `[Keys|Map]` improper-list shape
differentially (the existing unit test
`iterator_2_fun_sorts_keys_and_returns_key_list_path` at `:937` covers
the sync fallback).

### 6.4 Tail-call resume IP (`call_ext_only`)

The `op_call_ext_only` (tail) lists arm must replicate the maps tail
arm's `call_stack.pop()` resume-IP recovery
(`dreamvm-interp/src/lib.rs:11527`-`:11555`). A tail-called HO BIF that
traps must pop the caller's `ReturnFrame` to get the real `resume_ip`;
leaving the frame causes double-execution of the call site when the
closure returns. The `EtsFold` tail arm and the maps tail arm both do
this -- copy the structure exactly for the lists tail arm. (For the
non-tail `op_call_ext` arm, `resume_ip = self.process.ip + 1` as the
maps non-tail arm does at `:10498`.)

### 6.5 umerge two-call dedup ordering across a yield

The `umerge`/`usort` dedup compares `Fun(last, elem)` then
`Fun(elem, last)`. Each is a separate dispatch step that can yield
*between* the two calls. `DedupSub::AwaitGe { le }` carries the first
result across the yield so the second resume can compute
`le && ge`. Do not collapse the two calls into one -- OTP makes two
distinct comparator calls, so DREAM must too (reduction count + any
side effects in the comparator must match). Pin a comparator with an
observable side effect (sends a marker per call) and assert the marker
count equals `2 * (merged_len - 1)` worst case, matching OTP's call
count.

### 6.6 `setup_closure_entry` env-slot clobbering across iterations

`setup_closure_entry` writes args into `x_regs[0..arity]` and the
closure env into `x_regs[arity..]` (`:5217`-`:5223`). Each re-trap
re-runs `setup_closure_entry`, which re-establishes the registers for
the *next* call. The continuation owns its own `Vec`s (snapshots), so the
HO BIF's iteration state never lives in `x_regs` between iterations --
it lives in the `ApplyFunContinuation`. This is the EtsFold invariant;
the new variants inherit it. No sharp edge *if* every variant carries
all loop state in the continuation (no reliance on `x_regs` surviving
the closure body). Audit each resume hook for this.

### 6.7 Reduction accounting parity

Today the sync loops charge `charge_reductions(1)` per fun call. Keep
that per-call charge in the resume hook (the EtsFold hook charges 1 per
`setup_closure_entry`, `dreamvm-ets/src/registry.rs:2072`). The closure
body itself also consumes reductions as it dispatches -- that is new
(and correct: OTP charges the fun's body too). Net effect: post-fix
reduction counts are *higher and more OTP-faithful* than the old
under-counting sync path. This is not a divergence to fix; it is the
point. Note it so a future perf comparison does not flag it as a
regression.

---

## Implementation order (suggested chunking, one cohesive commit each)

1. **lists dispatch signature + Group A/B** (`filtermap/2`,
   `zipwith/3`, `zipwith3/4`): the linear cases. Add `ListsFiltermap`,
   `ListsZipwith`, `ListsZipwith3` variants; change lists
   `HoBifTable::dispatch` to `Result<BifReturn, Exception>`; adapt the 2
   interp call-sites; add resume hooks + sentinel arms; oracle + park
   fixtures. (Most direct EtsFold analogue.)
2. **Group C** (`merge/3`, `umerge/3`): `ListsMerge` + `MergePhase` +
   `DedupState`; resume hook; fixtures.
3. **Group D** (`sort/2`, `usort/2`): `MergeSortState` driver +
   `ListsSort` + `SortPost`; the most involved; reuse `DedupState` for
   usort.
4. **maps Group-A-keyed + iterator** (`merge_with/3`,
   `intersect_with/3`, `iterator/2`-fun): emit `ApplyFunCall` from the
   three maps bodies; `MapsMergeWith` / `MapsIntersectWith` variants;
   reuse `ListsSort` for `iterator/2` and delete `merge_sort_by_fun_maps`.
5. **Preemption headline test** (`ho_bif_preempt.erl` interleave proof)
   + HO oracle expansion + xtask generator entries.

Each chunk: implement, `just gate`, then `just preflight` before the
batch lands.
