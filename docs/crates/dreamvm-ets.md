# dreamvm-ets

Status: ready
Milestone: v0.4
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's implementation of ETS: an in-memory database of `Term`-keyed tables
scoped to the VM node. Provides the four OTP logical table types (`set`,
`ordered_set`, `bag`, `duplicate_bag`) backed by a `HashMap` for set/bag
variants and a `BTreeMap` for `ordered_set`. Each table carries a table-level
`RwLock`. Also implements the match-spec compiler and evaluator, the
heir/give_away protocol, and owner-exit signaling.

The match-spec engine is **shared with tracing** (observability O1),
mirroring OTP's single `db_prog_match` serving both ETS `select` and
`erlang:trace_pattern/3,4`. `compile_match_spec` / `MatchSpec::run` is the
ETS (table) dialect; `compile_trace_match_spec` / `MatchSpec::run_trace`
(returning a `TraceMatchResult` + `TraceActions`) is the trace dialect.
The trace dialect adds the body special forms (`{message, X}`,
`{return_trace}`, `{exception_trace}`, `{silent, Bool}`,
`{enable_trace, [P,] Flag}` / `{disable_trace, [P,] Flag}` (O1g; the engine
records each as a `TraceFlagAction` operand pair in `TraceActions::flag_ops`,
the interpreter resolves the flag atom + applies it to the target PCB), and
-- O4e -- `{caller}` / `{process_dump}`) behind a thread-local dialect flag (OTP's
`DCOMP_TRACE` gate), and the engine gained list (cons) match-head patterns +
an empty-body `[]` form (the `dbg:tp(M,F,A,[])` default, pam_result = `true`)
that ETS heads never exercised. The interpreter (L7, sees both ETS and the L6
trace registry) drives `run_trace` at the traced call site; see
`docs/crates/dreamvm-interp.md`.

**O4e -- `{caller}` / `{process_dump}` (self-context value forms).** Both are
VALUE-producing trace-dialect forms (like `{self}`): they push a term that
becomes the body result. Their values cannot be computed in `dreamvm-ets`
(the caller MFA and the live backtrace live in the interpreter's call stack,
across the layer boundary), so the interpreter pre-resolves them and threads
them through `MatchEnv::with_trace_context` -- the trace analogue of the
`caller_pid` the env already threads for `{self}`/`{node}`. `Expr::Caller`
reads `env.caller_mfa()`; `Expr::ProcessDump` reads `env.process_dump()`.
Both are trace-dialect ONLY (the table dialect rejects them at compile, OTP's
`DCOMP_ALLOW_TRACE_OPS` gate). OTP: `matchCaller` / `matchProcessDump`
(`erl_db_util.c:2879`/`:2756`).

### Design background

OTP's ETS implementation lives in `erts/emulator/beam/erl_db*.c`. Key behavioral
contracts: table ownership is per-process; on owner exit the table is either
deleted or transferred to the heir (if any). Public tables are visible to all
processes; protected tables allow reads from any process but writes only from the
owner; private tables restrict all access to the owner. Read/write access is
guarded by a per-table `RwLock`. The match-spec compiler (`ets:match_spec_compile`)
converts a pattern language expression into an internal form that `ets:select/2`
evaluates without allocating a new closure per row.

At v0.3 DREAM targets the BIF subset required for gen_server state storage and
Phoenix.PubSub's internal tables. Full Mnesia support (which wraps ETS heavily)
is deferred.

### Off-heap copy-in / copy-out invariant (all reads, not just `lookup`)

An ETS table is **off-heap** w.r.t. any process's collectable arena (C4 design
section 3.3). It must never hand a process a term that shares heap cells with the
table's storage, and must never store a term that points into a process's
collectable arena -- OTP's `erts_db_alloc` + `copy_struct` on the way in and out
(`erl_db.c`). DREAM mirrors this with `Term::copy_into`:

- **Insert copies IN**: `Table::insert_one` does `copy_into(Arena::off_heap())`
  before storing (`erl_db.c::ets_insert_2` -> `copy_struct`).
- **Every object-returning read copies OUT** into the reader's arena
  (`copy_into(Arena::current())`): `Table::lookup`, `tab2list` (the spine for
  `select`/`match`/`match_object`/`foldl`/`foldr`/`select_count`/`select_replace`),
  `objects_at_virtual_slot` (`ets:slot/2`), and the `*_lookup` family (via
  `lookup`). OTP's `db_match_traverse` copies each matched object out the same
  way (`erl_db.c`).

The invariant is **all reads, not just `lookup`**. Under the `unsafe-arena`
copying-collector flip a plain `Term::clone` is a WORD copy that SHARES the
table's off-heap cells (cons word verbatim, tuple `Arc` strong-count bumped)
into the reader; the reader's GC would then relocate or reclaim those cells out
from under the table, and a later in-place table mutation (`ets:update_element`)
would be observed through the shared reference. The historical defect: `lookup`
copied out but `select`/`tab2list`/`slot`/`foldr` plain-cloned, so a named
protected table could expose table-owned cells through one read path while a
key lookup copied them out correctly. A later live `global:registered_names/0`
convergence residual was reclassified as process monitor pid identity, not ETS
table visibility.
Tests `named_protected_table_lookup_select_tab2list_match_all_see_the_row` and
`ets_reads_are_independent_copies_not_shares_of_table_storage` pin the invariant.
Under flip-OFF `copy_into == clone`, so the discipline is byte-identical there.

## Scope

- Four table types: `set`, `ordered_set`, `bag`, `duplicate_bag`.
- Backends: `HashMap<Term, Vec<Term>>` for set/bag/duplicate_bag; `BTreeMap`
  for `ordered_set`. The set/bag `HashMap` uses a fixed-seed hasher
  (`table::DetHasher`, `BuildHasherDefault<DefaultHasher>`) rather than the
  std `RandomState`. OTP's `set`/`bag` traversal order is documented as
  unspecified, so DREAM does not reproduce C BEAM's exact `erl_db_hash.c`
  bucket order, but C BEAM's order is *deterministic* for a given insertion
  sequence -- a re-run backup or an `mnesia:restore` table list must not
  shuffle per VM start. `RandomState` seeds from the OS per process, which
  broke that determinism; the fixed seed restores it. (Cross-VM-portable
  tests still sort set results.)
- Table-level `RwLock` for concurrent read access.
- Core BIFs shipped (51 registry entries: 49 regular `ets:*/N` MFAs in
  `ETS_BIF_REGISTRY` + 2 higher-order MFAs, `foldl/3` / `foldr/3`, in
  `ETS_HO_BIF_REGISTRY`):
  - `ets:new/2` -- table creation with full option parsing
    (`parse_table_options` is a public export for BIF dispatch callers).
    For an anonymous table the return is a **reference** tid (N5; OTP 27+,
    `is_reference(ets:new(t, []))` is `true`), minted at creation and indexed
    both ways (`tid -> TableId`, `TableId -> tid`) so every `ets:*` BIF resolves
    it. With `named_table` the return is the atom name (unchanged), and the
    underlying reference tid is reachable via `ets:whereis/1`. The integer-tid
    form (`TableId::to_term`) is still *accepted* by `resolve` as an internal
    round-trip shim for in-VM controllers that hold a `TableId` directly (e.g.
    the AC / logger tables in `dreamvm-sched`); it is never the value handed to
    user BEAM code. OTP: `erl_db.c::make_tid`.
  - `ets:insert/2` -- single tuple or list of tuples; returns `true`.
  - `ets:insert_new/2` -- insert only if no key already exists *in the
    table*; returns `true` on success, `false` if any key is already
    present. Batch-internal duplicate keys are NOT rejected: OTP's
    `ets_insert_new_2_list_has_member` checks each key against the table
    only, never against the rest of the batch, so a batch with repeated
    keys returns `true` and inserts them with the table's own collision
    rule (set/ordered_set last-wins). OTP: `erl_db.c::ets_insert_new_2`.
  - `ets:all/0` -- list every visible table: the atom name for named
    tables, the reference tid otherwise (N5). OTP: `erl_db.c::ets_all_0`.
  - `ets:whereis/1` -- resolve a named table to its reference tid (N5; usable
    for every `ets:*` op), or `undefined`. OTP: `ets.erl::whereis/1`.
  - `ets:lookup/2` -- returns BEAM list of matching objects.
  - `ets:lookup_element/3` -- 1-based element extraction.
  - `ets:lookup_element/4` -- 1-based element extraction with default on
    missing key (OTP 26+); `EtsRegistry::lookup_element_default`.
  - `ets:member/2` -- key membership test.
  - `ets:delete/1` -- destroy table.
  - `ets:delete/2` -- delete all objects by key.
  - `ets:delete_object/2` -- delete specific object.
  - `ets:first/1`, `ets:next/2`, `ets:last/1`, `ets:prev/2` -- iteration.
  - `ets:first_lookup/1`, `ets:last_lookup/1`, `ets:next_lookup/2`,
    `ets:prev_lookup/2` -- OTP-25 combined iterate+lookup: return
    `{Key, [Object]}` (the object list is ALWAYS a proper list -- one
    element for set/ordered_set, every object for bag/duplicate_bag) for
    the reached key, or `'$end_of_table'`. They reuse the same navigation
    (`Table::first`/`next`/`last`/`prev`) + `Table::lookup` machinery as the
    plain iterators (no parallel cursor); `next_lookup`/`prev_lookup` look up
    the RETURNED key, and OTP returns the successor/predecessor of a missing
    key for ordered tables. `EtsRegistry::{first,last,next,prev}_lookup` via
    the `key_lookup_pair` helper. OTP: `ets.erl::first_lookup/1` (line 471),
    `last_lookup/1` (851), `next_lookup/2` (1472), `prev_lookup/2` (1523).
  - `ets:delete_all_objects/1` -- clear every object but KEEP the table
    (vs `delete/1` which destroys it); returns `true`. The table identity,
    options, ownership, and name index survive, so `ets:info(T, size)`
    becomes `0` and a subsequent insert succeeds. `Table::clear` empties the
    backing store under the write lock; requires write access.
    OTP: `ets.erl::delete_all_objects/1` (line 387) routes through the
    `ets:internal_delete_all/2` BIF (`erl_db.c::ets_internal_delete_all_2`);
    DREAM exposes the public arity directly.
  - `ets:tab2list/1` -- all objects as BEAM list.
  - `ets:info/1`, `ets:info/2` -- table introspection.
  - `ets:select/2` -- match-spec query (compiler + interpreter wired).
  - `ets:select/3` -- batched match-spec query with a result `Limit`; returns
    `{Results, Continuation}` or `'$end_of_table'`. `EtsRegistry::select3`.
  - `ets:select/1` -- resume a batched traversal from a continuation.
    `EtsRegistry::select_continue`. The atom `'$end_of_table'` is itself a
    valid terminal continuation (`ets:select('$end_of_table')` returns
    `'$end_of_table'`, probed on OTP 29.0.1), which matters now that a short
    last page embeds `'$end_of_table'` directly in the continuation slot (see
    the `batch_results` last-page note below).
  - `ets:select_replace/2` -- atomically match each object and REPLACE it with
    the match-spec body's result; returns the integer count replaced. The
    replacement MUST keep the key unchanged or the call raises `badarg`; the
    check is STATIC (per clause, before any row is touched), so a key-changing
    spec is `badarg` even on an empty table -- a direct port of OTP's
    `db_match_keeps_key` (`erl_db_util.c:1422`) via `spec_keeps_key` /
    `clause_keeps_key` / `match_eq_body` in `registry.rs`. The replacement need
    NOT keep arity or shape, only the key (`{1,a,b}` -> `{1,a}` is legal);
    `'$_'` (whole object), `{{...}}` / `{const,{...}}` tuple construction with a
    matching key element, and `{element, KeyPos, '$_'}` all keep the key. The
    key is compared EXACTLY (`1.0` where the head bound `1` is `badarg`).
    `bag` tables raise `badarg` (`cause => table_type`); `set`, `ordered_set`,
    and `duplicate_bag` are supported. Atomic + isolated under the table write
    lock. `EtsRegistry::select_replace` + `Table::select_replace`. OTP:
    `erl_db.c::ets_select_replace_2` (line 4185); per-backend
    `db_select_replace_hash` / `db_select_replace_tree` with
    `db_match_keeps_key` as the `on_match_validation` hook.
  - `ets:select_delete/2` -- match-spec delete; returns the integer count of
    objects deleted. The match-spec body must evaluate to the atom `true` for
    the object to be deleted (OTP rule, `erl_db_hash.c::select_delete_on_match_res`
    line 2622: `if (match_res != am_true) return 0;`). `EtsRegistry::select_delete`.
  - `ets:select_count/2` -- count objects whose match-spec body evaluates to
    `true`; same body-must-be-true rule as `select_delete`.
    `EtsRegistry::select_count`. OTP: `erl_db.c::ets_select_count_2`.
  - `ets:match_delete/2` -- delete all objects matching a pattern; returns
    `true`. Equivalent to `select_delete(Tab, [{Pattern, [], [true]}])`.
    `EtsRegistry::match_delete`.
  - `ets:match/2` -- pattern match returning binding lists.
  - `ets:match/3` -- paginated pattern match: returns `{[BindingList],
    Continuation}` (a page of at most `Limit` binding lists) or
    `'$end_of_table'`. `match/3` is `select/3` with the `'$$'` result body
    (`EtsRegistry::match3` lifts the pattern into a `[{Pattern,[],'$$'}]` spec
    and reuses the `select3` batching machinery). OTP:
    `ets.erl::match/3` (line 1397) delegates to `ets:select/3`.
  - `ets:match/1` -- resume a paginated `match/3` traversal from a
    continuation (`EtsRegistry::match_continue`, shares the `select/1`
    decoder). OTP: `ets.erl::match/1` (line 1389) delegates to `ets:select/1`.
  - `ets:match_object/2` -- pattern match returning full objects.
  - `ets:match_object/3` -- paginated `match_object`: returns `{[Object],
    Continuation}` or `'$end_of_table'`; `select/3` with the `'$_'` body
    (`EtsRegistry::match_object3`). OTP: `ets.erl::match_object/3` (line 1448).
  - `ets:match_object/1` -- resume a paginated `match_object/3` traversal
    (`EtsRegistry::match_object_continue`). OTP: `ets.erl::match_object/1`
    (line 1440).
  - `ets:give_away/3` -- ownership transfer; returns ETS-TRANSFER message.
  - `ets:update_element/3` -- atomic in-place update of one or more tuple
    fields; `{Pos, Value}` or `[{Pos, Value}]` form. Set/ordered_set only.
  - `ets:update_element/4` -- same as `/3` with a default object inserted
    when the key is absent (the default tuple's key element is overridden by
    the lookup key, exactly as `update_counter/4`), then the update applies and
    returns `true`. Both `/3` and `/4` are pure NIFs in OTP
    (`erl_db.c::ets_update_element_{3,4}`); there is no `ets.beam` fallback.
  - `ets:update_counter/3` -- atomic counter increment/decrement; plain
    integer, `{Pos, Incr}`, `{Pos, Incr, Threshold, WarpTo}`, or list form.
    Incr, stored counter fields, threshold, and warp-to values all accept
    arbitrary-precision integers (`Repr::Int` or `Repr::BigInt`); arithmetic
    uses `checked_add` with `NumBigInt` promotion on overflow, matching OTP's
    `db_add_counter` (erl_db_util.c lines 3206-3251).
  - `ets:update_counter/4` -- same as `/3` with a default object inserted
    when the key is absent.
  - `ets:foldl/3` -- left fold over table via `BifProcess::apply_fun`.
  - `ets:foldr/3` -- right fold over table via `BifProcess::apply_fun`.
  - `ets:rename/2` -- rename a named table; removes the old name from the
    registry index, inserts the new name; returns the new atom. Non-atom new
    name -> badarg. OTP: `erl_db.c::ets_rename_2`.
  - `ets:take/2` -- atomic remove + return for a key; equivalent to
    `lookup/2` + `delete/2` in one step. Empty list on missing key.
    OTP: `erl_db.c::ets_take_2` (OTP 18.0+).
  - `ets:safe_fixtable/2` -- traversal is fixation-FREE in DREAM (the
    `select`/`match`/`foldl` family snapshots up front), so fixing never changes
    how a traversal runs. The *logical* fixation state is still tracked per
    table (a `(Pid, Count)` list plus first-fix mono/now timestamps; see
    `table.rs::Fixation`) so `ets:info/2`'s `fixed`, `safe_fixed`, and
    `safe_fixed_monotonic_time` keys match OTP's observable contract -- real
    code reads `safe_fixed` and pattern-matches its `{Time, [{Pid,Cnt}]}` tuple,
    which would crash on a bare `false` while fixed. A process's fixes are
    cleared on its exit (`handle_owner_exit`). OTP:
    `erl_db.c::ets_safe_fixtable_2`.
  - `ets:setopts/2` -- mutate table options post-creation. OTP accepts ONLY
    `{heir, none}`, `{heir, Pid}`, `{heir, Pid, Data}`, and
    `{protection, public|protected|private}`; the concurrency options
    (`read_concurrency`, `write_concurrency`, `decentralized_counters`) are
    creation-only and raise `badarg` here, as does any other key. Owner-only.
    OTP: `erl_db.c::ets_setopts_2` (the option switch has only `am_heir` and
    `am_protection` arms; everything else hits `default: goto badarg`).
  - `ets:match_spec_compile/1` -- compile a match-spec into an opaque
    **reference** handle (N5; `is_reference/1` is `true`, matching OTP's magic
    ref). Validates by compiling, mints a node-local reference, and stores
    `ref -> SourceSpec` in the registry's `compiled_ms` side table for
    re-compilation by `match_spec_run/2`. The handle is opaque and not
    term-inspectable -- a user cannot forge or destructure it, exactly OTP's
    contract. OTP: `ets.erl::match_spec_compile/1` +
    `erl_db.c::ets_match_spec_compile_1` (a magic-binary ref).
  - `ets:is_compiled_ms/1` -- `true` iff the term is a reference present in the
    registry's `compiled_ms` side table (a genuine `match_spec_compile/1`
    result), `false` for everything else -- in particular a *raw* (uncompiled)
    match-spec list, an arbitrary term, or a fabricated reference is `false`.
    OTP's `erl_db.c::ets_is_compiled_ms_1` tests for an internal magic ref
    backed by a compiled match-prog binary (`erts_db_get_match_prog_binary`);
    a user cannot forge a magic ref, so the embedded program is always valid by
    construction. DREAM mirrors this exactly: only references the registry
    minted are recognised, so a forged reference returns `false`. N5 (ADR 0013
    section 3) closed the prior structurally-inspectable `{'$dream_ms', Spec}`
    wrapper. OTP: `ets.erl::is_compiled_ms/1` + `erl_db.c::ets_is_compiled_ms_1`.
    The compiled-MS reference also surfaces through `dets`: a chunked
    `dets:select/3` / `dets:match/3` continuation embeds the compiled match-spec,
    so both OTP and DREAM now carry `{match_spec, #Ref<>}`. Closing N5 closed the
    dets-continuation cosmetic gap with it.
  - `ets:match_spec_run/2` -- apply a compiled match-spec to each element of a
    list; returns the results of matching elements. Decodes the compiled form
    and recompiles for each call. OTP: `ets.erl::match_spec_run/2` +
    `match_spec_run_r/3` BIF.
  - `ets:repair_continuation/2` -- restore a select continuation after
    serialisation. DREAM continuations are pure term tuples (no embedded
    MSRef), so they survive serialisation intact; this BIF validates inputs
    and returns the continuation unchanged. OTP: `ets.erl::repair_continuation/2`.
  - `ets:tab2file/2,3` -- dump a table to a file in the **OTP-faithful
    `disk_log` halt-log `.ets` format** via the erly-owned `erly-ets-snapshot`
    writer (over `erly-disk-log`). Byte-faithful to C BEAM's `ets:tab2file`
    output at the object-item level (proven by a byte-differential against the
    committed OTP fixture); the exact inverse of `file2tab/1`. `tab2file/3`
    honours `{extended_info, [object_count | md5sum]}` (emits the
    `['$end_of_table', [{count,N},{md5,Digest}]]` trailer; md5 covers
    `term_to_binary(Header) ++ term_to_binary(Obj_i)` per `ets.erl:2911-2960`)
    and the `sync` option (a no-op: DREAM's whole-file write is already
    durable). The old DREAM-native ETF format (magic `0x44455453`) is retired
    -- the format asymmetry where `tab2file` wrote a file `file2tab` could not
    read is fixed. Note: DREAM does not retain an unnamed table's `new/2` name,
    so an unnamed dump's header `name` is `undefined` (matching
    `ets:info(T, name)`); the header *field ordering* uses the erly writer's
    canonical order rather than OTP's full `ets:info/1` proplist order, which
    `file2tab` reads order-independently (an additive, documented divergence,
    not a behavioural one). OTP: `ets.erl::tab2file/2,3` (disk_log-based).
  - `ets:file2tab/1` -- restore a table written by OTP's `tab2file/2,3` or
    DREAM's own. **OTP-FAITHFUL**: uses `erly-ets-snapshot` (over
    `erly-disk-log`) to parse the real `disk_log` halt-log `.ets` format.
    Rebuilds the full option set (type, protection, named_table, keypos,
    concurrency flags) from the header. The DREAM-native reader is retired.
    OTP: `ets.erl::file2tab/1,2`.
- Match-spec compiler and evaluator for the `ets:select*`/`match*` family
  (wired; not a stub). Supported guard set: `==`, `/=`, `=:=`, `=/=`, `<`,
  `>`, `=<`, `>=`, `is_integer`, `is_atom`, `is_float`, `is_list`, `is_tuple`,
  `is_binary`, `is_pid`, `is_number`, `is_reference`, `is_port`,
  `is_function` (arity-1 and arity-2 `{is_function, E, N}`), `is_record`
  (the 4-element `{is_record, E, Tag, Size}` form only -- guard_tab[]
  carries just the arity-3 entry, so the 3-element form is badarg even
  though `erlang:is_record/2` exists as a call; evaluation delegates to
  `dreamvm_bif_erlang::bif_is_record_3`, the single home of the
  tuple-record predicate), `is_map`,
  `is_map_key`, `is_boolean`, `not` (strict boolean, operand is an
  expression), `and`/`or` (variadic 1+, NO short-circuit: ALL operands
  evaluated, any non-boolean fails the guard -- `matchAnd`/`matchOr`,
  `erl_db_util.c:2679-2714`), `andalso`/`orelse` (variadic short-circuit;
  non-last operands must be exactly boolean, the LAST operand's value
  passes through raw -- `matchAndAlso`/`matchOrElse`, lines 2715-2742),
  `xor` (strict boolean, exactly 2 operands). Guard-list elements are
  EXPRESSIONS evaluated under `matchTrue` (lines 2675-2678): the row
  passes only on exactly the atom `true` (no truthiness coercion;
  `[{'+',1,1}]` selects nothing). Arithmetic guard expressions: `+`, `-`,
  `*`, `/`, `div`, `rem`, unary `+/-`, `band`, `bor`, `bxor`, `bnot`,
  `bsl`, `bsr`. BIF guard calls: `abs`, `float`, `round`, `trunc`, `ceil`,
  `floor`, `hd`, `tl`, `length`, `size`, `tuple_size`, `byte_size`,
  `bit_size`, `map_size`, `element/2`. `eval_expr` returns `Option<Term>`
  (None = guard-fail) mirroring OTP's matchCatch semantics. `eval_guard`
  returns `Option<bool>` (None = guard-fail) propagating from sub-expressions.
  Equality is split per OTP: `==`/`/=` are ARITHMETIC (number-coercing,
  `1 == 1.0` is true) via `Term::cmp_equiv_eq` (OTP `CMP_EQ`,
  `erl_db_util.h:47`); `=:=`/`=/=` are EXACT (no coercion, `1 =:= 1.0` is
  false) via `Term`'s `PartialEq`. Ordering guards (`<`/`>`/`=<`/`>=`) use the
  ARITHMETIC order via the `arith_cmp` helper (OTP's `erts_cmp(A, B, 0, 0)`,
  the `exact=0` form): two NUMBERS compare by VALUE, so `1` and `1.0` are
  EQUAL (`1 < 1.0` is false, `1 =< 1.0` is true), while cross-type pairs
  follow the standard term-type rank (number < atom < reference < fun < port <
  pid < tuple < map < nil < list < binary). `arith_cmp` short-circuits the
  mixed int/float numeric tie via `Term::cmp_equiv_eq` and otherwise delegates
  to `Term`'s `Ord` (the total order, which agrees with the arithmetic order
  for unequal-value or cross-type pairs); `min/2`/`max/2` share the same
  `arith_cmp` home. OTP: `guard_tab[]` points the comparators at
  `slt_2`/`sgt_2`/`sle_2`/`sge_2` (`erl_bif_guard.c`), each
  `CMP_LT`/`CMP_GT`/`CMP_LE`/`CMP_GE` (`erl_utils.h:125-130`). Head patterns:
  wildcard `_`, variable `$N`, literal, tuple, cons `[H|T]`, and map
  `#{K => P, ...}`. A map head is a SUBSET match (`dmc_one_term` flatmap arm,
  `erl_db_util.c:1782`): the object must be a map containing every pattern key,
  and the value under each key must match the value sub-pattern; extra keys are
  ignored, an empty `#{}` matches any map but not a non-map. Map keys must be
  ground -- a `$N` variable or `_` in key position is a compile error
  ("Variable found in map key." / "Underscore found in map key.",
  `erl_db_util.c:1790`); values are full sub-patterns that bind and nest.
  Verified live against OTP 29.0.1.
  List construction in expr position (`dmc_list`, `erl_db_util.c:4269`,
  dispatched from `dmc_expr` line 5610) compiles EACH element recursively
  via the same expression compiler, for both proper and improper lists, in
  guard and body position: a `'$N'` element substitutes its BOUND value (not
  the literal atom -- a body `[['$1','$2']]` over `{a,1,2}` returns `[[1,2]]`,
  not `['$1','$2']`), a call form is evaluated, and an OTP-illegal element
  (bare tuple, unsupported call, unbound `$N`) raises `badarg` at compile
  time. Proper lists nest `Expr::List(head, tail)` cons cells terminating in
  a `[]` literal; improper lists end in any non-nil tail expression
  (`['$1'|'$2']` builds the cons of bound values). Verified live against OTP
  29.0.1; `[]` itself stays a literal (OTP `simple_term`).
  Map construction in expr position (`dmc_map`, `erl_db_util.c:4411`) compiles
  BOTH the key and the value of every entry as a full expression: a `$N`
  substitutes its bound value, a call form is evaluated, a `{const, X}` embeds a
  literal. Unlike a head map key (which must be ground), a body map key MAY be a
  variable or computed value (`[#{'$1'=>'$2'}]` over `{x,k1,9}` builds
  `#{k1=>9}`). A failing value/key substitutes `'EXIT'` in body position
  (matchCatch) and guard-fails in guard position. Verified live against OTP
  29.0.1.
  Expression position (both guard operands and result bodies) is STRICT,
  matching OTP's `dmc_expr` (`erl_db_util.c`): only the constant-tuple
  constructor `{{ ... }}` (an arity-1 tuple wrapping a tuple, building that
  tuple as a value) and the `{element, N, E}` call construct tuples; a bare
  `{E1, E2, ...}` is rejected with `badarg` ("tuples are written {{ ... }}").
  The `{{ ... }}` ctor is what Phoenix.Tracker.State's `not_in/2` guard relies
  on: `{rep}` where `rep` is a `{name, vsn}` replica ref compiles to the
  constant `{name, vsn}`. Boolean guard forms (type tests, comparisons,
  `not`/`and`/`or`/`andalso` (and its OTP synonym `andthen`,
  `erl_db_util.c` line 5482)/`orelse`/`xor`, `is_record/3`, `is_map_key`)
  are legal in BODY/operand position too and evaluate to `true`/`false`
  terms (except `andalso`/`orelse`, whose last operand's raw value is
  the result), mirroring OTP's `DBIF_ALL`: every `guard_tab[]` entry carries
  `DBIF_ALL` (`erl_db_util.c` lines 572-975; only the trace-control-word
  pseudo-BIFs at lines 958-975 are `DBIF_TRACE_*`-restricted) and
  `dmc_fun`'s context check (lines 5544-5552) admits the
  `DBIF_TABLE_BODY` bit. `Expr::BoolGuard` wraps the compiled `Guard`
  and reuses the same `eval_guard` arms -- one home for the evaluation
  logic. Verified live against OTP 29.0.1
  (`[{is_record,'$1',foo,3}]` body -> `[false,false,true]`).
- Owner-exit signaling: `EtsRegistry::handle_owner_exit` destroys or transfers
  tables owned by an exiting process. `EtsOwnerExitHook` carries the PID;
  scheduler drives the call site.
- Heir/give_away protocol: `give_away/3` returns the ETS-TRANSFER 4-tuple for
  the scheduler to deliver; `{heir, Pid, Data}` option handled on owner exit.
- **BIF dispatch note**: `EtsBifTable` and `EtsHoBifTable` wire the 55 regular
  `ets:*/N` MFAs and the 2 higher-order MFAs (`foldl/3`, `foldr/3`) into the
  interpreter's `ProcessBifCtx` fallback chain. Both tables are constructed at
  `Scheduler::new` and live for the scheduler's lifetime. Interpreted Erlang
  bytecode can call all 57 wired ETS BIFs via the `call_ext` / `call_ext_only`
  dispatch path (A5 fix-pass; wired in `dreamvm-sched`). The B5 chunk added
  `select/3`, `select/1`, `select_delete/2`, `match_delete/2`. The v0.6 ETS
  BIF surface chunk added `select_count/2`, `rename/2`, `take/2`,
  `safe_fixtable/2`, `setopts/2`, `match_spec_compile/1`, `match_spec_run/2`,
  `repair_continuation/2`. The stdlib-sweep gap-fill added the OTP-25
  combined iterate+lookup family (`first_lookup/1`, `last_lookup/1`,
  `next_lookup/2`, `prev_lookup/2`) and `delete_all_objects/1`. The
  paginated-match follow-up added the continuation variants `match/3`,
  `match/1`, `match_object/3`, `match_object/1`, and `select_replace/2`. The
  advanced-ETS differential sweep added the default-object forms
  `update_element/4` and `update_counter/4` (both pure NIFs in OTP, previously
  missing -> `{error,undef}`).
- Differential oracle entries in `tests/oracles/ets_oracle.toml` and
  `tests/oracle.rs` (all green). The v0.6 ETS BIF surface chunk added 22
  oracle entries and 24 new oracle tests covering the
  8 new BIFs, all verified against OTP 29.0.1 source. The stdlib-sweep
  gap-fill added 6 oracle entries + 6 oracle tests for the
  `*_lookup` family and `delete_all_objects/1` (return shape `{Key,
  [Object]}`/`'$end_of_table'`, set/ordered_set/bag ordering, and the
  clear-but-keep semantics), live-verified against OTP 29.0.1.
  The B5 chunk added Tracker-shaped vectors:
  `select/3` batching + `select/1` continuation, `select_delete/2` count +
  actual deletion (including the body-must-be-`true` rule), `match_delete/2`,
  and the `{rep}` constant-tuple-constructor guard, on ordered_set and
  duplicate_bag, verified against pinned OTP 29.0.1. A follow-on correctness
  pass added vectors for guard `==` (arithmetic) vs `=:=` (exact)
  (`1 == 1.0` matches, `1 =:= 1.0` does not), cross-type term order in guards
  (number < atom, atom < tuple), and strict expr position (bare tuple body
  rejected with `badarg`, `{{...}}` ctor accepted) -- all live-verified against
  OTP 29.0.1 via `gen-ets-oracle` spot-checks 10-12.
  The paginated-match follow-up added 17 oracle entries + 17 oracle tests for
  the `match/3`, `match/1`, `match_object/3`, `match_object/1` continuation
  variants (5) and `select_replace/2` (12) -- every `otp_verification` script
  run verbatim on OTP 29.0.1: page boundaries (short vs full last page), the
  `match/3`-is-`select/3`-with-`'$$'` lift, the `select_replace` key-keeps
  rule (key-change `badarg` even on an empty table, exact key compare,
  different-arity allowed, `'$_'` / `{const,{...}}` / `{element,KeyPos,'$_'}`
  bodies, nested-tuple key), bag `badarg` vs duplicate_bag allowed, guard
  filtering, and multi-clause count summing.
- **`batch_results` last-page continuation slot (OTP-parity fix).** The shared
  `select/3` / `match/3` batcher now collapses the continuation slot to the
  atom `'$end_of_table'` on a SHORT last page (fewer than `Limit` results),
  matching OTP: a `select/3` / `match/3` whose final page comes up short
  returns `{Batch, '$end_of_table'}` rather than `{Batch, Continuation}`. A
  FULL last page still carries a real continuation whose next `select/1` /
  `match/1` yields `'$end_of_table'`. This fixed a pre-existing silent
  divergence in `select/3` (DREAM previously returned a real cont on every
  non-empty page); probed live on OTP 29.0.1 for both `select/3` and
  `match/3`. OTP source: `erl_db_hash.c::match_traverse`.

## Out of scope

### Out of domain

- **Mnesia.** Mnesia is a separate OTP application that wraps ETS and dets; it
  is out of DREAM's direct scope at v0.3.
- **`dets` (disk ETS).** Persistent disk-backed tables are a separate concern
  from in-memory ETS.

### Deferred (with engineering reason)

- **Match-spec guard language: the full `guard_tab[]` set is
  implemented.** Arithmetic
  (`+/-/*/div/rem/band/bor/bxor/bnot/bsl/bsr`), BIF calls (`abs`, `float`,
  `round`, `trunc`, `ceil`, `floor`, `hd`, `tl`, `length`, `size`,
  `tuple_size`, `byte_size`, `bit_size`, `map_size`, `element/2`, `map_get/2`,
  `node/0`, `node/1`, `self/0`, `min/2`, `max/2`, `binary_part/2,3`), type
  tests (`is_integer/1`, `is_integer/3` range form, `is_atom`, `is_float`,
  `is_list`, `is_tuple`, `is_binary`, `is_bitstring`, `is_pid`, `is_number`,
  `is_reference`, `is_port`, `is_function/1`, `is_function/2`, `is_record/3`,
  `is_map`, `is_map_key`, `is_boolean`), logical operators
  (`not`, `and`, `or`, `andalso`, `andthen`, `orelse`, `xor`), and
  comparison operators -- all of these in both guard AND body position
  (OTP's `DBIF_ALL`; the body lift landed 2026-06-12; the remaining-BIFs
  completion landed 2026-06-12).
  `eval_expr`/`eval_guard` use the `Option<Term>` / `Option<bool>`
  guard-fail propagation model. `is_record`'s arity-3 entry is in
  `guard_tab[]` at `erl_db_util.c` line 671; there is no arity-2 entry, so
  the 3-element guard form stays badarg.
  **Process context.** `self/0` and `node/0` need the running process. A
  `MatchEnv` carries the caller pid through the select family
  (`select/2,3`, `select_count`, `select_replace`, `select_delete`,
  `match_delete`); `self/0` returns it and `node/0` returns its node atom.
  `node/1` reads the node from its own pid/port/ref argument (no env). Under
  a detached run (the `ets:match_spec_run/2` registry path, which has no
  caller pid) `self/0`/`node/0` guard-fail honestly rather than fabricate a
  pid -- queued as a follow-up if a real consumer needs them there.
  `is_bitstring/1` agrees with `is_binary/1` while `Repr::Binary` is
  byte-granular (see the bitstring note below).
  **Known semantic divergences** (probed on OTP 29.0.1, queued in
  `backlog.md`): OTP body evaluation runs under `do_catch` and
  substitutes `'EXIT'` per failing instruction while keeping the row
  (DREAM excludes the row). The `matchTrue` truthiness divergence, the
  `and`/`or` short-circuit + guard-compiled-operand divergences (truth-
  semantics chunk), and the ordering-comparator arithmetic-vs-total-order
  divergence (comparator-arithmetic chunk) are all RESOLVED. The comparators
  (`<`/`>`/`=<`/`>=`) now use the arithmetic order via `arith_cmp`
  (`erts_cmp(A,B,0,0)`): a mixed int/float numeric tie is EQUAL, matching OTP
  (`[{'<','$1',1.0}]` over `{1}` selects nothing, `[{'=<','$1',1.0}]` selects
  `1`); `min/2`/`max/2` share the same `arith_cmp` home.
- **`Guard::IsBinary`/`IsBitstring` vs OTP bitstring semantics.** Both test
  `Repr::Binary`, which is byte-granular. OTP's `is_binary/1` returns `false`
  for non-byte-aligned bitstrings while `is_bitstring/1` is the superset; the
  two agree on every term DREAM can build today. When sub-byte bitstrings land
  (GC binary rework), `is_bitstring` must widen to include them while
  `is_binary` stays byte-aligned. v0.6-IN (BEAM parity; trigger: sub-byte
  bitstring repr).
- **`eval_expr` error model: Var defaults to Nil on miss.**
  `eval_expr` defaults `Expr::Var(n)` to `Nil` when `n` is out of bounds
  (unbound `$N`). OTP fails the guard clause at this site
  (`erl_db_util.c::db_prog_match`). `Expr::Element` now correctly returns
  `None` (guard-fail) on out-of-range or non-tuple -- the Nil-substitute bug
  for Element is fixed. The remaining Var gap is v0.6-IN (BEAM parity;
  low-priority as no known match-spec emits unbound `$N` in a guard position).
- **`eval_guard` ordering comparators (Lt/Gt/Le/Ge) clone per side per row.**
  O(rows) allocations per comparator per row. Profile when select is benchmarked;
  optimise if hot. v0.6-CONTINGENT (perf trigger).
- **`read_concurrency` honoured for the hash backend (set / bag /
  duplicate_bag); `write_concurrency` still inert.** `{read_concurrency, true}`
  at `ets:new/2` selects a `ShardedHash` backend (a fixed array of 16
  `RwLock<HashMap>` shards); a keyed op hashes the key to one shard and locks
  ONLY that shard, so concurrent keyed reads on different keys no longer
  contend on a single table-wide lock word. Combined with the registry holding
  tables as `Arc<Table>` (no outer `Arc<RwLock<Table>>` read lock on the hot
  path -- `access` is a lock-free `AtomicU8`, `owner` a `RwLock` touched only
  by `private` checks + `give_away`), this lets read-heavy multi-scheduler
  tables scale: the criterion bench (`benches/ets_read_concurrency.rs`) shows a
  `read_concurrency` `set` table running ~1.9x faster than a plain one at 32
  concurrent readers (25 vs 13 M lookups/s), with no single-reader overhead.
  Profiling drove the design in two measured steps: the inner storage lock was
  the first cap (~24% `RwLock::read_contended` under 32 readers; sharding
  removed it), then the outer table lock became the next cap (~21%; dropping
  `Arc<RwLock<Table>>` for `Arc<Table>` removed it). The residual is the
  per-shard lock acquire itself plus the `resolve`-by-name cost.
  `ordered_set` keeps the single-lock `BTreeMap` (a `BTreeMap` cannot be soundly
  partitioned by key hash this increment); the flag is still stored and read
  back via `ets:info/2` for `ordered_set`. `write_concurrency` remains inert
  (the CATree / per-key write shard is the separate backlog item).
  Needs quiet-host A/B (CPU governor is powersave; relative A/B is sound).
  OTP source: `erl_db.c::ets_new_2` `am_read_concurrency` /
  `am_write_concurrency` arms; `erl_db.c::ets_info_2` read-back.
- **`read_concurrency` honoured for `ordered_set` too (wave-2).**
  `{read_concurrency, true}` on an `ordered_set` table now selects a
  `ShardedBTree` backend (a fixed array of 16 `RwLock<BTreeMap>` shards), the
  direct analogue of the hash backend's `ShardedHash`. A keyed op routes to one
  shard via `route_hash` and locks ONLY that shard, so concurrent keyed reads on
  different keys take different locks. The wave-1 note that "a `BTreeMap` cannot
  be soundly partitioned by key hash" held for a SINGLE shared map; wave-2
  sidesteps it by giving each shard its OWN `BTreeMap` (so each shard's ordering
  invariant spans only that shard) and merging across shards for the
  ordered-iteration paths.

  *Numeric-tie-safe routing.* `ordered_set` keys on ETS comparison (`==`), so
  `1` and `1.0` are ONE key (OTP: `1 == 1.0` collapses; verified live on OTP
  29.0.1). `Term::hash` is `=:=`-consistent (`Int(1)` and `Float(1.0)` hash
  differently), so a naive hash route would split the tie across shards and
  silently duplicate the key (size 2 where OTP reports 1). `route_hash`
  canonicalises every number to its integer form before hashing (integer-valued
  floats route with the equal `Int`/`BigInt`; `+0.0`/`-0.0` route with `Int(0)`;
  huge integer-valued floats decompose to their exact `BigInt` via
  `float_to_bigint`). The shard's `BTreeMap` keys on `OrderedKey`, so a hash
  collision (distinct keys in one shard) stays correct.

  *Ordered iteration across shards.* Hash-routing means a key's position in the
  global order is independent of its shard, so ordered iteration (`first` /
  `next` / `last` / `prev`, key-range `select`, `tab2list`, `slot`) consults
  EVERY shard and merges in key order (`first` = min of each shard's first key;
  `range_objects` / `tab2list` collect the in-range slice from every shard and
  sort by `OrderedKey`). These are the rarer paths; keyed reads (the win) touch
  one shard only.

  *Bench signal.* `benches/ets_read_concurrency.rs` extends the wave-1 rig with
  `oset/{1..32}r_{rwc,plain}` (keyed lookup) and `oset_range/{1..32}r_{rwc,plain}`
  (bounded-range `select`, the mnesia shape). At 32 concurrent readers on a busy
  powersave host, the keyed `rwc` curve runs ~1.34x the `plain` curve (matches
  the wave-1 shape: sharding relieves the single-lock reader-count contention).
  The range `rwc` curve runs ~0.84x `plain`: a range query spans every shard
  under hash-routing, so it pays 16 lock acquires + a cross-shard merge the
  single-lock `BTreeMap` does not. That is the deliberate tradeoff of
  hash-routing's robustness (it spreads ANY key distribution; a range-routed
  design would hot-shard on skewed keys the bench would not catch). Real mnesia
  ordered_set workloads are keyed-heavy (index lookups), so the net is positive;
  the flag is opt-in. Needs quiet-host A/B (CPU governor is powersave; the host
  was busy with parallel agents during measurement, so absolute wall shifts
  run-to-run; the within-run `rwc`-vs-`plain` ratio is the sound signal).
  OTP source: `erl_db.c::ets_new_2` `am_read_concurrency` arm;
  `erl_db_tree.c` (the tree backend whose read-concurrency variant makes reads
  not block each other, the property `ShardedBTree` mirrors).
- **`write_concurrency` real sharding (CATree)**: still inert. The flag is
  accepted, stored, and read back honestly via `ets:info/2` (#ep-1 chunk: 8
  unit tests, `{write_concurrency, auto}` normalised to `true`; non-boolean
  values raise `badarg`). These are creation-only options -- OTP rejects them
  in `ets:setopts/2`, so DREAM does too. The real CATree shard split (per-key
  write sharding + lock-free reads) is a separate backlog item (trigger:
  concurrent-scheduler write-heavy benchmarks show contention).
  OTP source: `erl_db.c::ets_new_2` `am_write_concurrency` arm.
- **`decentralized_counters` flag accepted and stored**: `{decentralized_counters,
  boolean()}` is parsed at `ets:new/2` (creation-only; rejected by
  `ets:setopts/2` like OTP), stored in `TableOptions`, and returned by
  `ets:info/2` (#ep-2 chunk: 3 unit tests).
  No structural effect at v0.6 (DREAM uses implicit size counts over the backing
  map; no per-scheduler atomic counters).  Real sharded counters require the
  multi-scheduler substrate: v0.7-CONTINGENT (trigger: multi-scheduler benchmark
  shows contention on `update_counter`).  OTP source: `erl_db.c::ets_new_2`
  `am_decentralized_counters` arm; `erl_db.c::ets_info_2` line 5512.
- **CATree backend**: requires per-key sharding + lock-free reads. v0.6-CONTINGENT
  (perf trigger; concurrent scheduler benchmarks must show contention to justify).
  The existing `std::sync::RwLock` over `BTreeMap` is correct and sufficient.
- **Match-spec compiled-to-native**: v0.6-CONTINGENT (trigger: Cranelift JIT
  landing + perf benchmarks showing interpreter match-spec cost is a bottleneck).
- **ETS-to-dets sync.** Not required until Mnesia support is targeted.
- **Full `#[bif]` macro decoration for `ets:*/N`**: the A5 fix-pass wired the
  regular + 2 HO ETS BIFs via `EtsBifTable` / `EtsHoBifTable` in the
  `ProcessBifCtx` fallback chain; B5 added 4 more regular BIFs. Full `#[bif]`
  macro rewrite is v0.6-IN (cleanup; trigger: macro extension for
  context-bearing BIFs `#[bif(wants_ets = true)]`). The wired dispatch is
  sufficient for acceptance.
- **Guard expression error model: shipped.** `eval_expr` returns `Option<Term>`
  (None = guard-fail, matching OTP matchCatch semantics); `eval_guard` returns
  `Option<bool>` (None propagates guard-fail from sub-expressions). The
  nil-substitute bug for `{element, N, E}` and the dead `None` path in
  `eval_guard` are fixed. Remaining: `Expr::Var(n)` still returns `Nil` for
  unbound `$N` (OTP would fail the clause); see above.
- **`is_map`/`is_map_key`/`map_size` guards: shipped.** All three are in the
  `Guard` IR and evaluated correctly. The deferred note is obsolete.
- **`parse_dollar_var` accepts arbitrarily large `$N` variable indices
  (G1 de-risk).** OTP caps match-spec variable indices at `$255`; DREAM allocates
  a per-object `Vec` sized to the largest `$N` seen, so a pathological spec with
  a huge index would allocate unbounded memory in a single match-spec compile.
  Engineering reason: DREAM only receives match-specs from its own BEAM code;
  the Tracker/PubSub specs are small and well-formed. Deferred hardening with no
  specific milestone trigger (fix when a caller emits out-of-bound `$N` indices
  or a size cap is warranted by a concrete workload).

## Definition of done

- [x] Four table types functional with correct OTP access semantics.
- [x] Anonymous `ets:new/2` returns a **reference** tid (N5, ADR 0013 section 3;
      `is_reference(ets:new(t, []))` is `true`, `is_integer` is `false`, matching
      OTP 27+). Minted at creation, indexed both ways, resolved by every
      `ets:*` BIF; the named-table atom return is unchanged; the integer-tid
      form stays an accepted internal round-trip shim. `ets:all/0` /
      `ets:whereis/1` / the ETS-TRANSFER message all surface the reference.
      Verified live vs OTP 29.0.1; oracle entries + 5 oracle tests;
      red-before-green confirmed.
- [x] Core BIF set implemented and passing the differential oracle (37 regular
      + 2 HO BIFs; all oracle tests green).
- [x] Match-spec compiler and evaluator for `ets:select/2` (wired, not a stub).
- [x] `ets:select/3` + `ets:select/1` -- batched query with a deterministic
      continuation cursor; `{Results, Continuation}` | `'$end_of_table'` per
      OTP (B5 chunk). Unblocks Phoenix.Tracker.State.foldl over `select/3`.
- [x] `ets:select_delete/2` -- match-spec delete returning the deleted count;
      body-must-be-`true` deletion rule per OTP (B5 chunk).
- [x] `ets:match_delete/2` -- pattern delete returning `true` (B5 chunk).
- [x] Constant-tuple constructor `{{ ... }}` in guard/body Expr position --
      handles Phoenix.Tracker `not_in/2` `{rep}` guards (B5 chunk).
- [x] Guard `==`/`/=` are arithmetic (number-coercing) and `=:=`/`=/=` are
      exact, split per OTP (previously collapsed). `==` reuses
      `Term::cmp_equiv_eq`; `=:=` uses `Term`'s `PartialEq`.
- [x] Ordering comparators (`<`/`>`/`=<`/`>=`) use the ARITHMETIC order
      (`erts_cmp(A,B,0,0)`, `exact=0`) via the `arith_cmp` helper, NOT the BEAM
      total order: a mixed int/float numeric tie (`1` vs `1.0`) is EQUAL, so
      `1 < 1.0` is false and `1 =< 1.0` is true (previously a silent wrong
      result under `Term: Ord`). Cross-type pairs still follow the term-type
      rank. `min/2`/`max/2` share `arith_cmp`. OTP: `guard_tab[]` ->
      `slt_2`/`sgt_2`/`sle_2`/`sge_2` (`erl_bif_guard.c`),
      `CMP_LT`/`CMP_GT`/`CMP_LE`/`CMP_GE` (`erl_utils.h:125-130`).
      Probed live vs OTP 29.0.1; 5 oracle entries + 7 unit/oracle tests;
      red-before-green confirmed.
- [x] `is_integer`/`is_number` guards match stored bignums. Under DREAM's
      eager-demote invariant `Repr::BigInt` only holds out-of-i64-range values,
      so both guard arms include `Repr::BigInt`; previously a stored `1 bsl 65`
      returned `false` (silent BEAM divergence). Verified live vs OTP 29.0.1.
- [x] Match-spec expr position is strict like OTP: a bare tuple is rejected
      with `badarg`; only `{{ ... }}` and `{element, N, E}` construct tuples
      (`erl_db_util.c::dmc_expr`).
- [x] `#![forbid(unsafe_code)]` on the crate.
- [x] Heir/give_away protocol and owner-exit signaling.
- [x] Table-level RwLock.
- [x] Scope doc at `Status: ready` with release-readiness checklist clean.
- [x] All workspace gates green (fmt-check + clippy + build + test + check-layers).
- [x] Oracle entries committed (`tests/oracles/ets_oracle.toml`).
- [x] `ets:update_element/3` -- shipped at v0.4 (see A3 chunk).
- [x] `ets:update_counter/3-4` -- shipped at v0.4 (see A3 chunk).
- [x] `ets:lookup_element/4` -- shipped at v0.4 (see A3 chunk).
- [x] `ets:foldl/3`, `ets:foldr/3` -- shipped at v0.4 via `BifProcess::apply_fun`
      (see A3 chunk; higher-order surface now available via `dreamvm-bif-traits`).
- [x] `ets:select_count/2` -- count matching objects (v0.6 BIF surface chunk).
- [x] `ets:rename/2` -- rename a named table (v0.6 BIF surface chunk).
- [x] `ets:take/2` -- atomic remove + return for key (v0.6 BIF surface chunk).
- [x] `ets:first_lookup/1`, `ets:last_lookup/1`, `ets:next_lookup/2`,
      `ets:prev_lookup/2` -- OTP-25 combined iterate+lookup; return
      `{Key, [Object]}` (object list always proper, every object for
      bag/duplicate_bag) or `'$end_of_table'`, reusing the existing
      navigation + lookup machinery (stdlib-sweep gap-fill). Shapes +
      ordering pinned live against OTP 29.0.1; 8 unit + 6 oracle tests;
      red-before-green confirmed.
- [x] `ets:delete_all_objects/1` -- clear all objects, KEEP the table;
      returns `true` (vs `delete/1` which destroys it). `Table::clear`
      empties the backing store under the write lock (stdlib-sweep
      gap-fill). Verified vs OTP 29.0.1: `true`, size 0, table survives a
      fresh insert; 2 unit + 1 oracle test; red-before-green confirmed.
- [x] `ets:safe_fixtable/2` -- no-op stub with correct OTP input validation;
      real fixation deferred to multi-scheduler (v0.6 BIF surface chunk).
- [x] `ets:setopts/2` -- post-creation option mutation: heir and protection
      only (concurrency options are creation-only, rejected with `badarg`
      like OTP) (v0.6 BIF surface chunk).
- [x] `ets:match_spec_compile/1` -- compile a match-spec into an opaque
      reference handle (`is_reference/1` true, N5; was an inspectable wrapper)
      (v0.6 BIF surface chunk + N5).
- [x] `ets:match_spec_run/2` -- run a compiled match-spec against a list
      (v0.6 BIF surface chunk).
- [x] `ets:repair_continuation/2` -- restore a select continuation; DREAM
      continuations are term-safe so this is a validated pass-through
      (v0.6 BIF surface chunk).
- [x] Full OTP `guard_tab[]` match-spec guard set (v0.6 guard buildout):
      `{is_function, E, N}` arity-2 form; `{is_map_key, Key, MapExpr}`;
      arithmetic (`+/-/*/div/rem` and bitwise operators); BIF guards
      (`abs`, `float`, `round`, `trunc`, `ceil`, `floor`, `hd`, `tl`,
      `length`, `size`, `tuple_size`, `byte_size`, `bit_size`, `map_size`,
      `element/2`); `andalso`/`orelse` short-circuit; `xor`. All type-test
      guards complete. `eval_expr`/`eval_guard` use correct `Option<T>`
      error model (guard-fail propagation, matching OTP matchCatch).
- [x] Remaining `guard_tab[]` entries (guard-set completion chunk):
      `is_integer/3` (range form), `is_bitstring/1`, `map_get/2`, `node/0`,
      `node/1`, `min/2`, `max/2`, `binary_part/2,3`, and the `self/0`
      `dmc_self` special form. `self/0`/`node/0` thread the caller pid via a
      `MatchEnv` through the select family; `node/1` reads the node from its
      argument term; detached runs guard-fail `self/0`/`node/0`. `min/2`/`max/2`
      use the arithmetic `CMP` tie-break (`cmp_equiv_eq` + `Ord`) to match
      OTP's `min_2`/`max_2`. All values probed live against OTP 29.0.1 via
      `ets:match_spec_run`; 7 oracle entries + 19 unit tests; red-before-green
      confirmed per BIF.
- [x] `{is_record, E, Tag, Size}` match-spec guard -- delegates to the
      call-form BIF `dreamvm_bif_erlang::bif_is_record_3` (one home for the
      tuple-record predicate, mirroring OTP guard_tab[] pointing at
      `is_record_3`). Only the 4-element form is legal; the 3-element form
      is a compile-time badarg (no `is_record/2` in guard_tab[]). Runtime
      badarg in the args (non-atom Tag; non-small-int/non-atom Size) is
      guard-fail, not an error from select. All semantics verified live
      against OTP 29.0.1 via escript probe; 3 oracle entries.
- [x] Boolean guard forms are body-legal (the `DBIF_ALL` lift): type
      tests, comparisons, `is_record/3`, `is_map_key`, and the logical
      operators evaluate in BODY/operand position and return boolean
      terms per row, e.g. `[{is_record,'$1',foo,3}]` as a select body ->
      `[false,false,true]`. `Expr::BoolGuard` reuses the guard
      evaluator's arms verbatim (no forked logic). OTP: `guard_tab[]`
      flags (`erl_db_util.c` lines 572-975) + `dmc_fun` context check
      (lines 5544-5552). Verified live against OTP 29.0.1 via escript
      probe; 4 oracle entries + 8 unit tests.
- [x] Match-spec truth semantics match OTP exactly (truth-semantics
      chunk): guard elements are expressions evaluated under `matchTrue`
      (exactly the atom `true` passes; no truthiness coercion --
      `erl_db_util.c:2675-2678`); `and`/`or` are variadic, evaluate ALL
      operands, and fail the guard on any non-boolean (`matchAnd`/
      `matchOr`, lines 2679-2714); `andalso`/`orelse` are variadic
      short-circuit forms whose non-last operands must be exactly
      boolean and whose last operand's value passes through raw
      (`matchAndAlso`/`matchOrElse`, lines 2715-2742; body
      `[{'andalso',true,5}]` -> `5` per row); `not`/`xor` are the
      strict-boolean BIFs `not_1`/`xor_2` with expression operands, so
      OTP-legal forms like `{'not','$1'}` and `{'and',true,5}` compile
      and resolve at eval time. Verified live against OTP 29.0.1 via
      escript probe; 7 oracle entries (every script run verbatim) + 9
      unit tests.
- [x] List construction in expr position compiles each element recursively
      via the same expression compiler (`dmc_list`, `erl_db_util.c:4269`,
      dispatched from `dmc_expr` line 5610), for proper AND improper lists,
      in guard AND body position. Fixes a silent BEAM divergence: a body
      `[['$1','$2']]` over `{a,1,2}` previously returned the literal atoms
      `['$1','$2']` (compiled as an `Expr::Literal`); it now returns the
      bound values `[1,2]`. OTP-illegal list elements (bare tuple, unbound
      `$N`) raise `badarg` at compile time where OTP does. `Expr::List(head,
      tail)` cons cell; `[]` stays a literal (OTP `simple_term`). Verified
      live against OTP 29.0.1; 5 oracle entries + 11 unit tests (including a
      guard-fail-propagates-through-a-list-element vector).
- [x] `ets:match/3`, `ets:match/1`, `ets:match_object/3`, `ets:match_object/1`
      -- paginated pattern match (continuation variants). `match/3` is
      `select/3` with the `'$$'` result body, `match_object/3` with `'$_'`;
      both reuse the `select3` / `select_continue` batching machinery
      (`EtsRegistry::match3` / `match_continue` / `match_object3` /
      `match_object_continue`). The shared `batch_results` was fixed to embed
      `'$end_of_table'` in the cont slot on a short last page (OTP parity,
      also fixing a pre-existing `select/3` divergence). Shapes + page
      boundaries pinned live against OTP 29.0.1; 5 oracle entries + 5 oracle
      tests; red-before-green confirmed (paginated-match follow-up).
- [x] `ets:select_replace/2` -- atomic match-and-replace returning the count.
      Static per-clause key-preservation check (`spec_keeps_key`, a port of
      OTP `db_match_keeps_key`): a key-changing spec is `badarg` even on an
      empty table; the replacement need not keep arity, only the key; key
      compared exactly; `'$_'`/`{{...}}`/`{const,{...}}`/`{element,KeyPos,'$_'}`
      keep the key. `bag` -> `badarg`; `set`/`ordered_set`/`duplicate_bag`
      supported; atomic + isolated under the table write lock
      (`Table::select_replace`). Verified live against OTP 29.0.1; 12 oracle
      entries + 12 oracle tests (including `{const,{...}}` body, the
      `{element,KeyPos,'$_'}` key form, and nested-tuple keys);
      red-before-green confirmed (paginated-match follow-up).

## Performance budget

- **Lookup (`set`)**: O(1) amortised via `HashMap`; must match C BEAM within
  2x on a 100k-row table.
- **Lookup (`ordered_set`)**: O(log n) via BTreeMap.
- **`ets:info(T, size)`**: O(1) via the maintained per-table object counter
  (`Table::object_count`), including `bag` and `duplicate_bag`.
- **`ets:select` with match-spec**: O(n * cost-per-row); measure against C BEAM
  on a 10k-row filtered scan.
- **Benchmarks**: criterion harness at B-chunk; baseline vs. C BEAM.

## Test strategy

- **Differential oracle**: 136 entries in `tests/oracles/ets_oracle.toml` against
  OTP 29.0.1 (v0.3 core + v0.4 BIF surface + A3 bigint-counter arithmetic + B5
  Tracker `select`/`match` family + the paginated-match follow-up's 17
  `match/3,1` / `match_object/3,1` / `select_replace/2` entries
  + a match-spec correctness pass covering
  guard `==`/`=:=` arithmetic-vs-exact, cross-type term order, and strict
  expr position + v0.6 BIF surface chunk + 3 `is_record/3` guard entries
  verified live via escript probe + 4 body-position `DBIF_ALL` lift
  entries + 7 truth-semantics entries (matchTrue exactness, strict
  variadic `and`/`or`, `andalso`/`orelse` passthrough, strict `not`/`xor`)
  + 5 `dmc_list` list-construction entries (bound-value substitution in
  proper/improper lists, call-form elements, guard-position list compare,
  and bare-tuple/unbound-var elements raising `badarg`)
  + 5 comparator-arithmetic entries (`<`/`>`/`=<`/`>=` int-vs-equal-float
  numeric tie + an unequal-value cross-int/float order, proving the
  arithmetic `erts_cmp(exact=0)` order rather than the BEAM total order),
  every `otp_verification` script run verbatim on OTP 29.0.1). The artifact is parsed and pinned to
  OTP 29.0.1 by the `ets_oracle_artifact_matches` test; the B5 correctness
  vectors are also live-verified by `gen-ets-oracle` spot-checks 10-12.
  Coverage: every shipped regular BIF operation has at least one oracle entry;
  bag, ordered_set, set table types covered; error shapes for `badarg` covered.
  v0.4 entries spot-check `lookup_element/4` default semantics,
  `update_element/3` both true/false/badarg cases, `update_counter/3-4`
  plain/tuple/warp/list/missing/default forms, `foldl/3` sum and empty-table,
  `foldr/3` sum.
  A3 fix-pass entries cover: `i64::MAX + 1` overflow promotion, bigint Incr
  (`2^65`), bigint stored field, and bigint result crossing an Int threshold.
- **Constructed-input tests**: access-control violations; missing-table errors;
  heir protocol state transitions; all four table types; match-spec guard forms;
  `update_element` keypos/bag restrictions; `update_counter` warp semantics;
  `foldl`/`foldr` ordering on `ordered_set`.
  Unit tests live alongside the code in `src/table.rs`, `src/registry.rs`,
  `src/match_spec.rs`, `src/owner_exit.rs`, and `src/ets_bif_table.rs` (run
  `cargo test -p dreamvm-ets --lib` for the live count).
  The match_spec suite grew at the type-test dedup pass (task #60): added
  `is_integer`/`is_number` BigInt coverage tests (the #57 regression guards)
  plus guard/BIF agreement tests for all type-test guard forms, on top of the
  match-spec correctness vectors.
  The advanced-ops differential sweep added two batteries, every expected
  value probed live against OTP 29.0.1 via `escript`: (1) an ordered_set
  canonical-term-order battery in `src/table.rs`
  (`ordered_set_cross_type_term_order_matches_otp`,
  `..._tuple_arity_first_order...`, `..._map_size_first_order...`,
  `..._bignum_sign_order...`) pinning the cross-type rank ladder, tuple
  arity-first ordering, map size-first ordering, and sign-aware big/small
  integer ordering; and (2) an `update_counter` wrap-around battery in
  `src/registry.rs` pinning the strict at-threshold-no-wrap boundary
  (positive AND negative), the zero-increment positive-direction wrap,
  sequential same-position accumulation, `position`/`keypos`/non-integer
  badarg, and the `/4` default-object key override. The sweep also added a
  `select_replace` oracle entry
  (`oracle_select_replace_key_change_by_float_representation_raises_badarg`)
  proving the key-preservation check compares EXACTLY (`=:=`): a body that
  re-emits a `'$1'`-bound integer key as a `1.0` float literal is a key
  change and raises badarg. No divergence was found -- the sweep is pure
  regression-pinning.
- **Real fixtures**: OTP-behaviour and Phoenix.PubSub `.beam` files that use ETS
  (deferred to G1 acceptance chunk).
- **EEP-54 `error_info` cause**: `EtsError::into_exception` stamps the
  top-frame `error_info` map OTP attaches to a faulting `ets:*` BIF
  (`#{cause => <Cause>, module => erl_stdlib_errors}`, or module-only where no
  cause applies). The interpreter's BIF intercept honours that map verbatim, so
  the cause built in `dreamvm-ets` is what surfaces in the stacktrace. The
  cause-per-condition table is verified against the live OTP 29.0.1 oracle in
  `tests/oracle.rs::error_info_cause` and grounded in
  `erl_db.c`'s `EXI_*` macros:

  | condition | OTP cause |
  | --- | --- |
  | bad / nonexistent table id (`EXI_ID`) | `id` |
  | protection violation (`EXI_ACCESS`) | `access` |
  | `give_away/3` from a non-owner (`EXI_NOT_OWNER`) | `not_owner` |
  | `give_away/3` to the current owner (`EXI_OWNER`) | `owner` |
  | `named_table` duplicate (`EXI_ALREADY_EXISTS`) | `already_exists` |
  | `lookup_element/3` / `update_counter/3` absent key (`EXI_BAD_KEY`) | `badkey` |
  | `update_counter` on bag (`EXI_TAB_TYPE`) | `table_type` |
  | `update_*` position == keypos (`EXI_KEY_POS`) | `keypos` |
  | `update_*` position out of range (`EXI_POSITION`) | `position` |
  | `lookup_element/3` position out of range | none (module-only) |
  | `update_element/3` on bag | none (module-only) |
  | bad option list / match-spec / non-tuple insert | none (module-only) |

  Note the deliberate asymmetries OTP exhibits and DREAM mirrors exactly:
  `update_element` on a bag carries NO cause (whereas `update_counter` on a bag
  uses `table_type`), and a position out of range in `lookup_element/3` carries
  NO cause (whereas in `update_element`/`update_counter` it is `position`).

## Runtime stance

Sync core (table data structures, match-spec evaluator). Owner-exit signaling
interfaces with `dreamvm-process` via a hook trait. Layer-7 crate; may hold
`Arc<RwLock<Table>>` for concurrent access. No async at this layer per ADR 0002.

## Dependencies (v0.4)

- `dreamvm-term` (path dep) -- `Term` as keys and values.
- `dreamvm-bif-erlang` (path dep, L6) -- `bif_is_record_3` for the
  match-spec `{is_record, E, Tag, Size}` guard (single home of the
  tuple-record predicate; do-not-fork).
- `dreamvm-process` (path dep) -- `Pid` type for ownership.
- `dreamvm-error` (path dep) -- `Exception` for BIF error conversion.
- `dreamvm-atom-table` (path dep) -- atom interning (used transitively).
- `dreamvm-bif-traits` (path dep) -- `BifProcess::apply_fun` for `foldl`/`foldr`.
- `dreamvm-etf` (path dep) -- `etf_to_dream_unindexed` for converting
  `erly_etf::Term` objects from the snapshot to `dreamvm_term::Term` during
  `file2tab/1` restore, and `dream_to_etf_unindexed` for the inverse during
  `tab2file/2,3` dump.
- `erly-ets-snapshot` (workspace) -- OTP-faithful `disk_log` halt-log
  parser/writer; drives `file2tab/1` to read and `tab2file/2,3` to write
  C-BEAM-compatible `.ets` files (`open` / `encode_snapshot`).
- `erly-disk-log` (workspace) -- halt-log framing; used to decode the OTP
  fixture's object items in the `tab2file` byte-differential test.
- `erly-etf` (workspace) -- `erly_etf::Term` item type returned by the snapshot
  reader and consumed by the writer; used for pattern-matching extras and the
  byte-differential object comparison.
- `erly-symbols` (workspace) -- `Atom`, `Pid` identity types.
- `num-bigint` (workspace) -- arbitrary-precision arithmetic for counter ops.

## Open questions

### v0.3 post-mortem follow-ups (v0.4 pickup)

Items surfaced during the v0.3 buildout that don't block v0.3
release but need v0.4 attention.

- **`RwLock<HashMap>` contention under load** (post-mortem F,
  cross-ref). Table-level rwlock works at v0.3 scale; v0.4 multi-
  scheduler concurrent ETS access (especially `read_concurrency=
  true` workloads) will surface writer-starves-readers behaviour.
  Already documented as v0.4 in `dreamvm-persistent-term.md` for
  the persistent-term store; ETS shares the pattern.
- **`#[bif]` dispatch shims for `ets:*/N` MFAs** -- resolved at A5 fix-pass.
  `EtsBifTable` (22 regular BIFs at A5; 37 today) and `EtsHoBifTable`
  (`foldl/3`, `foldr/3`) are wired in `dreamvm-sched::Scheduler` and dispatched
  via `ProcessBifCtx`. Interpreted bytecode calling `ets:new/2`,
  `ets:insert/2`, `ets:lookup/2`, etc. routes correctly. Full `#[bif]` macro
  rewrite deferred to v0.5.
