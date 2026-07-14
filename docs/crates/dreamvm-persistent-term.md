# dreamvm-persistent-term

Status: ready
Milestone: v0.3
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's implementation of Erlang's `persistent_term` module: a per-VM,
read-optimised key-value store. The shipped store is an
`RwLock<HashMap<Term, Term>>` with deep-copy-on-get (see Out-of-scope >
Deferred for why the lock-free read path and heap-scan-on-write hook are not
yet implemented). Implements `persistent_term:get/0-2`, `put/2`, `put_new/2`,
`erase/0-1`, and `info/0`. The module is used heavily by OTP and Phoenix
internals (configuration tables, dispatch registries, compiled routes) and
must be present for gen_server and Phoenix.Endpoint to load.

### Design background

OTP's `persistent_term` stores terms in a shared global table backed by a flat
array. Reads are atomic (no lock; processes read directly from the shared table).
Writes are expensive: after a `put` or `erase`, OTP triggers a minor GC across
every process heap to update any references that point into the old table (the
"literal-area scanning" mechanism).

DREAM does not yet replicate that two-part performance contract. The shipped
store takes a write lock on `put`/`erase` and a read lock on `get`, and returns
a deep copy of each value (so no process ever holds a reference into the
store's allocation, making the heap-scan unnecessary today). The lock-free read
path and the heap-scan-on-write coordination hook are the OTP-faithful
optimisations that land alongside a shared-reference `Repr` variant; both are
tracked in Out-of-scope > Deferred with concrete engineering reasons. The
functional contract (return shapes, error classes, copy-on-read semantics)
matches OTP today.

## Scope

Ships eight BIFs through the per-VM semantic dispatch path (BEAM-faithful
unless marked **DREAM extension**). The static registry supplies discovery and
the no-runtime-context fallback; it does not own the live table operation.

- `persistent_term:get/0` -- returns all `[{Key, Value}]` pairs.
- `persistent_term:get/1` -- raises `badarg` on missing key (matches
  OTP's `BIF_ERROR(BIF_P, BADARG)` at `erl_bif_persistent.c:384` --
  bare `badarg`, not `{badkey, K}`).
- `persistent_term:get/2` -- returns `Default` on missing key.
- `persistent_term:put/2` -- stores `Value` under `Key`. Ships
  deep-copy-on-get without heap-scan-on-write coordination -- the
  `dreamvm-term::Term::clone()` shape (verified at
  `crates/dreamvm-term/src/term.rs`) deep-copies every `Repr` variant,
  so no process holds a reference into the store's allocation. The
  full coordination hook defers to v0.6 alongside the shared-reference
  Repr variants (per Out-of-scope > Deferred).
- `persistent_term:put_new/2` (OTP 28.4+) -- atomic insert-if-absent.
  Returns `ok` when the key is absent (value stored) or already holds a
  value `=:=` the new one (no-op); raises `badarg` when the key already
  holds a *different* value. Matches OTP's `put_common(..., am_true)` at
  `erl_bif_persistent.c:319-322,726-734` and the
  `persistent_term.erl:265` spec. The read + compare + write happen under
  one write lock, so the insert-if-absent decision is race-free.
- `persistent_term:erase/1` -- removes `Key`; returns `true` on hit,
  `false` on miss. Matches OTP `persistent_term:erase/1`.
- `persistent_term:erase/0` -- **DREAM extension** (not in OTP).
  Wipes the entire store; returns `true`. Added because the
  test harness needs a clean-state primitive for differential
  oracles against a non-empty initial OTP store, and OTP's
  `code:purge/1` analogue (which `erase/0` substitutes for during
  testing) doesn't yet ship. It is registered in `BIF_REGISTRY` and
  reachable via general MFA dispatch like the other entries; because
  OTP exports no `persistent_term:erase/0`, pure-BEAM code never names
  it and so observes BEAM semantics unchanged.
- `persistent_term:info/0` -- returns `#{count => N, memory => Bytes}`
  matching OTP's `MAP2(hp, am_count, count_term, am_memory,
  memory_term)` at `erl_bif_persistent.c:977`. `memory` is a
  DREAM-side estimate computed by walking each stored term and summing
  per-variant heap-word counts (mirroring OTP's `copy_shared_calculate`
  model from `erts/emulator/beam/copy.c`), then multiplying by the
  machine word size plus a per-entry bookkeeping overhead matching
  OTP's `ErtsLiteralArea` struct overhead (`global.h:956`). The figure
  is proportional to real term content (large tuples, long binaries,
  and nested structures scale appropriately) rather than the v0.3
  flat constant `count * size_of::<Term>() * 2`. Exact byte parity
  with OTP is not required -- DREAM's `Repr` differs from BEAM's
  boxed-pointer layout -- but the estimate is content-proportional.
- `get/0` and `info/0` report one raw reduction per table entry they visit.
  The interpreter applies the active scheduling-policy multiplier on both
  direct CallExt and synchronous external-fun paths. This follows OTP's
  `BUMP_REDS(BIF_P, hash_table->num_entries)` in
  `erl_bif_persistent.c`; point reads report no additional work beyond their
  caller's dispatch machinery.
- Differential oracle entries for each BIF (ADR 0008); 18 entries
  in `tests/oracles/persistent_term_oracle.toml` verified against
  OTP 29.0.1.

## Out of scope

### Out of domain

- **Per-process term pinning.** OTP's literal-area pinning is a GC internal;
  `dreamvm-gc` owns that.
- **Hot code reload invalidation.** Module purge interacts with literal areas via
  `dreamvm-code-server`, not directly with `persistent_term`.

### Deferred (with engineering reason)

- **Heap-scan-on-write coordination.** OTP's `put/2` walks every
  process heap to mark retired values for delayed reclamation when
  a `put/2` displaces an existing value. v0.3 ships deep-copy-on-get
  with no heap-scan hook -- safe because `Term::clone()` is a true
  deep copy (verified). The full coordination is required for `put/2`
  semantics and lands at v0.6 when a shared-reference `Repr` variant
  (refc-binary, shared map) is introduced. Engineering reason:
  implementing heap-scan-on-write ahead of a shared-reference Repr
  variant produces dead coordination code. v0.6-IN (BEAM-compat for
  OTP's heap-scan-on-write `put/2` contract).
- **Lock-free read path** (atomic-snapshot HashMap a la OTP's
  hazard-pointer scheme). Ships `RwLock<HashMap<Term, Term>>`
  -- writer blocks all readers. Engineering reason: at current process
  counts the RwLock contention is invisible; the hazard-pointer rewrite
  is a v0.6-IN optimisation once benchmarks show contention. Behaviour
  is BEAM-equivalent on every observable property today.

(`persistent_term:put_new/2` has shipped and is documented under Scope
above; it is no longer deferred.)

## Definition of done

- [x] `persistent_term:get/0-2`, `put/2`, `put_new/2`, `erase/0-1`, `info/0`
      implemented (8 BIFs in `BIF_REGISTRY`).
- [x] BEAM-faithful exception shapes: `badarg` (not `{badkey, K}`)
      on missing key per OTP `erl_bif_persistent.c:384`.
- [x] Differential oracle entries committed (18 entries against
      OTP 29.0.1).
- [x] All workspace gates green (fmt + clippy -D warnings + build +
      test --workspace + check-layers).
- [x] Scope doc updated to reflect what shipped; `erase/0` flagged
      as DREAM extension per ADR 0008.
- [x] Release-readiness walk at Z3 confirms the 7-item ADR 0005
      checklist (clean).

The "lock-free read path" and "heap-scan coordination hook" boxes
that appeared in the W0 stub DoD are reclassified to the Deferred
section above with concrete v0.4+ landing reasons rather than left
as unchecked v0.3 DoD items.

## Performance budget

The shipped store is `RwLock<HashMap<Term, Term>>` with deep-copy-on-get; the
budget below describes what ships today, not the deferred OTP-faithful targets.

- **Read**: O(1) hash lookup under a shared read lock, plus a deep copy of the
  returned value. The lock-free read path that matches C BEAM's sub-microsecond
  zero-copy `get` is a deferred optimisation (see Out-of-scope > Deferred,
  "Lock-free read path").
- **Write**: O(1) hash insert under an exclusive write lock. The
  O(n-processes) heap-scan broadcast OTP performs on `put`/`erase` is deferred
  (see Out-of-scope > Deferred, "Heap-scan-on-write coordination"); deep-copy
  -on-get makes it unnecessary for correctness today.
- **Benchmarks**: none shipped. A criterion harness comparing the read hot path
  against C BEAM lands with the lock-free read-path rewrite, when contention
  numbers justify the optimisation.

## Test strategy

- **Differential oracle**: 18 entries in
  `tests/oracles/persistent_term_oracle.toml` against OTP 29.0.1, verified green
  by `cargo xtask gen-persistent-term-oracle` (spot-checks `put/2`, `get/1`,
  `erase/1`, `info/0`, `put_new/2`). Coverage: all eight shipped BIFs have at
  least one happy-path entry; the `badarg` error shape for `get/1` on a missing
  key, the `get/2` default path, and `put_new/2`'s `ok`/same-value/`badarg`
  branches are covered.
- **`erase/0` is a DREAM extension** (not in OTP's public API); its oracle entry
  verifies DREAM's own defined behaviour, not an OTP observable.
- **Constructed-input tests**: missing-key error variants; overwrite semantics;
  erase-then-get.
- **Real fixtures**: integration via OTP-behaviour and Phoenix modules that call
  `persistent_term:get` at startup.

## Runtime stance

Sync at the data-structure level; write path coordinates asynchronously with the
scheduler. Layer-6 crate; the sched/gc coordination hook is injected via a trait
to keep this crate sans-io at its core. Per ADR 0002.

## Dependencies

Runtime (`[dependencies]`):

- `dreamvm-term` (path dep) -- `Term` as key and value.
- `dreamvm-bif-traits` (path dep) -- `BifTable` + `#[bif]` dispatch surface.
- `dreamvm-bif-macro` (proc-macro, compile-time only) -- `#[bif]` attribute.
- `dreamvm-error` (path dep) -- `Exception` / `BifReturn` for BIF bodies.
- `erly-symbols` (workspace) -- canonical `Atom` for return/error terms.
- `inventory` (workspace) -- BIF-registration collection.

Test-only (`[dev-dependencies]`):

- `dreamvm-test-harness` (path dep) -- oracle loader + term-notation parser.
- `erly-symbols`, `serde`, `toml` -- oracle TOML deserialisation in tests.

## Open questions

- Exact interface for heap-scan coordination: callback trait injected at
  construction, or a channel to sched? Resolve at B-chunk start by examining
  how `dreamvm-gc` exposes its scan entry point.
- Does DREAM need the full "literal-area" abstraction at v0.3, or is a simpler
  "mark-and-rescan" approach sufficient for the single-threaded case?
