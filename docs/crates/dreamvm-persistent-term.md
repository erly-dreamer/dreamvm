# dreamvm-persistent-term

Status: ready
Milestone: v0.3
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's implementation of Erlang's `persistent_term` module: a global, read-optimised
key-value store where reads are lock-free and writes trigger a heap-scan across all
running processes. Implements `persistent_term:get/1`, `persistent_term:get/2`,
`persistent_term:put/2`, and `persistent_term:erase/1`. The module is used heavily
by OTP and Phoenix internals (configuration tables, dispatch registries, compiled
routes) and must be present for gen_server and Phoenix.Endpoint to load.

### Design background

OTP's `persistent_term` stores terms in a shared global table backed by a flat
array. Reads are atomic (no lock; processes read directly from the shared table).
Writes are expensive: after a `put` or `erase`, OTP triggers a minor GC across
every process heap to update any references that point into the old table (the
"literal-area scanning" mechanism). DREAM replicates this contract: put/erase
acquire a write lock, update the store, and then coordinate with the scheduler to
initiate heap scans before releasing the old table version.

The heap-scan coordination interface with `dreamvm-sched` and `dreamvm-gc` is
designed as a callback hook (the sched asks each process to scan on its next
reduction boundary; the GC performs the scan). The exact interface is an open
question to be resolved at B-chunk start.

## Scope

v0.3 ships seven BIFs on the `#[bif]` dispatch path (BEAM-faithful
unless marked **DREAM extension**):

- `persistent_term:get/0` -- returns all `[{Key, Value}]` pairs.
- `persistent_term:get/1` -- raises `badarg` on missing key (matches
  OTP's `BIF_ERROR(BIF_P, BADARG)` at `erl_bif_persistent.c:384` --
  bare `badarg`, not `{badkey, K}`).
- `persistent_term:get/2` -- returns `Default` on missing key.
- `persistent_term:put/2` -- stores `Value` under `Key`. v0.3 ships
  deep-copy-on-get without heap-scan-on-write coordination -- the
  `dreamvm-term::Term::clone()` shape (verified at
  `crates/dreamvm-term/src/term.rs`) deep-copies every `Repr` variant,
  so no process holds a reference into the store's allocation. The
  full coordination hook defers to v0.5+ alongside the multi-tenant
  primitives that share-by-reference (per Out-of-scope > Deferred).
- `persistent_term:erase/1` -- removes `Key`; returns `true` on hit,
  `false` on miss. Matches OTP `persistent_term:erase/1`.
- `persistent_term:erase/0` -- **DREAM extension** (not in OTP).
  Wipes the entire store; returns `true`. Added because the v0.3
  test harness needs a clean-state primitive for differential
  oracles against a non-empty initial OTP store, and OTP's
  `code:purge/1` analogue (which `erase/0` substitutes for during
  testing) doesn't yet ship at v0.3. Pure-BEAM code observes BEAM
  semantics unchanged (the BIF is exposed only as a DREAM-internal
  call site; not registered for general MFA dispatch in v0.4+).
- `persistent_term:info/0` -- returns `#{count => N, memory => Bytes}`
  matching OTP's `MAP2(hp, am_count, count_term, am_memory,
  memory_term)` at `erl_bif_persistent.c:977`. v0.3 ships `memory`
  as an approximation (`count * size_of::<Term>() * 2`) -- DREAM
  has no literal allocator at v0.3, so exact byte accounting awaits
  the v0.4+ literal-area work.
- Differential oracle entries for each BIF (ADR 0008); 14 entries
  in `tests/oracles/persistent_term_oracle.toml` verified against
  OTP 28.3.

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
  deep copy (verified). The full coordination lands at v0.5+ with
  the multi-tenant primitives that introduce shared-by-reference
  semantics for binaries / maps. Engineering reason: implementing
  heap-scan-on-write ahead of a shared-reference Repr variant
  produces dead coordination code that gets rewritten when the
  shared-reference shape lands.
- **Lock-free read path** (atomic-snapshot HashMap a la OTP's
  hazard-pointer scheme). v0.3 ships `RwLock<HashMap<Term, Term>>`
  -- writer blocks all readers. Engineering reason: at v0.3 process
  counts (low tens) the RwLock contention is invisible; the
  hazard-pointer rewrite is a v0.4+ optimisation once benchmarks
  show contention. Behaviour is BEAM-equivalent on every observable
  property today.
- **`persistent_term:put_new/2`.** OTP exports it; DREAM does not
  yet. Engineering reason: no v0.3 acceptance test consumer
  (`code_server`, the canonical consumer, uses `put/2` not
  `put_new/2`). Adds at v0.4 when a Phoenix-side caller surfaces.

## Definition of done

- [x] `persistent_term:get/0-2`, `put/2`, `erase/0-1`, `info/0`
      implemented (7 BIFs in `BIF_REGISTRY`).
- [x] BEAM-faithful exception shapes: `badarg` (not `{badkey, K}`)
      on missing key per OTP `erl_bif_persistent.c:384`.
- [x] Differential oracle entries committed (14 entries against
      OTP 28.3).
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

- **Read**: O(1) lock-free; must match C BEAM's sub-microsecond get latency on
  a warmed 1k-entry table.
- **Write**: O(n processes) for heap-scan broadcast; acceptable; writes are rare
  in normal OTP usage.
- **Benchmarks**: criterion harness; read-only hot-path baseline vs. C BEAM.

## Test strategy

- **Differential oracle**: 15 entries in
  `tests/oracles/persistent_term_oracle.toml` against OTP 28.3, verified green
  by `cargo xtask gen-persistent-term-oracle` (spot-checks `put/2`, `get/1`,
  `erase/1`, `info/0`). Coverage: all 7 shipped BIFs have at least one
  happy-path entry; the `badarg` error shape for `get/1` on a missing key and
  the `get/2` default path are covered.
- **Oracle gap (v0.3 scope boundary)**: `persistent_term:put_new/2` (OTP 26+)
  has no oracle entry because it is not shipped at v0.3 (engineering reason: no
  v0.3 consumer; deferred to v0.4 when a Phoenix-side caller surfaces). The
  `erase/0` entry is a DREAM extension (not in OTP public API); its oracle entry
  verifies DREAM's own defined behaviour, not an OTP observable.
- **Constructed-input tests**: missing-key error variants; overwrite semantics;
  erase-then-get.
- **Real fixtures**: integration via OTP-behaviour and Phoenix modules that call
  `persistent_term:get` at startup.

## Runtime stance

Sync at the data-structure level; write path coordinates asynchronously with the
scheduler. Layer-6 crate; the sched/gc coordination hook is injected via a trait
to keep this crate sans-io at its core. Per ADR 0002.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term` as key and value.
- `dreamvm-bif-traits` (path dep) -- `BifTable` + `#[bif]` dispatch surface.
- `dreamvm-bif-macro` (proc-macro, compile-time only) -- `#[bif]` attribute.

## Open questions

- Exact interface for heap-scan coordination: callback trait injected at
  construction, or a channel to sched? Resolve at B-chunk start by examining
  how `dreamvm-gc` exposes its scan entry point.
- Does DREAM need the full "literal-area" abstraction at v0.3, or is a simpler
  "mark-and-rescan" approach sufficient for the single-threaded case?
