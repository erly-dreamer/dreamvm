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

## Scope

- Four table types: `set`, `ordered_set`, `bag`, `duplicate_bag`.
- Backends: `HashMap<Term, Vec<Term>>` for set/bag/duplicate_bag; `BTreeMap`
  for `ordered_set`.
- Table-level `RwLock` for concurrent read access.
- Core BIFs shipped (26):
  - `ets:new/2` -- table creation with full option parsing
    (`parse_table_options` is a public export for BIF dispatch callers).
  - `ets:insert/2` -- single tuple or list of tuples.
  - `ets:lookup/2` -- returns BEAM list of matching objects.
  - `ets:lookup_element/3` -- 1-based element extraction.
  - `ets:lookup_element/4` -- 1-based element extraction with default on
    missing key (OTP 26+); `EtsRegistry::lookup_element_default`.
  - `ets:member/2` -- key membership test.
  - `ets:delete/1` -- destroy table.
  - `ets:delete/2` -- delete all objects by key.
  - `ets:delete_object/2` -- delete specific object.
  - `ets:first/1`, `ets:next/2`, `ets:last/1`, `ets:prev/2` -- iteration.
  - `ets:tab2list/1` -- all objects as BEAM list.
  - `ets:info/1`, `ets:info/2` -- table introspection.
  - `ets:select/2` -- match-spec query (compiler + interpreter wired).
  - `ets:select/3` -- batched match-spec query with a result `Limit`; returns
    `{Results, Continuation}` or `'$end_of_table'`. `EtsRegistry::select3`.
  - `ets:select/1` -- resume a batched traversal from a continuation.
    `EtsRegistry::select_continue`.
  - `ets:select_delete/2` -- match-spec delete; returns the integer count of
    objects deleted. The match-spec body must evaluate to the atom `true` for
    the object to be deleted (OTP rule, `erl_db_hash.c::select_delete_on_match_res`
    line 2622: `if (match_res != am_true) return 0;`). `EtsRegistry::select_delete`.
  - `ets:match_delete/2` -- delete all objects matching a pattern; returns
    `true`. Equivalent to `select_delete(Tab, [{Pattern, [], [true]}])`.
    `EtsRegistry::match_delete`.
  - `ets:match/2` -- pattern match returning binding lists.
  - `ets:match_object/2` -- pattern match returning full objects.
  - `ets:give_away/3` -- ownership transfer; returns ETS-TRANSFER message.
  - `handle_owner_exit` -- owner-exit signaling; destroy or transfer to heir.
  - `ets:update_element/3` -- atomic in-place update of one or more tuple
    fields; `{Pos, Value}` or `[{Pos, Value}]` form. Set/ordered_set only.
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
- Match-spec compiler and evaluator for the `ets:select*`/`match*` family
  (wired; not a stub). Supported guard set: `==`, `/=`, `=:=`, `=/=`, `<`,
  `>`, `=<`, `>=`, `is_integer`, `is_atom`, `is_float`, `is_list`, `is_tuple`,
  `is_binary`, `is_pid`, `is_number`, `not`, `and`, `or`. Equality is split
  per OTP: `==`/`/=` are ARITHMETIC (number-coercing, `1 == 1.0` is true) via
  `Term::cmp_equiv_eq` (OTP `CMP_EQ`, `erl_db_util.h:47`); `=:=`/`=/=` are
  EXACT (no coercion, `1 =:= 1.0` is false) via `Term`'s `PartialEq`. Ordering
  guards (`<`/`>`/`=<`/`>=`) use BEAM total term order via `Term`'s `Ord`
  (number < atom < reference < fun < port < pid < tuple < map < nil < list <
  binary; arithmetic order within numbers). Head patterns: wildcard `_`,
  variable `$N`, literal, tuple. Expression position (both guard operands and
  result bodies) is STRICT, matching OTP's `dmc_expr`
  (`erl_db_util.c`): only the constant-tuple constructor `{{ ... }}` (an
  arity-1 tuple wrapping a tuple, building that tuple as a value) and the
  `{element, N, E}` call construct tuples; a bare `{E1, E2, ...}` is rejected
  with `badarg` ("tuples are written {{ ... }}"). The `{{ ... }}` ctor is what
  Phoenix.Tracker.State's `not_in/2` guard relies on: `{rep}` where `rep` is a
  `{name, vsn}` replica ref compiles to the constant `{name, vsn}`.
- Owner-exit signaling: `EtsRegistry::handle_owner_exit` destroys or transfers
  tables owned by an exiting process. `EtsOwnerExitHook` carries the PID;
  scheduler drives the call site.
- Heir/give_away protocol: `give_away/3` returns the ETS-TRANSFER 4-tuple for
  the scheduler to deliver; `{heir, Pid, Data}` option handled on owner exit.
- **BIF dispatch note**: `EtsBifTable` and `EtsHoBifTable` wire the 26 regular
  `ets:*/N` MFAs and the 2 higher-order MFAs (`foldl/3`, `foldr/3`) into the
  interpreter's `ProcessBifCtx` fallback chain. Both tables are constructed at
  `Scheduler::new` and live for the scheduler's lifetime. Interpreted Erlang
  bytecode can call all 28 wired ETS BIFs via the `call_ext` / `call_ext_only`
  dispatch path (A5 fix-pass; wired in `dreamvm-sched`). The B5 chunk added
  `select/3`, `select/1`, `select_delete/2`, `match_delete/2`.
- Differential oracle entries in `tests/oracles/ets_oracle.toml` and
  `tests/oracle.rs` (all green). The B5 chunk added Tracker-shaped vectors:
  `select/3` batching + `select/1` continuation, `select_delete/2` count +
  actual deletion (including the body-must-be-`true` rule), `match_delete/2`,
  and the `{rep}` constant-tuple-constructor guard, on ordered_set and
  duplicate_bag, verified against pinned OTP 28.3. A follow-on correctness
  pass added vectors for guard `==` (arithmetic) vs `=:=` (exact)
  (`1 == 1.0` matches, `1 =:= 1.0` does not), cross-type term order in guards
  (number < atom, atom < tuple), and strict expr position (bare tuple body
  rejected with `badarg`, `{{...}}` ctor accepted) -- all live-verified against
  OTP 28.3 via `gen-ets-oracle` spot-checks 10-12.

## Out of scope

### Out of domain

- **Mnesia.** Mnesia is a separate OTP application that wraps ETS and dets; it
  is out of DREAM's direct scope at v0.3.
- **`dets` (disk ETS).** Persistent disk-backed tables are a separate concern
  from in-memory ETS.

### Deferred (with engineering reason)

- **Full match-spec guard language.** v0.3/v0.4 implement the subset used by
  `ets:select` in Phoenix.PubSub tables. The full OTP guard language (arithmetic
  guards `+/2`, `element/2` inside guards, `orelse`/`andalso` with side
  effects) defers to v0.5 alongside the full DMC opcode set. Engineering reason:
  implement what the acceptance test exercises; validate the design before
  building out the full evaluator.
- **`Guard::IsBinary` vs OTP bitstring semantics.** `IsBinary` currently tests
  `Repr::Binary`, which is byte-granular. OTP's `is_binary/1` returns `false`
  for non-byte-aligned bitstrings; `is_bitstring/1` is the superset. Both the
  ETS guard and `Term::is_binary()` agree today because DREAM has no sub-byte
  `Repr` for bitstrings yet. When the bitstring / sub-binary repr lands (v0.5+
  GC binary rework), both `Guard::IsBinary` and `Guard::IsBitstring` (new) need
  separate handling against the byte-alignment flag. Deferred -- no sub-byte
  bitstring repr exists yet.
- **`eval_expr` error model: Var and Element both default to Nil on miss.**
  `eval_expr` defaults `Expr::Var(n)` to `Nil` when `n` is out of bounds
  (unbound `$N`), and defaults `Expr::Element(n, _)` to `Nil` when the tuple
  index is out of range or the inner value is not a tuple. Both paths silently
  yield `Nil` instead of propagating a guard failure. Affected sites: `Var`,
  `Element` (index out of range), and `Element` (inner not-a-tuple). The OTP
  match-spec evaluator raises a guard exception at these sites
  (`erl_db_util.c::db_prog_match` error handling). Deferred: the v0.4 guard
  subset never produces out-of-bounds `$N` in correct specs, and the Phoenix.PubSub
  acceptance test does not exercise this path. Fix when the full DMC opcode set
  lands at v0.5.
- **`eval_guard` ordering comparators (Lt/Gt/Le/Ge) clone per side per row.**
  Each of `Lt`, `Gt`, `Le`, `Ge` calls `eval_expr` which returns an owned `Term`
  clone for each operand. On a large `select` over a table with many rows this
  is O(rows) allocations per comparator per row. Profile when select is
  benchmarked at Z4 (the criterion perf chunk); optimise if hot.
- **CATree backend**: requires per-key sharding + lock-free reads; v0.5
  optimisation once the concurrent scheduler and benchmarks surface contention.
  Decision at A3 chunk start: neither `crossbeam-skiplist` nor `parking_lot`
  is in workspace deps; the existing `std::sync::RwLock` over `BTreeMap` is
  functionally equivalent for `ordered_set` at v0.4 single-scheduler scale.
  The `read_concurrency`/`write_concurrency` flags are accepted and stored but
  have no structural shard effect until the concurrent scheduler lands.
- **Match-spec compiled-to-native**: v0.5 alongside Cranelift JIT.
- **`read_concurrency`/`write_concurrency` sharding**: accepted and stored;
  no shard split at v0.4. Engineering reason: shard implementation requires
  the v0.5 concurrent scheduler; shard-free is correct and sufficient for
  single-scheduler operation.
- **`decentralized_counters`**: counters scoped to multi-scheduler concurrency;
  v0.5+.
- **ETS-to-dets sync.** Not required until Mnesia support is targeted (v0.5+).
- **Multi-tenant ETS quotas (per-tenant table limits, reduction budgets).** v0.5+
  per the multi-tenant security roadmap; single-tenant trust model at v0.4.
- **Full `#[bif]` macro decoration for `ets:*/N`**: the A5 fix-pass wired the
  regular + 2 HO ETS BIFs via `EtsBifTable` / `EtsHoBifTable` in the
  `ProcessBifCtx` fallback chain (not via the `#[bif]` macro); B5 added 4 more
  regular BIFs (`select/3`, `select/1`, `select_delete/2`, `match_delete/2`)
  the same way, for 26 regular + 2 HO. Full `#[bif]` macro rewrite deferred to
  v0.5 alongside the macro extension for context-bearing BIFs
  (`#[bif(wants_ets = true)]`). The wired dispatch is sufficient for acceptance.
- **Guard expression error model (fail-the-clause vs nil-substitute).**
  `eval_expr` returns `Repr::Nil` for an out-of-range or non-tuple `{element,
  N, E}` instead of failing the guard clause. OTP fails the clause and so
  excludes the row; DREAM substitutes nil, which usually -- but not always --
  coincides with exclusion. Related: `{element, 0, _}` and negative indices
  flow through `wrapping_sub(1)` into a huge `usize`, again yielding `Nil`
  rather than OTP's `badarg`. The matching latent trap is in `eval_guard`: its
  signature is `Option<bool>` but every arm returns `Some`, so the `None`
  (clause-fails) path is dead today. Both gaps need real error propagation
  (`Result` threaded through `eval_expr`/`eval_guard`) and land together with
  the deferred full-guard-language work; they only bite once fallible guard
  BIFs exist. Engineering reason: the Tracker/PubSub specs never hit these
  edges, and adding speculative error plumbing before the guard evaluator is
  built out is premature.
- **`is_map`/`is_map_key`/`map_size` guards absent from the `Guard` IR.**
  `ms_transform` allows them, but Phoenix.Tracker / Phoenix.PubSub do not emit
  them, so they are not in the `Guard` enum. Land them with the full
  guard-language buildout. Engineering reason: no current internal consumer
  emits map guards; adding the IR variants ahead of a consumer is a
  single-user-abstraction costume.
- **`parse_dollar_var` accepts arbitrarily large `$N` variable indices
  (G1 de-risk).** OTP caps match-spec variable indices at `$255`; DREAM allocates
  a per-object `Vec` sized to the largest `$N` seen, so a pathological spec with
  a huge index would allocate unbounded memory in a single match-spec compile.
  Engineering reason: a single-tenant node only receives match-specs from its own
  BEAM code; the Tracker/PubSub specs are small and well-formed. Multi-tenant
  hardening (per-tenant quotas, match-spec size caps) is the v0.5+ roadmap item
  that addresses this class of per-object allocation risk.

## Definition of done

- [x] Four table types functional with correct OTP access semantics.
- [x] Core BIF set implemented and passing the differential oracle (26 regular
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
      `Term::cmp_equiv_eq`; `=:=` uses `Term`'s `PartialEq`. Ordering guards
      use BEAM total term order (`Term`'s `Ord`), verified to match.
- [x] `is_integer`/`is_number` guards match stored bignums. Under DREAM's
      eager-demote invariant `Repr::BigInt` only holds out-of-i64-range values,
      so both guard arms include `Repr::BigInt`; previously a stored `1 bsl 65`
      returned `false` (silent BEAM divergence). Verified live vs OTP 28.3.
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

## Performance budget

- **Lookup (`set`)**: O(1) amortised via `HashMap`; must match C BEAM within
  2x on a 100k-row table.
- **Lookup (`ordered_set`)**: O(log n) via BTreeMap.
- **`ets:select` with match-spec**: O(n * cost-per-row); measure against C BEAM
  on a 10k-row filtered scan.
- **Benchmarks**: criterion harness at B-chunk; baseline vs. C BEAM.

## Test strategy

- **Differential oracle**: 61 entries in `tests/oracles/ets_oracle.toml` against
  OTP 28.3 (v0.3 core + v0.4 BIF surface + A3 bigint-counter arithmetic + B5
  Tracker `select`/`match` family + a match-spec correctness pass covering
  guard `==`/`=:=` arithmetic-vs-exact, cross-type term order, and strict
  expr position). The new correctness vectors are also live-verified by
  `gen-ets-oracle` spot-checks 10-12.
  Coverage: all 26 shipped BIF operations have at least one oracle entry; bag,
  ordered_set, set table types covered; error shapes for `badarg` covered.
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
  Unit tests in `src/table.rs` (21 tests) + `src/registry.rs` (48 tests) +
  `src/match_spec.rs` (33 tests) + `src/owner_exit.rs` (3 tests) = 105 unit tests.
  The match_spec suite grew at the type-test dedup pass (task #60): added
  `is_integer`/`is_number` BigInt coverage tests (the #57 regression guards)
  plus guard/BIF agreement tests for all type-test guard forms, on top of the
  match-spec correctness vectors.
- **Real fixtures**: OTP-behaviour and Phoenix.PubSub `.beam` files that use ETS
  (deferred to G1 acceptance chunk).

## Runtime stance

Sync core (table data structures, match-spec evaluator). Owner-exit signaling
interfaces with `dreamvm-process` via a hook trait. Layer-7 crate; may hold
`Arc<RwLock<Table>>` for concurrent access. No async at this layer per ADR 0002.

## Dependencies (v0.4)

- `dreamvm-term` (path dep) -- `Term` as keys and values.
- `dreamvm-process` (path dep) -- `Pid` type for ownership.
- `dreamvm-error` (path dep) -- `Exception` for BIF error conversion.
- `dreamvm-atom-table` (path dep) -- atom interning (used transitively).
- `dreamvm-bif-traits` (path dep) -- `BifProcess::apply_fun` for `foldl`/`foldr`.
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
  `EtsBifTable` (22 regular BIFs) and `EtsHoBifTable` (`foldl/3`, `foldr/3`)
  are wired in `dreamvm-sched::Scheduler` and dispatched via `ProcessBifCtx`.
  Interpreted bytecode calling `ets:new/2`, `ets:insert/2`, `ets:lookup/2`,
  etc. routes correctly. Full `#[bif]` macro rewrite deferred to v0.5.
