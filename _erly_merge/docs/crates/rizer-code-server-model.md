# rizer-code-server-model

Status: ready
Release: v0.1
Layer: 5 (see xtask layer map; depends on `rizer-symbols`)

## What this crate is

A static, sans-io model of the BEAM code server's loading,
purging, and aging rules. Input is a `Snapshot` value
describing what is loaded in some Erlang node: which modules,
which versions are current, which are old, which processes
are holding old-code references. Output is a typed verdict
on what would happen if we performed an operation (`load`,
`purge`, `soft_purge`, `delete`) against that state.

The crate decides nothing about whether an operation is *wise*
under a given upgrade plan -- that is `rizer-hcr-safety`'s
policy. It models the runtime rules: how many module versions
can exist at once, what triggers an automatic purge, who gets
killed when a brutal purge runs, when a soft purge fails. The
analyzer one layer up combines these rules with diff data and
upgrade intent to reach safety verdicts.

This is the first crate of phase 7 (HCR safety primitives
consumer). The forcing function is `rizer-hcr-safety` (next),
which reaches for this model when it needs to answer "if we
load this new module while these processes hold references to
the old one, what happens?". Without this model, that question
would either require shelling out to a live Erlang node (which
the project explicitly declines per stewardship) or re-deriving
the runtime rules ad-hoc inside `rizer-hcr-safety` (which would
duplicate logic across the two phase-7 crates).

Reference: `lib/kernel/src/code_server.erl` (the canonical
implementation), `lib/kernel/src/code.erl` (the public-facing
API: `code:load_file/1`, `code:purge/1`, `code:soft_purge/1`,
`code:delete/1`, `erlang:check_old_code/1`,
`erlang:check_process_code/2,3`), `erts/doc/guides/code.md`
(the design-principles description), and the relevant sections
of the OTP system documentation on hot code reload.

This crate is **not** a wire format or protocol crate; ADR 0008
does not apply. Its inputs are constructed in-process (either
hand-built test cases or a Snapshot derived by
`rizer-hcr-safety` from `rizer-cluster` data). The
correctness contract is "the model's transitions match the
documented OTP code-server rules"; the test discipline is
property tests over the rules plus per-rule unit tests.

## Scope

A single crate exposing a typed `Snapshot` value, per-module
state types, four pure-function operations (`would_load`,
`would_purge`, `would_soft_purge`, `would_delete`), and
predicate queries the analyzer uses (`is_safe_to_load`,
`processes_holding_old`, `versions_present`).

The model is **immutable**: every operation returns a new
`Snapshot` rather than mutating in place. This matches how
`rizer-hcr-safety` will use it (exploring "what would happen if
...?") and makes the crate trivially `Send + Sync + 'static`.

### Snapshot shape

```text
pub struct Snapshot {
    pub modules: BTreeMap<Atom, ModuleState>,
}

pub struct ModuleState {
    /// The current loaded version of this module. `None` if the
    /// module is not loaded.
    ///
    /// Version is the value of the module's `-vsn(...)` attribute
    /// when present, or a synthetic identifier (e.g. an MD5 of the
    /// `Code` chunk) for modules that don't declare a `-vsn`.
    /// rizer-hcr-safety derives this; the model treats versions as
    /// opaque labels.
    pub current: Option<ModuleVersion>,

    /// The previous version, kept alive while at least one process
    /// is still executing it. `None` if nothing was previously
    /// loaded, or if the previous version has been purged.
    pub old: Option<ModuleVersion>,

    /// Pids holding a reference to the `old` version. Empty when
    /// `old` is `None`. Populated either by `rizer-cluster`
    /// snapshotting a real node or by hand-construction in tests.
    pub holders_of_old: BTreeSet<Pid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Ord, PartialOrd)]
pub struct ModuleVersion(pub String);
```

The `holders_of_old` set is the load-bearing piece: it captures
the runtime state that determines whether a `soft_purge` would
succeed or whether a `load_file` would auto-purge-and-kill
holders. The model does not generate this set; consumers (live
cluster snapshot via `rizer-cluster`, or hand-construction)
populate it.

### Operations

```text
/// Predict the outcome of loading new module bytes under auto-purge
/// semantics (matching `code:load_binary/3` or a force-load workflow).
/// `code:load_file/1` differs in that it returns `not_purged` when both
/// slots are full; consumers wanting strict load_file semantics should
/// call `would_load` only after verifying `is_safe_to_load` is true.
///
/// Returns the new snapshot plus a `LoadOutcome` describing what
/// happened.
pub fn would_load(
    snap: &Snapshot,
    module: &Atom,
    new_version: ModuleVersion,
) -> (Snapshot, LoadOutcome);

pub enum LoadOutcome {
    /// Module wasn't loaded; new version is now `current`.
    InitialLoad,

    /// Previous `current` became `old`. Covers the case where `current`
    /// was `Some` and no prior `old` existed.
    LoadedAfterShift,

    /// Previous `current` became `old`; the previous `old` was
    /// auto-purged. Any pids in `holders_of_old` (of the previous
    /// `old`) are listed as `killed`.
    LoadedWithAutoPurge { killed: BTreeSet<Pid> },

    /// The new version equals the current version. No state change;
    /// returned for analyzer convenience. Also returned under the
    /// label-as-identity simplification for the deleted-state same-label
    /// case (see "Model simplifications" below).
    AlreadyCurrent,

    /// Load attempted while the module is in the deleted state
    /// (`current=None, old=Some(_)`) with `holders_of_old` non-empty.
    /// `erlang:finish_loading/1` returns `{not_purged, [Mod]}` because the
    /// BEAM-level refcount on old code is non-zero (`code_server.erl:1348-1356`).
    /// The load fails; snapshot unchanged. When `holders_of_old` is empty the
    /// BEAM has cleaned up old code and the load proceeds as `InitialLoad`.
    NotPurged { holders: BTreeSet<Pid> },
}

/// Predict the outcome of `code:purge/1`.
pub fn would_purge(
    snap: &Snapshot,
    module: &Atom,
) -> (Snapshot, PurgeOutcome);

pub enum PurgeOutcome {
    /// `old` was present; it was removed. Holders, if any, were
    /// killed.
    Purged { killed: BTreeSet<Pid> },

    /// No `old` existed. Snapshot unchanged.
    NoOld,

    /// Module not loaded at all. Snapshot unchanged.
    NotLoaded,
}

/// Predict the outcome of `code:soft_purge/1`.
pub fn would_soft_purge(
    snap: &Snapshot,
    module: &Atom,
) -> (Snapshot, SoftPurgeOutcome);

pub enum SoftPurgeOutcome {
    /// Old removed; no holders existed.
    Purged,

    /// Old has holders; soft purge would refuse. Snapshot unchanged.
    BlockedByHolders { holders: BTreeSet<Pid> },

    /// No `old` existed. Snapshot unchanged.
    NoOld,

    /// Module not loaded at all. Snapshot unchanged.
    NotLoaded,
}

/// Predict the outcome of `code:delete/1` -- moves `current` to
/// `old` without loading a new version. Used to mark a module as
/// "going away" before the final purge.
pub fn would_delete(
    snap: &Snapshot,
    module: &Atom,
) -> (Snapshot, DeleteOutcome);

pub enum DeleteOutcome {
    /// `current` moved to `old`; module now has no current.
    Deleted,

    /// Already had an `old` *and* a `current`. `code:delete/1`
    /// fails in this state per OTP -- the previous `old` must be
    /// purged first. Snapshot unchanged; the analyzer routes this
    /// to a "must purge before delete" finding.
    BlockedByExistingOld,

    /// No `current` to delete. Snapshot unchanged.
    NoCurrent,
}
```

The state-machine rule the four operations enforce together:
**a module has at most two live versions at any time** -- a
current (the one new fully-qualified calls reach) and an old
(the one processes that haven't yet made an FQ call still
execute). Loading a third version triggers an automatic purge
of the existing old; this is the "auto-purge" behaviour OTP
documents and the source of `LoadedWithAutoPurge`.

### Model simplifications

**Label-as-identity contract.** `ModuleVersion` labels are treated
as object identity. The model treats two distinct OTP code objects
with the same label as indistinguishable. Consumers using
content-derived labels (e.g. MD5 of the `Code` chunk) avoid this
ambiguity by construction; consumers using user-supplied
`-vsn(...)` attributes accept the simplification.

This is why, when the module is in the deleted state
(`current=None, old=Some(v)`) and a new load arrives with the
same label `v`, `would_load` returns `AlreadyCurrent` rather than
attempting to put the same label in both slots (which would
violate the `CurrentEqualsOld` invariant). Under the label-as-
identity contract, loading "the same label" when it already
occupies the old slot is a no-op. Consumers that must distinguish
same-label reloads should soft-purge the old slot first, then load.

**Deleted-state load semantics.** When a module is in the deleted
state (`current=None, old=Some(_)`) and a new load arrives with a
*different* label, OTP's behaviour depends on the BEAM-level refcount
on old code (`code_server.erl:323-329`, `1348-1356`):

- `erlang:module_loaded(Mod)` returns false in the deleted state, so
  no auto-purge is triggered regardless of the purge flag. Both
  `code:load_binary/3` (Purge=true) and `code:load_file/1`
  (Purge=false) behave identically here.
- `erlang:finish_loading/1` then checks the BEAM-level refcount. If
  old code is still referenced (refcount > 0), it returns
  `{not_purged, [Mod]}` and the load fails. The model uses
  `holders_of_old` as the proxy for this refcount.

Consequently: `NotPurged` when `holders_of_old` is non-empty (load
fails, snapshot unchanged); `InitialLoad` when `holders_of_old` is
empty (BEAM has cleaned up old code, fresh load succeeds with
`current=Some(new), old=None`). The previously-modelled
`LoadedAlongsideOld` outcome (current=Some(new), old=Some(old) from
a delete+load sequence) is unreachable in real OTP: no code path in
`code_server.erl` produces that state from a delete followed by a
load.

### Predicate queries

```text
/// Is loading `new_version` of `module` safe under the current
/// snapshot? "Safe" here means:
/// - No automatic purge would occur (i.e. no pre-existing `old`),
///   OR the pre-existing `old` has no holders.
///
/// Returns `false` only when a load would kill running processes
/// via auto-purge. Callers wanting a richer answer use
/// [`would_load`] and inspect [`LoadOutcome`].
pub fn is_safe_to_load(
    snap: &Snapshot,
    module: &Atom,
) -> bool;

/// Pids currently holding old code for `module`. Empty if no old
/// version exists or no processes are holding it.
pub fn processes_holding_old(
    snap: &Snapshot,
    module: &Atom,
) -> BTreeSet<Pid>;

/// All currently-loaded module versions across the snapshot. Pairs
/// are `(module, version)` for each live version (current + old
/// if present). Useful for "what versions are in flight?" queries.
pub fn versions_present(snap: &Snapshot) -> BTreeSet<(Atom, ModuleVersion)>;

/// Analogue of `erlang:check_process_code/2`. Is `pid` executing
/// old code for `module` according to the snapshot's
/// `holders_of_old` field?
pub fn is_holding_old(snap: &Snapshot, pid: &Pid, module: &Atom) -> bool;
```

These are pure predicate accessors; they exist as named entries
because consumers ask these specific questions repeatedly and
naming them locks the contract.

### Error type

```text
pub enum CodeServerModelError {
    /// `holders_of_old` references a pid that has no matching
    /// `old` version (i.e. `old: None` but holders is non-empty).
    /// Detected at `Snapshot::validate` time.
    HoldersWithoutOld { module: Atom, holders: BTreeSet<Pid> },

    /// `current` and `old` carry the same version label. This
    /// is a constructor error -- a module's two live versions
    /// must be distinguishable. Detected at `Snapshot::validate`
    /// time.
    CurrentEqualsOld { module: Atom, version: ModuleVersion },
}
```

`Snapshot` exposes a `validate()` method that runs both
invariant checks. Hand-constructed snapshots in tests should
call this; snapshots derived by `rizer-cluster` from a live
node satisfy these invariants by construction.

## Out of scope

### Out of domain

- **Live code-server simulation.** This crate models the *rules*;
  it does not run a live BEAM. Consumers wanting to verify
  predictions against a real node connect via `rizer-cluster` /
  `rizer-erldist` and compare. That comparison logic lives in
  the consumer, not here.
- **`-on_load` callback execution.** OTP's on-load handlers run
  in a dedicated process during module load. The model knows
  on-load can fail-and-prevent-load (because the docs say so)
  but does not simulate the callback body. A failed on-load
  is exposed at the `LoadOutcome` level via a future
  `LoadFailed { reason: OnLoadFailed }` variant if a consumer
  needs it; v0.1 ships without on-load modelling.
- **Code path resolution.** `code:load_file/1` walks `code:get_path/0`
  to find the `.beam` file. Path resolution is an I/O concern
  and lives one layer up (the consumer that decided which beam
  to feed in).
- **Module version derivation from BEAM bytes.** Whether the
  `-vsn` attribute is present, what its value is, what the
  fallback synthetic identifier looks like -- all of that lives
  in `rizer-beam-format` (which exposes attributes) plus
  `rizer-hcr-safety` (which decides the synthetic-id strategy).
  `ModuleVersion` here is opaque.
- **Sticky directories.** OTP's sticky-directory mechanism
  prevents reloading kernel/stdlib modules. Static analysis
  doesn't need this -- the analyzer is reasoning about
  user-application upgrades, not core-OTP internals.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.
  No incremental-recomputation adapter at v0.1 (the
  workload is small enough that recomputation is fine).

### Must build before ready

(None outstanding.) `code:atomic_load/1` shipped as
`would_atomic_load(snap, &[(Atom, ModuleVersion)]) -> (Snapshot,
AtomicLoadOutcome)`. **Refinement to the original framing:** atomic_load
is *strict*, not auto-purging -- the underlying `erlang:finish_loading/1`
returns `{not_purged, Ms}` for any module whose old slot is still
occupied (`code_server.erl::do_finish_loading/2`), rather than purging
it. That is exactly the case `would_load` reports as
`LoadOutcome::LoadedWithAutoPurge`, so the operation runs `would_load`
per module and aborts the whole batch (`AtomicLoadOutcome::NotPurged`,
snapshot unchanged) if any module would auto-purge; otherwise it applies
all and reports per-module `LoadOutcome`s (never `LoadedWithAutoPurge` on
the success path). Failure conditions outside the version-slot model
(`sticky_directory`, `pending_on_load`, `badfile`) are not represented --
the same boundary `would_load` already draws.

### Deferred (with engineering reason)

- **Multi-node snapshot.** A real production cluster has many
  nodes, each with its own code server state. Tool-builder
  test: an HCR-safety analyzer wants to verify a release
  upgrade across N nodes simultaneously. Engineering reason:
  the per-node `Snapshot` shape composes (`BTreeMap<NodeName,
  Snapshot>` is the obvious extension), and the analyzer
  iterates per node. Multi-node modelling is a follow-on
  enhancement, not a v0.1 closure bullet.
- **`erlang:check_process_code/3` (with `RequestId`).** Out of
  domain (permanent). OTP-21+ added an asynchronous variant; this
  crate models the *synchronous* code-server state machine (the
  static load / purge / check rules), and an async request-id
  round-trip is runtime request/reply behaviour orthogonal to
  static-snapshot modelling -- it belongs to a live/runtime
  surface, not the static model. The synchronous
  `check_process_code/2` rules are modelled.
- **Trapping during purge.** `code:purge/1` can in principle
  be interrupted. Static modelling of trap behaviour is
  beyond v0.1's complexity budget. The model treats purges
  as atomic.
- **Process linking and exit-signal propagation on auto-purge.**
  When an auto-purge kills a holder, that process's links
  may propagate the exit signal to other processes. Modelling
  the supervision-tree fallout is `rizer-hcr-safety`'s job
  (it knows the supervision tree from the appup / release
  context); this crate just reports the directly-killed pids.

## Definition of done for v0.1

- `Snapshot`, `ModuleState`, `ModuleVersion`, the four
  outcome enums, and the four `would_*` operations are
  implemented and total over their input shapes.
- `Snapshot::validate` implemented; both
  `CodeServerModelError` variants reachable with unit tests.
- All four predicate query functions implemented.
- Unit tests covering every state transition documented
  above:
  - Initial load (module not loaded).
  - Load after current-only state (current shifts to old).
  - Load with auto-purge (current shifts to old; previous
    old purged; holders killed).
  - Load when new == current (no-op).
  - Load in deleted state, same label (`AlreadyCurrent`).
  - Load in deleted state, different label, holders non-empty
    (`NotPurged`; snapshot unchanged; `finish_loading` fails).
  - Load in deleted state, different label, holders empty
    (`InitialLoad`; fresh load, old cleared).
  - Purge with old + holders.
  - Purge with old + no holders.
  - Purge with no old.
  - Soft-purge with holders (blocked).
  - Soft-purge without holders (succeeds).
  - Delete (current to old).
  - Delete blocked by existing old.
  - Delete with no current.
- Property tests over the state machine:
  - Round-trip: any sequence of `would_*` operations
    starting from `Snapshot::default()` produces a
    `validate()`-clean snapshot at every step.
  - Two-version invariant: a module never has more than
    two live versions (current + old) after any
    operation.
  - Holders-without-old invariant: `holders_of_old` is
    non-empty only when `old` is `Some`.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
  All five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-constructed `Snapshot` values, either from
test fixtures or from `rizer-cluster` snapshotting. The
trust model matches `rizer-cluster`'s: a user reasoning
about their own cluster's state. Same-access caveat
applies.

`Snapshot::validate` is the one defensive check: it rejects
internally-inconsistent snapshots (holders without old,
current equals old) before they reach the operations, where
they would produce confused outcomes. This is fail-clean
behaviour, not adversarial-input hardening per ADR's trust
model.

## Performance budget

- Workload: per-snapshot, per-operation. A typical Erlang
  release has tens of applications times tens of modules
  per app -- low hundreds to low thousands of modules in
  the snapshot.
- Budget: under 10 microseconds per operation on a typical
  snapshot. Each operation clones the `BTreeMap` (O(n) where n
  is the number of loaded modules, typically hundreds) and
  updates one entry. At the bounded scale of a real OTP node
  this stays well under the 10us budget; the analyzer is not
  in any hot loop.
- Benchmarks: not earned at v0.1. The crate is not in any
  hot loop; consumers run a handful of operations per
  upgrade-analysis pass. If a future incremental analyzer
  surfaces a perf concern, reconsider.

## Test strategy

- **Unit tests.** Per-state-transition tests covering every
  documented outcome variant. Hand-constructed snapshots
  with one or two modules; assert the (snapshot, outcome)
  pair after each operation.
- **Property tests.** A `proptest` generator over snapshot
  shapes (modules with various current/old/holder
  configurations) and operation sequences. Properties:
  - Two-version invariant after every operation.
  - Holders-without-old invariant after every operation.
  - `validate()` clean after every operation.
  - Auto-purge `killed` set equals the previous
    `holders_of_old` set when load forces auto-purge.
- **No oracle.** Per ADR 0010 (view-crate inheritance
  criterion), this is a *logic* crate, not a format /
  protocol decoder. There is no canonical OTP
  implementation to differential against -- OTP's
  `code_server.erl` runs a live process; reading its source
  for the rules is what this crate already does. Property
  tests + per-rule unit tests are the discipline.
- **No fuzz target.** Input space is bounded by the
  `Snapshot` constructor's invariants; the property tests
  exercise the state space adequately.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure functions.
`Send + Sync + 'static` at the public surface. Std-only
plus `rizer-symbols`. No `unsafe`, no panics on user
input.

## Open questions

1. **Synthetic version-id strategy.** Modules without a
   `-vsn` attribute need a synthetic version label so the
   model can distinguish current from old. Options: MD5 of
   the `Code` chunk, MD5 of the BEAM bytes, ETF hash of the
   `Attr` chunk, or "absent" as a sentinel that prevents
   shift-to-old (forcing a delete-then-load workflow). v0.1
   treats `ModuleVersion` as opaque and pushes the strategy
   to the consumer (`rizer-hcr-safety`); revisit when the
   consumer settles on one.
2. **`Snapshot::default()` semantics.** Empty snapshot vs.
   "core OTP loaded" snapshot. v0.1 ships empty (no modules
   loaded); `rizer-hcr-safety` populates kernel/stdlib/sasl
   if it needs them. If a consumer surfaces a need for "the
   default OTP set" as a constructor, add `Snapshot::otp_default()`.
3. **`process_call` and `process_exit` transitions.**
   v0.1 does not include functions for "process X made an
   FQ call to module Y, transferring its hold to current"
   or "process X exited, releasing its old-code hold." The
   consumer manages holder churn directly via the
   `holders_of_old` field. If the manipulation pattern
   becomes verbose, surface as named methods.
4. **On-load failure modeling.** See Out of scope /
   Deferred. Lands when a consumer needs it.
5. **Snapshot diffing.** Two snapshots differ in which
   modules are loaded, which versions are current, who
   holds what. A `diff_snapshots` accessor would be useful
   for `rizer-hcr-safety` rendering progress through an
   upgrade. Lands as a follow-on if the consumer asks.

## Notes on design choices

Three load-bearing decisions:

- **Immutable snapshot, pure functions.** The analyzer
  explores hypotheticals ("if we did X, then Y, what
  would happen?"); a mutable model would require
  defensive cloning at every branch. Immutability via
  cheap `BTreeMap` cloning is the natural shape for this
  access pattern. Cost: every operation allocates a small
  amount; benefit: the analyzer's exploration logic is
  straightforward.
- **Opaque `ModuleVersion`.** The strategy for deriving a
  version label from a BEAM (vsn attribute, MD5 of code
  chunk, etc.) is a higher-layer policy decision, not a
  code-server-rule fact. Pushing it out of this crate
  keeps the model narrow and lets `rizer-hcr-safety`
  evolve the strategy without churning the model crate.
- **No live-cluster simulation.** The crate's value is in
  *predicting* runtime behaviour from a static snapshot,
  not in *running* a model. A simulator that drove
  hypothetical operations against a hypothetical
  scheduler would massively expand scope and bring in
  questions the model has no data to answer (timing,
  scheduler behaviour, GC pauses). Static rule-modelling
  is the focused crate; runtime correlation is the
  consumer's concern.
