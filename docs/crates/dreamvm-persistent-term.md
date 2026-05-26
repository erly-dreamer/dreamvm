# dreamvm-persistent-term

Status: not started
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

- `persistent_term:get/1` -- raises `{badarg, Key}` on missing key (BEAM semantics).
- `persistent_term:get/2` -- returns `Default` on missing key.
- `persistent_term:put/2` -- stores `Value` under `Key`; triggers heap-scan coordination.
- `persistent_term:erase/1` -- removes `Key`; triggers heap-scan coordination.
- `persistent_term:get/0` -- returns all `[{Key, Value}]` pairs.
- Lock-free read path (atomic snapshot of current table generation).
- Write path with heap-scan coordination hook (interface defined at B-chunk).
- Differential oracle entries for each BIF (ADR 0008).

## Out of scope

### Out of domain

- **Per-process term pinning.** OTP's literal-area pinning is a GC internal;
  `dreamvm-gc` owns that.
- **Hot code reload invalidation.** Module purge interacts with literal areas via
  `dreamvm-code-server`, not directly with `persistent_term`.

### Deferred (with engineering reason)

- **Full heap-scan coordination across all processes.** v0.3 implements the
  coordination protocol at a basic level (single-threaded safe); full multi-process
  parallel scan defers to v0.4. Engineering reason: the multi-process parallel GC
  trigger requires the v0.3 scheduler growth (multi-pool) to be stable before the
  scan broadcast can be safely issued to all pools.

## Definition of done

- [ ] `persistent_term:get/1-2`, `put/2`, `erase/1`, `get/0` implemented.
- [ ] Lock-free read path.
- [ ] Write-path heap-scan coordination hook wired to sched/gc.
- [ ] BEAM-faithful `{badarg, Key}` on missing key.
- [ ] Differential oracle entries committed.
- [ ] Scope doc at `Status: ready` with release-readiness checklist clean.
- [ ] All workspace gates green.

## Performance budget

- **Read**: O(1) lock-free; must match C BEAM's sub-microsecond get latency on
  a warmed 1k-entry table.
- **Write**: O(n processes) for heap-scan broadcast; acceptable; writes are rare
  in normal OTP usage.
- **Benchmarks**: criterion harness; read-only hot-path baseline vs. C BEAM.

## Test strategy

- **Differential oracle**: each BIF's return value and error semantics verified
  against pinned OTP (ADR 0008).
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
