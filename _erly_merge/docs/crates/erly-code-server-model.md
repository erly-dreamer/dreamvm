# erly-code-server-model

Status: ready
Release: v0.1
Layer: 5 (see xtask layer map; depends on `erly-symbols`)

## What this crate is

A static, sans-io model of the BEAM code server's loading,
purging, and aging rules. Input is a `Snapshot` value
describing what is loaded in some Erlang node: which modules,
which versions are current, which are old, which processes
are holding old-code references. Output is a typed verdict
on what would happen if we performed an operation (`load`,
`purge`, `soft_purge`, `delete`) against that state.

The crate decides nothing about whether an operation is *wise*
under a given upgrade plan -- that is HCR-safety policy. It
models the runtime rules: how many module versions can exist at
once, what triggers an automatic purge, who gets killed when a
brutal purge runs, when a soft purge fails. The analyzer one
layer up combines these rules with diff data and upgrade intent
to reach safety verdicts.

This crate answers a concrete question an HCR-safety analyzer
asks first: "if we load this new module while these processes
hold references to the old one, what happens?"

Reference: `lib/kernel/src/code_server.erl` (the canonical
implementation), `lib/kernel/src/code.erl` (the public-facing
API: `code:load_file/1`, `code:purge/1`, `code:soft_purge/1`,
`code:delete/1`, `erlang:check_old_code/1`,
`erlang:check_process_code/2,3`), `erts/doc/guides/code.md`
(the design-principles description), and the relevant sections
of the OTP system documentation on hot code reload.

This crate is **not** a wire format or protocol crate; ADR 0008
does not apply. Its inputs are constructed in-process (either
hand-built test cases or a Snapshot derived from
`erly-cluster` data). The
correctness contract is "the model's transitions match the
documented OTP code-server rules"; the test discipline is
property tests over the rules plus per-rule unit tests.

## Scope

A single crate exposing a typed `Snapshot` value, per-module
state types, five pure-function operations (`would_load`,
`would_purge`, `would_soft_purge`, `would_delete`,
`would_atomic_load`), and predicate queries the analyzer uses
(`is_safe_to_load`, `processes_holding_old`, `versions_present`,
`is_holding_old`, `is_safe_to_load_file`).

The model is **immutable**: every operation returns a new
`Snapshot` rather than mutating in place. This supports
exploration ("what would happen if ...?") and makes the crate
trivially `Send + Sync + 'static`.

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
    /// Derived by the caller from beam-format or similar; the model
    /// treats versions as opaque labels.
    pub current: Option<ModuleVersion>,

    /// The previous version, kept alive while at least one process
    /// is still executing it. `None` if nothing was previously
    /// loaded, or if the previous version has been purged.
    pub old: Option<ModuleVersion>,

    /// Pids holding a reference to the `old` version. Empty when
    /// `old` is `None`. Populated either by `erly-cluster`
    /// snapshotting a real node or by hand-construction in tests.
    pub holders_of_old: BTreeSet<Pid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Ord, PartialOrd)]
pub struct ModuleVersion(pub Cow<'static, str>);
// impl Display renders the inner label string directly.
```

The `holders_of_old` set is the load-bearing piece: it captures
the runtime state that determines whether a `soft_purge` would
succeed or whether a `load_file` would auto-purge-and-kill
holders. The model does not generate this set; callers (live
cluster snapshot via `erly-cluster`, or hand-construction)
populate it.

### Operations

```text
/// Predict the outcome of loading new module bytes under auto-purge
/// semantics (matching `code:load_binary/3` or a force-load workflow).
/// `code:load_file/1` differs in that it returns `not_purged` when both
/// slots are full; callers wanting strict load_file semantics should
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

    /// New code loaded into the empty `current` slot of a module in the
    /// deleted state (`current=None, old=Some(v_old)`), with a *different*
    /// label. The load succeeds unconditionally -- regardless of
    /// `holders_of_old` -- and the pre-existing old version is preserved
    /// untouched. `erlang:finish_loading/1`'s `not_purged` guard is
    /// `curr.code_hdr && old.code_hdr` (`beam_bif_load.c:446`); in the deleted
    /// state `curr.code_hdr` is NULL, so the guard short-circuits and the load
    /// proceeds. Post-state: `current=Some(new)`, `old=Some(v_old)`,
    /// `holders_of_old` carried forward.
    LoadedIntoDeletedSlot,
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

/// Predict the outcome of `code:atomic_load/1` -- load a batch of
/// modules atomically. Strict, not auto-purging: `erlang:finish_loading/1`
/// returns `{not_purged, Ms}` for any module whose both version slots are
/// occupied (`curr.code_hdr && old.code_hdr`, `beam_bif_load.c:446`), so
/// the entire batch aborts if any module would require an auto-purge.
/// A deleted-state module (`current=None`) does NOT abort: `curr.code_hdr`
/// is NULL so the `&&` short-circuits and the load yields
/// `LoadedIntoDeletedSlot`. On abort the snapshot is unchanged; on success
/// per-module `LoadOutcome`s are reported (never `LoadedWithAutoPurge`).
pub fn would_atomic_load(
    snap: &Snapshot,
    modules: &[(Atom, ModuleVersion)],
) -> (Snapshot, AtomicLoadOutcome);

pub enum AtomicLoadOutcome {
    /// All modules loaded successfully. Per-module outcomes are listed
    /// in the same order as the input slice; `LoadedWithAutoPurge` never
    /// appears on the success path.
    Loaded { outcomes: Vec<(Atom, LoadOutcome)> },

    /// Aborted: at least one module appears more than once in the
    /// input list. `erlang:finish_loading/1`'s `seen`-flag pre-pass
    /// rejects the whole batch with `{error, [{M, duplicated}]}`;
    /// snapshot unchanged.
    Duplicated { modules: BTreeSet<Atom> },

    /// Aborted: at least one module has both version slots occupied,
    /// so loading a new version would require auto-purge. The entire
    /// batch was rejected; snapshot unchanged. Modules that could not
    /// be loaded because both version slots were occupied (an
    /// auto-purge would be required).
    NotPurged { modules: BTreeSet<Atom> },
}
```

The state-machine rule the operations enforce together:
**a module has at most two live versions at any time** -- a
current (the one new fully-qualified calls reach) and an old
(the one processes that haven't yet made an FQ call still
execute). Loading a third version triggers an automatic purge
of the existing old; this is the "auto-purge" behaviour OTP
documents and the source of `LoadedWithAutoPurge`.

### Model simplifications

**Label-as-identity contract.** `ModuleVersion` labels are treated
as object identity. The model treats two distinct OTP code objects
with the same label as indistinguishable. Callers using
content-derived labels (e.g. MD5 of the `Code` chunk) avoid this
ambiguity by construction; callers using user-supplied
`-vsn(...)` attributes accept the simplification.

This applies in two places:

*Deleted-state same-label case.* When the module is in the
deleted state (`current=None, old=Some(v)`) and a new load
arrives with the same label `v`, `would_load` returns
`AlreadyCurrent` rather than attempting to put the same label
in both slots (which would violate the `CurrentEqualsOld`
invariant). Under the label-as-identity contract, loading "the
same label" when it already occupies the old slot is a no-op.
Callers that must distinguish same-label reloads should
soft-purge the old slot first, then load.

*Current-slot same-label case.* When the module has a current
slot (`current=Some(v)`) and a load arrives with the same
label `v`, `would_load` returns `AlreadyCurrent` with an
unchanged snapshot. OTP's `code:load_binary/3` with
`Purge=true` behaves differently: it calls `do_purge(Mod)`
first when `erlang:module_loaded(Mod)` is true
(`code_server.erl:325-326`, `Purge andalso
erlang:module_loaded(Mod)` -> `do_purge(Mod)`), which kills
`holders_of_old` and clears the old slot, then writes the
new bytes into the current slot. OTP post-state:
`current=Some(label), old=None, holders_of_old={}`. The
model instead takes the label-as-identity no-op stance:
labels match, so analysis treats this as no change.
Analysis impact: the model's `holders_of_old` survive the
same-label reload where OTP's would not (under Purge=true).
Callers that need to model the kill-holders behaviour must
call `would_purge` (or `would_soft_purge`) first, then
`would_load`.

**Deleted-state load semantics.** When a module is in the deleted
state (`current=None, old=Some(_)`) and a new load arrives with a
*different* label, the load SUCCEEDS unconditionally and PRESERVES the
old slot. This is not a refcount decision -- `finish_loading` checks
*slot occupancy*, not the BEAM refcount:

- `erlang:module_loaded(Mod)` returns false in the deleted state, so
  no auto-purge is triggered regardless of the purge flag. Both
  `code:load_binary/3` (Purge=true) and `code:load_file/1`
  (Purge=false) behave identically here.
- `erlang:finish_loading/1`'s `not_purged` guard is
  `curr.code_hdr && old.code_hdr` (`beam_bif_load.c:446`). In the
  deleted state `curr.code_hdr` is NULL, so the `&&` short-circuits to
  false: there is no `not_purged`, and the load succeeds regardless of
  how many processes hold the old version. `beam_make_current_old`
  (`beam_bif_load.c:2468-2475`) confirms: `if (curr.code_hdr) { if
  (old.code_hdr) return not_purged; delete_code; } return NIL;` --
  when `curr.code_hdr` is NULL the whole block is skipped and it
  returns NIL with the OLD slot untouched. `erts_finish_loading` then
  writes the new code into `curr` only (`beam_load.c:307,315`).

Consequently: the deleted-state different-label load always yields
`LoadedIntoDeletedSlot` with post-state `current=Some(new),
old=Some(v_old)`, `holders_of_old` carried forward -- regardless of
whether holders are present. The `holders_of_old` set is a valid
refcount proxy for the PURGE / soft-purge operations (which DO gate on
it), but it does NOT gate this load, because `finish_loading` checks
slot occupancy rather than refcount here.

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

/// Pids currently holding old code for `module`, borrowed out of
/// the snapshot. Empty if the module is not loaded, no old version
/// exists, or no processes are holding it.
pub fn processes_holding_old<'a>(
    snap: &'a Snapshot,
    module: &Atom,
) -> &'a BTreeSet<Pid>;

/// All currently-loaded module versions across the snapshot. Pairs
/// are `(module, version)` for each live version (current + old
/// if present). Useful for "what versions are in flight?" queries.
pub fn versions_present(snap: &Snapshot) -> BTreeSet<(Atom, ModuleVersion)>;

/// Analogue of `erlang:check_process_code/2`. Is `pid` executing
/// old code for `module` according to the snapshot's
/// `holders_of_old` field?
pub fn is_holding_old(snap: &Snapshot, pid: &Pid, module: &Atom) -> bool;

/// Strict variant modelling `code:load_file/1` semantics. Returns
/// `false` whenever both version slots are occupied (current and
/// old), regardless of holder count. `code:load_file/1` does NOT
/// auto-purge (unlike `code:load_binary/3` with Purge=true); if
/// both slots are full it returns `{error, not_purged}` immediately.
/// Use `is_safe_to_load` for `load_binary`-style semantics where
/// auto-purge is acceptable and the safety question is whether any
/// holders would be killed.
pub fn is_safe_to_load_file(snap: &Snapshot, module: &Atom) -> bool;
```

These are pure predicate accessors; they exist as named entries
because callers ask these specific questions repeatedly and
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
call this; snapshots derived by `erly-cluster` from a live
node satisfy these invariants by construction.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Atom`, `Pid` (from `erly-symbols`) -- the identity types this crate's
  public signatures take and return.

## Out of scope

### Out of domain

- **Live code-server simulation.** This crate models the *rules*;
  it does not run a live BEAM. Callers wanting to verify
  predictions against a real node connect via `erly-cluster` /
  `erly-erldist` and compare. That comparison logic lives in
  the caller, not here.
- **`-on_load` callback execution.** OTP's on-load handlers run
  in a dedicated process during module load and can fail, which
  prevents the load. A static model cannot predict on-load
  success or failure: the callback body is arbitrary Erlang code
  whose outcome is a runtime property, not a code-server rule.
  The model treats a load as structurally complete once the
  bytes occupy the slot; whether the on-load callback would
  accept or reject the module is out of domain.
- **Code path resolution.** `code:load_file/1` walks `code:get_path/0`
  to find the `.beam` file. Path resolution is an I/O concern
  and lives one layer up (the caller that decided which beam
  to feed in).
- **Module version derivation from BEAM bytes.** Whether the
  `-vsn` attribute is present, what its value is, what the
  fallback synthetic identifier looks like -- all of that lives
  in `erly-beam-format` (which exposes attributes) plus the
  caller (which decides the synthetic-id strategy).
  `ModuleVersion` here is opaque.
- **Sticky directories.** OTP's sticky-directory mechanism
  prevents reloading path modules (kernel, stdlib, etc.) via
  `code:stick_dir/1`. The sticky-module set is runtime state a
  `Snapshot` does not carry; a tool builder analyzing upgrades
  to OTP path modules adds the sticky check at the caller layer
  where the sticky set is known.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.
  No incremental-recomputation adapter at v0.1 (the
  workload is small enough that recomputation is fine).
- **Multi-node snapshot.** The crate models one node's
  code-server rules. Per-node composition
  (`BTreeMap<NodeName, Snapshot>` plus per-node iteration) is a
  caller-side concern with no additional code-server-rule content
  to model. Distributed coordination (atomic loads across nodes,
  partial-failure handling) belongs in a higher-layer
  orchestration model, not in the per-node rule set.
- **`erlang:check_process_code/3` (with `RequestId`).**
  OTP-21+ added an asynchronous variant; this crate models the
  *synchronous* code-server state machine (the static load /
  purge / check rules), and an async request-id round-trip is
  runtime request/reply behaviour orthogonal to static-snapshot
  modelling. It belongs to a live/runtime surface, not the
  static model. The synchronous `check_process_code/2` rules are
  modelled.
- **Trapping during purge.** Trap behaviour is a runtime
  EXIT-signal protocol detail (the EXIT two-step with
  `trap_exit`), not a code-server rule. The model reports which
  pids would be killed; whether a process traps (and delays the
  purge completion) is about signal timing, not version-slot
  lifecycle.
- **Process linking and exit-signal propagation on auto-purge.**
  When an auto-purge kills a holder, that process's links may
  propagate the exit signal to other processes. Exit-signal
  propagation depends on the link graph and supervision tree,
  neither of which the `Snapshot` carries. The model reports the
  directly-killed pids; propagation fallout is a higher-tier
  concern (the caller that knows the supervision tree from the
  appup / release context).

## Definition of done for v0.1

- `Snapshot`, `ModuleState`, `ModuleVersion`, the five
  outcome enums, and the five `would_*` operations are
  implemented and total over their input shapes.
- `Snapshot::validate` implemented; both
  `CodeServerModelError` variants reachable with unit tests.
- All five predicate query functions implemented.
- Unit tests covering every state transition documented
  above:
  - Initial load (module not loaded).
  - Load after current-only state (current shifts to old).
  - Load with auto-purge (current shifts to old; previous
    old purged; holders killed).
  - Load when new == current (no-op).
  - Load in deleted state, same label (`AlreadyCurrent`).
  - Load in deleted state, different label, holders non-empty
    (`LoadedIntoDeletedSlot`; load succeeds, old preserved,
    holders carried forward).
  - Load in deleted state, different label, holders empty
    (`LoadedIntoDeletedSlot`; load succeeds, old preserved).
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
test fixtures or from `erly-cluster` snapshotting. The
trust model matches `erly-cluster`'s: a user reasoning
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
  snapshot. A single-module operation clones the `BTreeMap`
  (O(n) where n is the number of loaded modules, typically
  hundreds) and updates one entry. `would_atomic_load` clones
  the map once for the whole batch, then performs one lookup
  and at most one update per module. At the bounded scale of a
  real OTP node this stays well under the 10us budget; the
  analyzer is not in any hot loop.
- Benchmarks: not earned at v0.1. The crate is not in any
  hot loop; callers run a handful of operations per
  upgrade-analysis pass. If a future incremental analyzer
  surfaces a perf concern, reconsider.

## Test strategy

- **Per-outcome unit tests** (`tests/unit.rs`, 54 tests): each test
  asserts a hand-constructed `(snapshot, outcome)` pair after one
  operation, covering every documented outcome variant.
- **Structural invariant proptests** (`tests/proptest.rs`, 2 cases):
  generative tests over arbitrary `Snapshot` shapes and operation
  sequences. Properties:
  - Two-version invariant after every operation.
  - Holders-without-old invariant after every operation.
  - `validate()` clean after every operation.
  - Auto-purge `killed` set equals the previous
    `holders_of_old` set when load forces auto-purge.
- **OTP post-condition fidelity proptests** (`tests/otp_fidelity.rs`,
  9 cases): post-conditions from `beam_bif_load.c` and
  `code_server.erl` encoded as checkable proptest invariants (the
  `not_purged` guard at line 446 of `beam_bif_load.c`, the
  `beam_make_current_old` skip at lines 2468-2475, the
  `erts_finish_loading` write-curr-only at line 307, the
  `do_finish_loading` atomic-load pass). Explicitly separated from
  `tests/proptest.rs` because their failure mode is "OTP semantics
  wrong," not "snapshot shape invalid."
- **Inline error tests** (`src/error.rs`, 1 test): `Display` format
  for one error variant.
- **No oracle.** This crate models the code-server state machine from
  first principles; there is no format or protocol byte surface to
  differential test against, and `code_server.erl` is a live process
  whose rules this crate encodes from source reading rather than from
  captured bytes. ADR 0008 does not apply.
- **No fuzz target.** Input space is bounded by the
  `Snapshot` constructor's invariants; the property tests
  exercise the state space adequately.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure functions.
`Send + Sync + 'static` at the public surface. Std-only
plus `erly-symbols`. No `unsafe`, no panics on user
input.

## Open questions

1. **Synthetic version-id strategy.** Modules without a
   `-vsn` attribute need a synthetic version label so the
   model can distinguish current from old. Options: MD5 of
   the `Code` chunk, MD5 of the BEAM bytes, ETF hash of the
   `Attr` chunk, or "absent" as a sentinel that prevents
   shift-to-old (forcing a delete-then-load workflow). v0.1
   treats `ModuleVersion` as opaque and pushes the strategy
   to the caller; revisit when the caller settles on one.
2. **`Snapshot::default()` semantics.** Empty snapshot vs.
   "core OTP loaded" snapshot. v0.1 ships empty (no modules
   loaded). A `Snapshot::otp_default()` constructor that
   pre-populates the OTP core module set is speculative
   ergonomics; it waits for a concrete caller to justify the
   shape.
3. **`process_call` and `process_exit` transitions.**
   v0.1 does not include functions for "process X made an
   FQ call to module Y, transferring its hold to current"
   or "process X exited, releasing its old-code hold." The
   caller manages holder churn directly via the
   `holders_of_old` field. Named methods for these
   transitions are speculative ergonomics; they wait for a
   caller pattern that justifies locking the shapes.
4. **On-load failure modeling.** On-load failure depends on
   the callback body (arbitrary Erlang code), which a static
   model has no data to evaluate. Classified out of domain;
   see Out of scope.
5. **Snapshot diffing.** Two snapshots differ in which
   modules are loaded, which versions are current, who
   holds what. A `diff_snapshots` accessor would be useful
   for rendering upgrade progress. As speculative ergonomics
   over the already-public fields, it waits for a concrete
   caller to anchor the diff shape (field-level, set
   operations, etc.) rather than guessing it now.

## Notes on design choices

Three load-bearing decisions:

- **Immutable snapshot, pure functions.** The caller
  explores hypotheticals ("if we did X, then Y, what
  would happen?"); a mutable model would require
  defensive cloning at every branch. Immutability via
  cheap `BTreeMap` cloning is the natural shape for this
  access pattern. Cost: every operation allocates a small
  amount; benefit: the exploration logic is straightforward.
- **Opaque `ModuleVersion`.** The strategy for deriving a
  version label from a BEAM (vsn attribute, MD5 of code
  chunk, etc.) is a higher-layer policy decision, not a
  code-server-rule fact. Pushing it out of this crate
  keeps the model narrow and lets the caller evolve the
  strategy without churning the model crate.
- **No live-cluster simulation.** The crate's value is in
  *predicting* runtime behaviour from a static snapshot,
  not in *running* a model. A simulator that drove
  hypothetical operations against a hypothetical
  scheduler would massively expand scope and bring in
  questions the model has no data to answer (timing,
  scheduler behaviour, GC pauses). Static rule-modelling
  is the focused crate; runtime correlation is the
  caller's concern.
