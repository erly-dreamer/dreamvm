# dreamvm-ets

Status: not started
Milestone: v0.3
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's implementation of Erlang Term Storage (ETS): an in-memory database of
`Term`-keyed tables scoped to the VM node. Provides the four OTP logical table
types (`set`, `ordered_set`, `bag`, `duplicate_bag`) backed by a `HashMap` for
`set`/`bag`/`duplicate_bag` and an AVL tree for `ordered_set`. Each table carries
a table-level readers-writer lock. Also implements the match-spec compiler (the
`ets:match_spec_compile/1` BIF and its evaluation engine), the heir/give_away
protocol (ownership transfer on process exit), and owner-exit signaling. ETS is
required for OTP's gen_server (often used for state), Mnesia, and Phoenix
(PubSub internal tables).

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
- Backends: `HashMap<Term, Vec<Term>>` for set/bag/duplicate_bag; BTreeMap for
  `ordered_set`.
- Table-level `RwLock` for concurrent read access.
- Core BIFs: `ets:new/2`, `ets:insert/2`, `ets:lookup/2`, `ets:delete/1-2`,
  `ets:match/2-3`, `ets:select/2-3`, `ets:tab2list/1`, `ets:info/1-2`,
  `ets:member/2`, `ets:update_element/3`, `ets:update_counter/3-4`.
- Match-spec compiler and evaluator for `ets:select/2`.
- Owner-exit signaling: table deleted or transferred to heir on owner process exit.
- Heir/give_away protocol: `ets:give_away/3`.
- Differential oracle entries for each BIF (ADR 0008).

## Out of scope

### Out of domain

- **Mnesia.** Mnesia is a separate OTP application that wraps ETS and dets; it
  is out of DREAM's direct scope at v0.3.
- **`dets` (disk ETS).** Persistent disk-backed tables are a separate concern
  from in-memory ETS.

### Deferred (with engineering reason)

- **Full match-spec guard language.** v0.3 implements the subset used by
  `ets:select` in Phoenix.PubSub tables. The full OTP guard language (all
  `is_*/1` guards, arithmetic guards) defers to v0.4. Engineering reason:
  implement what the acceptance test exercises; validate the design before
  building out the full evaluator.
- **ETS-to-dets sync.** Not required until Mnesia support is targeted (v0.4+).
- **Multi-tenant ETS quotas (per-tenant table limits, reduction budgets).** v0.5+
  per the multi-tenant security roadmap; single-tenant trust model at v0.3.

## Definition of done

- [ ] Four table types functional with correct OTP access semantics.
- [ ] Core BIF set implemented and passing the differential oracle.
- [ ] Match-spec compiler and evaluator for `ets:select/2`.
- [ ] Heir/give_away protocol and owner-exit signaling.
- [ ] Table-level RwLock.
- [ ] Scope doc at `Status: ready` with release-readiness checklist clean.
- [ ] All workspace gates green.
- [ ] Oracle entries committed.

## Performance budget

- **Lookup (`set`)**: O(1) amortised via `HashMap`; must match C BEAM within
  2x on a 100k-row table.
- **Lookup (`ordered_set`)**: O(log n) via BTreeMap.
- **`ets:select` with match-spec**: O(n * cost-per-row); measure against C BEAM
  on a 10k-row filtered scan.
- **Benchmarks**: criterion harness at B-chunk; baseline vs. C BEAM.

## Test strategy

- **Differential oracle**: BIF return values and error semantics against pinned OTP.
- **Constructed-input tests**: access-control violations; missing-table errors;
  heir protocol state transitions.
- **Real fixtures**: OTP-behaviour and Phoenix.PubSub `.beam` files that use ETS.

## Runtime stance

Sync core (table data structures, match-spec evaluator). Owner-exit signaling
interfaces with `dreamvm-process` via a hook trait. Layer-7 crate; may hold
`Arc<RwLock<Table>>` for concurrent access. No async at this layer per ADR 0002.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term` as keys and values.
- `dreamvm-process` (path dep) -- owner-exit hook; `Pid` type for ownership.
- `dreamvm-bif-traits` (path dep) -- `BifTable` + `#[bif]` dispatch.
- `dreamvm-bif-macro` (proc-macro, compile-time only) -- `#[bif]` attribute.

## Open questions

- Does `ordered_set` use `BTreeMap<Term, Vec<Term>>` or a custom AVL tree?
  OTP uses a custom AVL; Rust's `BTreeMap` is a B-tree. For v0.3 correctness,
  `BTreeMap` is acceptable if `Term: Ord` is correctly implemented. Evaluate
  at B-chunk start.
- How does owner-exit signaling reach this crate? Push a hook into `dreamvm-process`
  at table-creation time, or have the process notify a registry? Design with
  `dreamvm-process` at B-chunk.
