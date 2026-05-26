# dreamvm-ets

Status: ready
Milestone: v0.3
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
- Core BIFs shipped (20):
  - `ets:new/2` -- table creation with full option parsing
    (`parse_table_options` is a public export for BIF dispatch callers).
  - `ets:insert/2` -- single tuple or list of tuples.
  - `ets:lookup/2` -- returns BEAM list of matching objects.
  - `ets:lookup_element/3` -- 1-based element extraction.
  - `ets:member/2` -- key membership test.
  - `ets:delete/1` -- destroy table.
  - `ets:delete/2` -- delete all objects by key.
  - `ets:delete_object/2` -- delete specific object.
  - `ets:first/1`, `ets:next/2`, `ets:last/1`, `ets:prev/2` -- iteration.
  - `ets:tab2list/1` -- all objects as BEAM list.
  - `ets:info/1`, `ets:info/2` -- table introspection.
  - `ets:select/2` -- match-spec query (compiler + interpreter wired).
  - `ets:match/2` -- pattern match returning binding lists.
  - `ets:match_object/2` -- pattern match returning full objects.
  - `ets:give_away/3` -- ownership transfer; returns ETS-TRANSFER message.
  - `handle_owner_exit` -- owner-exit signaling; destroy or transfer to heir.
- Match-spec compiler and evaluator for `ets:select/2` (wired; not a stub).
  Supported guard set: `==`, `/=`, `=:=`, `=/=`, `<`, `>`, `=<`, `>=`,
  `is_integer`, `is_atom`, `is_float`, `is_list`, `is_tuple`, `is_binary`,
  `is_pid`, `is_number`, `not`, `and`, `or`. Head patterns: wildcard `_`,
  variable `$N`, literal, tuple.
- Owner-exit signaling: `EtsRegistry::handle_owner_exit` destroys or transfers
  tables owned by an exiting process. `EtsOwnerExitHook` carries the PID;
  scheduler drives the call site.
- Heir/give_away protocol: `give_away/3` returns the ETS-TRANSFER 4-tuple for
  the scheduler to deliver; `{heir, Pid, Data}` option handled on owner exit.
- **BIF dispatch note**: The registry surface (`pub fn` methods on `EtsRegistry`)
  is the implementation layer. `#[bif]` shims bridging `ets:*/N` MFAs to
  `EtsRegistry` methods land in a follow-up chunk per ADR 0003. ADR 0003 names
  `#[bif]` the canonical BIF surface from v0.2 onward; the shims are not part
  of this crate's scope but are required before the VM can call ETS from
  interpreted Erlang code.
- Differential oracle entries in `tests/oracles/ets_oracle.toml` (26 entries)
  and `tests/oracle.rs` (26 tests, all green).

## Out of scope

### Out of domain

- **Mnesia.** Mnesia is a separate OTP application that wraps ETS and dets; it
  is out of DREAM's direct scope at v0.3.
- **`dets` (disk ETS).** Persistent disk-backed tables are a separate concern
  from in-memory ETS.

### Deferred (with engineering reason)

- **`ets:update_element/3`, `ets:update_counter/3-4`**: in-place element and
  counter update BIFs. Deferred to v0.4: requires atomic read-modify-write on
  the table entry, which interacts with the v0.4 per-shard locking design.
  The current table-level `RwLock` would make a safe implementation possible
  but the semantics of counter wrapping (`{wrap, Limit}` and
  `{wrap, Min, Max}`) add surface area not required for gen_server or
  Phoenix.PubSub at v0.3.
- **`ets:lookup_element/4`** (the 4-arity form with a `Default` argument):
  introduced in OTP 26. Deferred to v0.4 alongside the option-tuple parse
  extension. `lookup_element/3` is shipped.
- **`ets:foldl/3`, `ets:foldr/3`**: fun-invocation surface not available at
  layer 7 without circular dependency into the interpreter; same engineering
  reason as lists/maps higher-order deferrals. Deferred to v0.4.
- **Full match-spec guard language.** v0.3 implements the subset used by
  `ets:select` in Phoenix.PubSub tables. The full OTP guard language (arithmetic
  guards `+/2`, `element/2` inside guards, `orelse`/`andalso` with side
  effects) defers to v0.4 alongside the full DMC opcode set. Engineering reason:
  implement what the acceptance test exercises; validate the design before
  building out the full evaluator.
- **CATree backend**: requires per-key sharding + lock-free reads; v0.4
  optimisation once benchmarks surface contention.
- **Match-spec compiled-to-native**: v0.4 alongside Cranelift JIT.
- **`read_concurrency`/`write_concurrency` sharding**: accepted and stored;
  no shard split at v0.3. Engineering reason: shard implementation requires
  v0.4 concurrent scheduler.
- **`decentralized_counters`**: counters scoped to multi-scheduler concurrency;
  v0.4+.
- **ETS-to-dets sync.** Not required until Mnesia support is targeted (v0.4+).
- **Multi-tenant ETS quotas (per-tenant table limits, reduction budgets).** v0.5+
  per the multi-tenant security roadmap; single-tenant trust model at v0.3.

## Definition of done

- [x] Four table types functional with correct OTP access semantics.
- [x] Core BIF set implemented and passing the differential oracle (21 BIFs;
      26 oracle entries; all tests green).
- [x] Match-spec compiler and evaluator for `ets:select/2` (wired, not a stub).
- [x] Heir/give_away protocol and owner-exit signaling.
- [x] Table-level RwLock.
- [x] Scope doc at `Status: ready` with release-readiness checklist clean.
- [x] All workspace gates green (fmt-check + clippy + build + test + check-layers).
- [x] Oracle entries committed (`tests/oracles/ets_oracle.toml`).
- [ ] `ets:update_element/3`, `ets:update_counter/3-4` -- deferred to v0.4
      (see Deferred section).
- [ ] `ets:lookup_element/4` -- deferred to v0.4 (see Deferred section).
- [ ] `ets:foldl/3`, `ets:foldr/3` -- deferred to v0.4 (see Deferred section).

## Performance budget

- **Lookup (`set`)**: O(1) amortised via `HashMap`; must match C BEAM within
  2x on a 100k-row table.
- **Lookup (`ordered_set`)**: O(log n) via BTreeMap.
- **`ets:select` with match-spec**: O(n * cost-per-row); measure against C BEAM
  on a 10k-row filtered scan.
- **Benchmarks**: criterion harness at B-chunk; baseline vs. C BEAM.

## Test strategy

- **Differential oracle**: 26 entries in `tests/oracles/ets_oracle.toml` against
  OTP 28.3, verified green by `cargo xtask gen-ets-oracle` (5 spot-checks:
  `member/2` on fresh table, `insert/lookup` roundtrip, `ordered_set first/1`,
  bag multi-entry, `select/2` with guard filter). Coverage: all 20 shipped BIF
  operations have at least one oracle entry; bag, ordered_set, set table types
  covered; error shapes for `badarg` on non-tuple insert and delete of
  non-existent table covered.
- **Oracle gap (v0.3 scope boundary)**: `ets:update_element/3`,
  `ets:update_counter/3-4`, `ets:lookup_element/4`, `ets:foldl/3`, and
  `ets:foldr/3` have no oracle entries because they are not shipped at v0.3
  (engineering reasons documented in the Deferred section; counter semantics,
  option-tuple parse extension, and fun-invocation surface). Oracle entries land
  with the implementations at v0.4.
- **Constructed-input tests**: access-control violations; missing-table errors;
  heir protocol state transitions; all four table types; match-spec guard forms.
  Unit tests in `src/table.rs` (21 tests) + `src/registry.rs` (29 tests) +
  `src/match_spec.rs` (19 tests) + `src/owner_exit.rs` (3 tests) = 72 unit tests.
- **Real fixtures**: OTP-behaviour and Phoenix.PubSub `.beam` files that use ETS
  (deferred to G1 acceptance chunk).

## Runtime stance

Sync core (table data structures, match-spec evaluator). Owner-exit signaling
interfaces with `dreamvm-process` via a hook trait. Layer-7 crate; may hold
`Arc<RwLock<Table>>` for concurrent access. No async at this layer per ADR 0002.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term` as keys and values.
- `dreamvm-process` (path dep) -- `Pid` type for ownership.
- `dreamvm-error` (path dep) -- `Exception` for BIF error conversion.
- `dreamvm-atom-table` (path dep) -- atom interning (used transitively).
- `erly-symbols` (workspace) -- `Atom`, `Pid` identity types.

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
- **`#[bif]` dispatch shims for `ets:*/N` MFAs** (cross-ref to the
  scope-doc note above). The `EtsRegistry` API exists but no
  `ets:*/N` MFA dispatch entries are registered in
  `dreamvm-bif-erlang`'s BIF table -- interpreted bytecode that
  calls `ets:new/2` would fail with `undef`. Z2 P2 (Phoenix-
  readiness persona) flagged this as a critical gap for
  Phoenix-readiness testing. v0.4 coordinated chunk: ship the
  ets:* / persistent_term:* / code:* shim BIF set.
