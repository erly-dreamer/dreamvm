# dreamvm-bif-lists

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-bif-lists` implements the native `lists:*` operations DREAM needs in
addition to the ordinary Erlang code in `lists.beam`. It owns pure list BIFs,
the higher-order operations that enter native continuation machinery, and the
dispatch tables the interpreter consumes.

The crate is sans-I/O. Legacy entry shims transform `Term` values. Under the
selected term migration, bounded CPU continuations retain opaque resident root
IDs and use destination-scoped semantic and build operations. The crate does
not own a scheduler, process heap, Tokio runtime, loader, or code server.

## Responsibilities

The pure `BIF_REGISTRY` covers construction and traversal, key lookup and
mutation, sorting and merging, sequence generation, numeric reductions, and
zip/unzip operations. Each implementation uses `#[bif]` for its argument shim
and reduction-cost metadata. `dispatch.rs` collects those generated shims into
the crate's resolver table.

`HO_BIF_REGISTRY` covers the native higher-order functions:

- `sort/2` and `usort/2`;
- `merge/3` and `umerge/3`;
- `filtermap/2`;
- `zipwith/3` and `zipwith3/4`.

These functions lay out a BEAM closure call through `BifProcess` and return an
`ApplyFunCall` continuation. The matching `resume_lists_*` entry resumes the
operation after the callback returns. Large sorts and merges keep their state
in explicit continuation values, so callback execution can park on a receive
or yield to another process without restarting the list operation.

Higher-order functions such as `map/2`, `foldl/3`, `filter/2`, and
`partition/2` remain ordinary functions in `lists.beam`. They call closures
through the interpreter's normal bytecode path and do not need another native
implementation here.

## Semantics

Behavior must match the `lists` module from the OTP version pinned in
`mise.toml`. In particular:

- Search and key operations use the equality relation chosen by OTP for that
  function. Key lookup uses numeric-equivalent `==`; `member/2`, `delete/2`,
  and subtraction use exact `=:=` matching.
- Stable sort and merge operations retain the input representative when an
  integer and float compare equal under OTP ordering. Unique variants remove
  duplicates under the same comparison used by OTP.
- Pure-Erlang clause failures retain their observable exception shape. For
  example, invalid `zip`, `unzip`, `seq/2`, and `delete/2` traversals raise
  `function_clause`, while `keysort/2` can raise `case_clause(Value)` for an
  invalid list shape.
- `delete/2` returns immediately on a matching head. The returned tail may be
  improper, just as it is on OTP; an improper tail encountered before a match
  raises `function_clause`.
- A higher-order ordering callback must return a boolean. Invalid ordering or
  `filtermap` callback results raise `case_clause(Value)`, and invalid fun or
  list arguments raise `function_clause`.
- `zipwith/3` and `zipwith3/4` do not validate the fun up front. OTP's first
  clause matches on the lists alone and then *calls* the fun, so a non-fun
  raises `{badfun, F}` and a wrong-arity fun raises `{badarity, {F, Args}}`.
  `function_clause` is reached only when the lists run out: together with a
  fun of the wrong arity (the terminating clause's `is_function(F, N)` guard),
  or at different times. The length comparison therefore happens *after* the
  common prefix has been walked, not before.
- `is_integer(N)` is true for bignums, so a positive bignum key position enters
  the `key*` clauses rather than failing their head guard: the inner
  `element(N, H) == Key` guard then fails for every element and the observable
  result is "no tuple matches". `keysort/2` follows the same split: 0/1
  elements return verbatim, two or more reach `element/2` and raise `badarg`.
- `concat/1` converts a bignum element through `integer_to_list/1` like any
  other integer, because its `thing_to_list/1` clause guards on `is_integer(X)`
  rather than on the term's representation.
- `concat/1` preserves OTP's clause boundary: a non-list outer argument or an
  unsupported element type raises `function_clause`, while an improper list
  element reaches the append boundary and raises `badarg`.
- `flatten/2` accepts OTP 29's shallow list shape for its tail (`[]` or any
  cons), preserving an improper tail exactly; a bare non-list tail still fails
  the guard with `function_clause`.
- `min/1` and `max/1` use arithmetic comparison. Numerically equal integer and
  float values do not replace the accumulator, so the first representative is
  returned (`[1, 1.0]` yields `1`, while `[1.0, 1]` yields `1.0`).
- `seq/2,3` bound a sequence by element *count*, never by endpoint magnitude:
  OTP's arithmetic is arbitrary precision, so `seq(1 bsl 70, (1 bsl 70) + 2)`
  is an ordinary three-element list of bignums. A count DREAM cannot build, and
  a non-negative bignum `duplicate/2` count, raise `system_limit`: the BEAM
  error for "cannot allocate", not `badarg`, which would misreport a guard
  failure.

Do not infer these distinctions from Rust equality or from a nearby BIF. Check
the pinned OTP source and add a differential whenever a new edge is found.

## Public surface

The crate exports `BifTable`, `HoBifTable`, their registry metadata, and the
higher-order start/resume functions used by interpreter dispatch. Application
code should reach `lists` through BEAM code; these Rust exports are runtime
integration seams rather than an application SDK.

`dreamvm-interp` depends on this crate and performs the scheduler-side
continuation dispatch. This crate must not depend back on the interpreter.

### Selected yielding boundary

The selected `member`, key-search, reverse, sequence, suffix, and subtraction
MFAs register through the canonical `NativeCall` and `BifArgs` stateless
inventory. Their admission returns `NativeOutcome::YieldingBifStart`. Key and
sequence admission projects only the scalar integer arguments needed to seed
the continuation. `reverse/1` inspects at most its first two spine cells to
preserve the stdlib clause boundary before it starts the shared reverse walk.
Each start value owns only scalar or host state and a `YieldingBifSeed`. The
seed declares the exact argument or nil roots it needs, then binds the
interpreter-minted `YieldingRootId` values. It never receives a raw execution
word, heap owner, or root slice.

The interpreter owns the process-resident generational slab behind those IDs.
Only occupied slab slots enter `RootInventory`; a yielded continuation retains
its IDs while the interpreter retains the words. Completion, exception, or
abandonment releases the corresponding slab roots. The continuation itself
therefore has no `Term` root visitor or mutable execution-word census under the
selected feature. The legacy configuration keeps its existing `Term` fields
and visitor until the atomic term cutover removes that configuration.

One bounded slice receives a `YieldingResumeContext`. Its purpose-bound
operations project and advance list cells, inspect tuple arity, retain tuple
elements, compare roots with exact or numeric-equivalent equality, hash roots,
retain or release temporary roots, return an existing root, or raise `badarg`.
The context never reveals the resident word behind an ID.

Construction uses `YieldingResumeContext::replace_root` or `return_term`.
Those methods build one `PreparedTermBuildPlan` with the exact local-root
cohort, then ask the interpreter-owned destination to install it atomically
under the complete process root inventory. Cons cells, result tuples, atoms,
and canonical bignums are therefore created only by the destination
`TermBuilder`. A build or install rejection publishes neither a replacement
root nor a final BIF result.

## Verification

The verification layers answer different questions:

- `tests/oracles/lists_oracle.toml` and `tests/oracle.rs` compare every pure BIF
  with values and exceptions generated from pinned OTP.
- `tests/error_class.rs`, `edge_cases.rs`, and `cross_type_numeric.rs` pin
  clause failures, improper-list behavior, mixed numeric equality, and stable
  representative ordering.
- `dreamvm-test-harness/tests/lists_ho_oracle.rs` discovers and replays every
  `ho_only` row from the lists oracle through exact committed closures and the
  scheduled VM, comparing the complete OTP-authored return or exception.
- `dreamvm/tests/ho_bif_oracle.rs` provides broader higher-order behavior and
  stress coverage through real loaded closures in the VM.
- `dreamvm/tests/ho_bif_preempt.rs` proves long operations yield and callbacks
  can park and resume without losing continuation state.
- `dreamvm-bif-lists/tests/member_continuation.rs` pins the exact
  16-cells-per-reduction slice bound, while
  `dreamvm/tests/bif_reduction_cost.rs` proves the resumed BIF preserves
  fairness, tail return, and a late `badarg` through real bytecode.
- `dreamvm-bif-lists/tests/keyfind_continuation.rs` pins OTP's 40,000-cell
  `keyfind/3` activation bound; the real-bytecode reduction-cost suite covers
  scheduled resumption, a late match, and an improper-tail error.
- `dreamvm-bif-lists/tests/keymember_continuation.rs` pins the same shared OTP
  key-scan bound for `keymember/3`; real bytecode covers scheduled resumption,
  a first match before an improper suffix, and a miss reaching late `badarg`.
- `dreamvm-bif-lists/tests/keysearch_continuation.rs` pins that shared bound for
  `keysearch/3`; real bytecode covers scheduled resumption, its wrapped first
  match before an improper suffix, and a miss reaching late `badarg`.
- `dreamvm-bif-lists/tests/reverse_continuation.rs` pins the 160,000-cell
  `reverse/2` bound and the `reverse/1` clause handoff; the real-bytecode suite
  covers scheduled resumption, tail return, and a late `badarg`.
- `dreamvm-bif-lists/tests/sequence_continuation.rs` pins `seq/2,3` to 4,000
  stdlib loop calls per activation, including the two-, one-, and zero-element
  terminal clauses; real bytecode covers resumption and exact result edges.
- `dreamvm-bif-lists/tests/suffix_continuation.rs` pins the 64,000-cell
  activation boundary, legacy retained-root shape, value result, and late
  improper-list error; real bytecode covers sibling progress, tail return, and
  catch re-entry.
- `dreamvm-bif-lists/tests/subtract_continuation.rs` pins OTP's 128,000-element
  length-stage boundary and checks every legacy retained term is exposed as a
  root; the real-bytecode suite covers multi-stage fairness, tail return, and a
  late improper-RHS `badarg`.
- `dreamvm-bif-lists/tests/yielding_resident_source_guard.rs` pins the selected
  boundary: selected yielding MFAs have canonical stateless admissions, their
  legacy Term-shaped rows are feature-excluded, continuations retain only
  `YieldingRootId` roles, and they call the named `YieldingResumeContext`
  operations. The interpreter owns ID minting, slab access, and root
  enumeration.
- The selected library registration tests enumerate the exact yielding MFA
  inventory and invoke the root-only admissions with a term facade that
  rejects every projection. This proves those entries reach
  `YieldingBifStart` without opening a resident term read.
- Selected direct tests disable the test harness's VM-driving default features,
  so the oracle parser and selected source guards run without unifying the
  `unsafe-arena` and `term-heap-kernel-migration` authorities. Legacy direct
  `Term` continuation and differential tests remain enabled in the full
  default crate suite.
- `cargo xtask gen-lists-oracle` regenerates the pure-BIF oracle after an OTP
  bump. Higher-order rows in that file are executed by the test-harness replay
  because adding the interpreter as this crate's dev dependency would create a
  cycle.

Run the crate tests for local work. Changes to OTP-visible behavior also need
the relevant full-VM differential before the integrated candidate is accepted.
Follow the [working loop](../process/loop.md) for broader validation cadence.

## Performance

Linear operations charge work in proportion to the list spine they inspect;
sorting operations use the sort cost contract. Higher-order functions retain
explicit progress across callback continuations rather than completing a large
input in one scheduler turn. Under the selected migration, every retained
value described below is an opaque `YieldingRootId`; the interpreter slab owns
the resident execution word and reports it to the root inventory. `member/2`
retains its element and unvisited tail, scanning at most 64,000 cells per turn
under OTP's 16-cells-per-reduction rule. An individual exact term comparison
remains indivisible, as it is inside OTP's bounded loop.
`keyfind/3`, `keysearch/3`, and `keymember/3` retain their key and unvisited
tail and examine at most 40,000 list cells per activation, matching their
shared OTP `10 * CONTEXT_REDS` loop. Completed partial slices keep OTP's
fixed-cost behavior; exhausting a slice charges the full 4,000 reductions. One
structural key comparison remains indivisible.
`reverse/1,2` retain the remaining input and accumulated output as two resident
root IDs and build at most 160,000 result cells per activation, following OTP's
40-cells-per-reduction allocation path. `reverse/1` preserves the stdlib's
empty, singleton, and two-cell clause semantics before entering that state.
`seq/2,3` compute and validate their bounds before allocation, then build from
the final value toward the first while retaining only the partial-list root
ID. Each activation builds at most 16,000 cells, matching the pinned stdlib
loop's four list elements per recursive call. Two-, one-, and zero-element
terminal clauses retain their separate reduction calls. Bounds are computed in
arbitrary precision; a sequence whose walk stays inside `i64` uses the scalar
continuation, and only one that genuinely leaves that range pays for
bignum-valued state.
`suffix/2` consumes each owned input spine into a reversed process-owned list,
then compares the reversed suffix as a prefix. This replaces both host vectors
and their cloned element graphs with moved terms and bounded cons allocation.
The original list is validated before the suffix, matching stdlib evaluation
order. All four cursor and accumulator values remain explicit resident root
IDs, and one activation handles at most 64,000 cells under the length walk's
16-cells-per-reduction budget.
`subtract/2` validates both spines and retains its RHS values, kept LHS prefix,
and stage cursors as opaque resident root IDs. Its length, removal-set, and
result sweep stages use OTP's 32-elements, 16-insertions, and
8-checks-per-reduction bounds; final cons construction is separately bounded
at 40 cells per reduction. Structural term hashing and collision-bucket exact
comparisons
remain indivisible.

`benches/lists_search.rs` measures search, delete, subtraction, and key
mutation through `BifTable::dispatch` for representative list sizes. No-op
paths for `delete/2`, `keydelete/3`, and `keyreplace/4` retain the original list
when validation succeeds. `subtract/2` retains the left list for an empty right
side and shares the unvisited suffix once every requested removal is satisfied.
Its indexed multiset avoids the eager path's repeated `Vec::remove` shifts.

`min/1` and `max/1` borrow the spine and hold a borrow of the running
extremum, cloning once on the way out, rather than materialising the input.

`append/1` holds its unvisited spine in explicit frames. `H ++ append(T)` is
body-recursive, and OTP grows that stack on the process heap where only memory
bounds it; mirroring the recursion on the host stack would cap the argument at
the scheduler thread's stack size and abort the OS process past it, which is
not a failure a BEAM program can catch.

## Dependencies

- `dreamvm-term` supplies legacy `Term` operations and the selected prepared
  destination-build vocabulary.
- `dreamvm-error` supplies BIF outcomes, opaque yielding roots,
  `YieldingResumeContext`, continuations, and exceptions.
- `dreamvm-bif-traits` supplies `BifProcess`; it is also referenced by code
  generated from `#[bif]`.
- `dreamvm-bif-macro` generates BIF shims and metadata.
- `erly-symbols` supplies canonical atom identity.

The remaining dependencies support registry collection, numeric operations,
tests, and benchmarks. Adding an interpreter, scheduler, I/O, or async runtime
dependency would violate the crate boundary.
