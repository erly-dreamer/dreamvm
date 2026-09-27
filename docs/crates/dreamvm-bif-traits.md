# dreamvm-bif-traits

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Shared traits for process-aware BIFs, generated environment shims, and
higher-order callbacks. They decouple lower-layer native code from
`dreamvm-interp` (layer 7), avoiding layer inversions and dependency cycles.

Tiny crate by design: shared traits plus the generic `Env` forwarder, with no
concrete runtime implementation. Most `BifProcess` defaults are benign stub
fallbacks; `make_ref` is the deliberate exception and panics because a mock
without a VM reference allocator must not fabricate an identity. Concrete
impls live in the runtime crates that consume them
(`dreamvm-interp` implements `BifProcess` and `SchedulingPolicy` for
`ProcessImpl<P>`; `dreamvm-bif-erlang::ExportRegistry` implements
`ExportLookup`).

The small `scheduler_thread` module is the other runtime-neutral seam. It owns
a nested thread-local depth used only around Rustler-compatible dispatch. Its
RAII guard is `!Send` and restores the prior depth during unwinding. This is
not a scheduler-loop flag: ordinary DREAM-native BIFs and unrelated work on
the same OS thread do not enter it.

## Design background

Process-aware native code needs a process type for higher-order calls,
exceptions, reductions, and process effects, while the BIF crates cannot
depend upward on the interpreter that implements those operations. The shared
`BifProcess` contract keeps that dependency pointed downward.

The default owning-term contract includes `application_env` on `BifProcess`,
`Env`, and `EnvOps`. The selected term kernel omits that author-facing method:
it cannot expose the legacy `EtsRegistry` lookup as an authority while the
bounded `ResidentEtsRegistry` lookup and decode continuation are absent.

The generated stateless BIF path does not use a second policy-aware wrapper.
Its complete registration descriptor and callback flow through the canonical
dispatch table, which evaluates costs and isolates panics in one place.

## Scope

### Public API

```rust
pub trait ExportLookup: Send + Sync {
    fn is_exported(&self, module: &Atom, function: &Atom, arity: u32) -> bool;
    // ETF EXPORT_EXT decode staging. An error-handler stub created by a
    // trusted decode is accepted by binary_to_term without making
    // function_exported/3 true, so the active view is separate.
    fn is_etf_export_entry_active(&self, module: &Atom, function: &Atom, arity: u32) -> bool { false }
    fn stage_etf_export_entries(&self, entries: &[(Atom, Atom, u32)]) {}
    fn commit_etf_export_entries(&self, entries: &[(Atom, Atom, u32)]) {}
    fn register_module_exports(&self, module: &Atom, exports: &[(Atom, u32)]);
    // Full function set (exported + local), the source for trace_pattern/3's
    // match count. Default no-op / 0 so empty + mock impls need not track it.
    fn register_module_functions(&self, module: &Atom, functions: &[(Atom, u32)]) {}
    // Mirror of register_module_exports, called in-slot from code:delete/1.
    fn unregister_module(&self, module: &Atom) {}
    fn count_matching_functions(
        &self,
        module: &Atom,
        function: Option<&Atom>, // None = {M,'_','_'}
        arity: Option<u32>,      // None = {M,F,'_'}
        include_locals: bool,    // false = global (exported), true = local/all
    ) -> usize { 0 }
}

pub enum TraceMatchSpecValidationError {
    Invalid,
    SystemLimit,
}

pub enum TraceMatchSpecTarget {
    Call,
    Send,
    Receive,
}

pub type TraceMatchSpecValidator =
    fn(&Term, TraceMatchSpecTarget)
        -> Result<(), TraceMatchSpecValidationError>;

pub trait BifProcess {
    /// The per-call process context an implementor threads into apply_fun.
    /// The interpreter sets this to `ProcessBifCtx<'a>` (a layer-7 type).
    type Ctx<'a>;
    fn set_exception(&mut self, exc: Exception);
    fn charge_reductions(&mut self, cost: u32);
    fn apply_fun(
        &mut self,
        fun_term: &Term,
        args: &[Term],
        ctx: Option<&mut Self::Ctx<'_>>,
    ) -> Result<Term, Exception>;
    /// VM reference allocation. Unlike the benign effect defaults, a stub
    /// cannot fabricate a reference and this default panics.
    fn make_ref(&mut self, ctx: &mut Self::Ctx<'_>) -> Ref {
        unimplemented!()
    }
    /// Async trap+resume closure entry. A returned execution may be an entered
    /// callback or an unentered rooted autoload/admission carrier. Default
    /// `Ok(None)` lets stub impls fall back to synchronous `apply_fun`.
    fn setup_closure_entry(
        &mut self,
        fun_term: &Term,
        args: &[Term],
        ctx: Option<&mut Self::Ctx<'_>>,
    ) -> Result<Option<ApplyFunExecution>, Exception> { Ok(None) }
}

pub trait SchedulingPolicy: Send + Sync + 'static {
    const COST_MULTIPLIER_NUMERATOR: u32;
    const COST_MULTIPLIER_DENOMINATOR: u32;
}

#[doc(hidden)]
pub mod scheduler_thread {
    #[doc(hidden)]
    pub fn is_scheduler_thread() -> bool;
    #[doc(hidden)]
    pub fn with_scheduler_thread<R>(body: impl FnOnce() -> R) -> R;
}
```

### Selected term-boundary migration

With `term-heap-kernel-migration`, this crate owns the executable stateless
BIF pole. Its callback is higher ranked over a fresh call brand:

```text
for<'call> fn(&mut NativeCall<'call>, BifArgs<'call>)
    -> NativeOutcome<'call>
```

`BifArgs` retains one exact destination-owned argument cohort through a
`TermScope`; it does not build an owning `Term` array or an array of wider
`TermRef` values. `TermScopeBackend` is a hidden runtime implementation seam.
It can lend owner-joined lower views only through higher-ranked visitors and
cannot return a word, owner, slot, or storage projection. A body projects
individual arguments as copyable, non-`Send`, non-`Sync` `TermRef` handles.
The handle exposes canonical atom and native-record module/name identities,
owned numeric and binary-string observations, total order, small, nil,
equality, hash, tuple, and cons operations, never an execution word or atom
registry index. Its
`with_binary_bytes` and `with_binary_window` methods lend byte-aligned leased
storage through higher-ranked callbacks and use bounded call-local fallback
storage for inline packed binaries. Partial bitstrings, match contexts, and
invalid windows do not invoke the callback. The owned observation delegates to
that same boundary. These kernel facades do not activate the selected typed
SDK `DecodeRef` path; the public authoring adapter remains a separate complete
consumer cut.

`TermRef::with_resource` lends a type-erased resource payload only through a
higher-ranked callback. The body may downcast that borrowed payload, but it
cannot clone the `ResourceRef` owner or acquire close authority. The borrowed
integer classifier reports sign and an exact `u64` magnitude, float, overflow,
or nonnumber without allocating a call-local bigint.

`TermRef::visit_list` lends one list spine through a higher-ranked callback.
Each head and an optional improper tail are valid only for their callback
invocation, while the hidden backend retains the exact owner borrow. The walk
is iterative, distinguishes proper completion, improper completion, caller
stop, caller-requested limit, and exact repeated-spine cycle, and exposes no
execution word, owner, or raw storage projection.

`TermRef::walk_selected` generalizes that lexical loan to caller-selected
tuple elements and list cells. Its closed control enum can skip a value,
descend through one tuple element, descend through a cons head then tail, or
stop. A heap-backed work stack and active-path coordinate set reserve before
mutation. There is no semantic depth constant: an actual active-path repeat
reports `Cycle`, while a shared acyclic descendant may be visited again after
the earlier path leaves. Providers use these narrow surfaces for iolist and
constructed-value decoding without creating an owning term tree or exposing
resident coordinates.

`NativeCall` shares the same private brand as its `BifArgs`. A synchronous
return or resident exception is staged through its hidden backend before the
brand ends. `NativeOutcome<'call>` carries only the resulting installation
proof for synchronous terminals and cannot carry a `TermRef`. A foreign call
brand, invalid argument ordinal, duplicate terminal, or backend invariant
failure is rejected before a proof is produced.

The two backend steps that can grow private storage, retaining a lexical pin
and installing a semantic return build, distinguish allocation exhaustion from
protocol invariants. `NativeCall` preserves that distinction as an
`Allocation` installation rejection, so a selected BIF can raise catchable
`system_limit` without misreporting a backend invariant as a Rust panic.

`TermRef::prepare_binary_part_range` validates one whole-byte range against a
binary or a live match context's remaining window before it prepares the lower
source authority. The result is a move-only, call-branded recipe that exposes
neither its owner nor its bit coordinates. `NativeBuild::binary_part_range`
accepts that recipe only from the same call and consumes it through the
ordinary `return_built` destination recipe. The lower builder remains the sole
owner of the small-copy, retained-root, and unaligned-repack policy.

The selected `return_atom` first offers the backend's optional
`install_return_atom` terminal, whose default-false implementation preserves
the ordinary `return_built` path. Direct process BIF settlement enables that
terminal for an owner-local immediate atom without opening a second builder;
other backends use the ordinary build fallback. `return_bool` delegates to
`return_atom`, while `return_pid`, `return_small`, `return_nil`, and
`return_binary` remain thin named delegates over `return_built`. They accept
only canonical identities, scalars, or owned host bytes and introduce no new
root vocabulary. `NativeBuild` can stage the same canonical PID and port
identities inside a destination recipe when no named terminal is needed.
Aggregate construction remains on `NativeBuild`. The purpose-bounded
`return_prepared_atom` has no builder fallback: it succeeds only when the
backend already owns the exact prepared atom word. Selected counters mutators
use it to install `ok` before their allocation-free atomic update.

A body may capture a nested `TermRef` as one move-only, call-branded
`NativePinned` input. `NativeBuild::pinned` links that value into a sealed
destination recipe. After validating the lexical brand, `NativeCall` converts
the joined lower view to an opaque `RegionSetPinnedTerm` before invoking its
hidden backend. This same sealed handoff covers a direct resident return and
the resident value carried by `case_clause`; backend implementations never
receive `TermRef` or the joined lower view. The backend retains a pin only
until the one synchronous terminal commits or rejects. Pin ordinals are
private, cannot cross brands or threads, and never widen the process root
inventory. `ExceptionSpec` supplies the other named synchronous exception
recipes.

The selected `BifRegistration` contains only the higher-ranked callback. It
has no owning-term callback variant. Its dynamic `BifCostModel` receives the
same `BifArgs` cohort, and `len(argN)` asks the hidden backend for a bounded
semantic length without creating another argument array. The lower resident
projection preserves the legacy exact binary, tuple, and map sizes, limits
list-spine inspection to `BIF_COST_LIST_CELL_LIMIT`, and returns the legacy
nonzero fallback for other term families. Cold cost metadata,
visibility, declaration identity, trap recipes, yielding recipes, and
resident exception vocabulary remain in `dreamvm-error`.

The selected outcome is a closed protocol. `NotHandled` declines an optional
provider before any effect is selected. Installed `Return` and `Except` carry
only terminal proofs, `TrapFuture` owns its asynchronous recipe, and
`YieldingBifStart` carries process-admitted yielding work. Rootless
`MailboxAwaitStart` admits the selected native mailbox process pole without an
owning term carrier. Purpose-bound `ExitBuild` constructs an exit from the
exact lexical call roots. Apply-fun remains a separate process-pole operation;
the legacy owning `AwaitMailbox` outcome is not an alias or raw-term escape
route at this boundary.

Process, environment, and dirty callbacks remain separate poles. A selected
dirty stateless registration is rejected by macro expansion. Existing
process and environment operations that accept or return terms retain their
current contract until their complete producer and consumer boundary moves to
the scoped handle and builder contract.

Async and process-owned paths cross the call boundary only through
`OwnedTerm`, `OwnedException`, or typed `Send + 'static` plain data and exact
detached resources in a consuming resume recipe. A parked mailbox await owns
its move-only recipe even though it contributes zero mutable process-word
roots. `ExecutionWord`, `TermScope`, `TermRef`, `BifArgs`, and resident builders
are not `Send`. Raw and old-owner conversions, ambient term construction, and
raw-term trap or mailbox constructors are absent from this selected stateless
boundary.
`YieldingBifContinuation` remains process-owned rather than being forced
through the owned async path. The continuation retains opaque
`YieldingRootId` values while the interpreter slab owns and enumerates its
resident words.

`NativeCall`, `BifArgs`, pins, prepared builds, and root identifiers are
internal execution-kernel capabilities. The intended native authoring surface
remains typed `#[bif]` arguments and returns through `DecodeRef`, `Decode`,
`Encode`, `TermRef`, `OwnedTerm`, and standard return and raise helpers.

The entire `scheduler_thread` module is hidden Rustler compatibility plumbing,
not an application-facing scheduler API. DREAM-native callbacks use their
explicit `EnvOps` or process context instead of querying or installing this
thread-local marker.

`ExportLookup` is the per-Scheduler view of the loaded-module export
table that `erlang:function_exported/3` queries, and (via the
`*_functions` methods) the full function set `erlang:trace_pattern/3`
enumerates for its match COUNT: the exported subset for the default
`global` scope, all functions for `[local]` / `[call_count]`. It lives
here (layer 5) so `dreamvm-process` (layer 6) can hold an
`Arc<dyn ExportLookup>` without depending on `dreamvm-bif-erlang` (a
same-layer dep that the layer rule forbids);
`dreamvm-bif-erlang::ExportRegistry` is the concrete impl.

`TraceMatchSpecValidator` is the separate synchronous compiler capability
behind `erlang:trace_pattern/2,3` and `erts_internal:trace_pattern/3,4`. The
error enum preserves malformed-source `badarg` versus compiler-resource
`system_limit` without moving the match-spec compiler into this lower crate.
`TraceMatchSpecTarget` carries OTP's Call, Send, or Receive compiler dialect
without teaching the lower-layer BIF surface compiler policy. Runtime assembly
supplies `dreamvm-ets`'s implementation through the current resident-operation
context before any trace registry can publish the source.

```rust
pub type TraceCodeBarrier = std::sync::Arc<dyn Fn() + Send + Sync>;
```

`TraceCodeBarrier` is the post-publication half of the same trace-pattern
contract. OTP patches breakpoints into code behind a scheduled code barrier,
so a new pattern is honored by code that was already running. Runtime assembly
installs the VM's code-generation bump here; a successful `trace_pattern`
publication invokes it so native code compiled before the mutation
re-validates at its next guarded external-call site. An `Arc` closure rather
than a function pointer because the barrier captures the owning VM's epoch
handle.

`BifProcess` is the per-call hook surface used by process-aware and
higher-order BIF bodies. `apply_fun` / `setup_closure_entry` re-enter BEAM code;
the other methods expose process effects and accounting to those lower-layer
callers.
`SchedulingPolicy` mirrors the same-named trait in `dreamvm-interp`
(which provides a blanket impl); the duplication exists so the macro
doesn't need to reach into `dreamvm-interp`.

`scheduler_thread` supports Rustler's standalone context query without
turning scheduler identity into global mutable runtime state. The Rustler
macro enters it for an attributed normal NIF and inside each dirty worker; the
shim enters it around the optional load callback and each scheduler-owned
resource destructor or resource-`down` callback. Direct/off-slot calls remain
false.

The hidden `LocalPidDomain` used by Rustler compatibility traits is an opaque
membership proof narrowed from `dreamvm_term::VmIdentityDomain`. It preserves
retained-`LocalPid` checks without letting compatibility code recover minting,
classification, or node-lifecycle authority from a local pid handle.

`EnvBifRegistration` is the link-time inventory row for a
`#[bif(wants_env = true)]` declaration. Its function pointer and executable
`BifCostModel` feed process-aware dispatch. Its cold metadata, declaring Cargo package,
and Rust module path let the executable composition root report exactly which
environment-aware declarations were linked without invoking a body. This crate
owns only the one inventory pole; it does not compose the executable-wide
census.

`apply_fun` (added at v0.4) is the trait indirection that lets
layer-6 higher-order BIFs (`lists:map/2`, `maps:fold/3`, ETS
`foldl/3`/`foldr/3`) invoke user-supplied fun values without
depending on `dreamvm-interp` (which would be a layer-6 -> layer-7
inversion). `dreamvm-interp::ProcessImpl<P>` provides the concrete
implementation.

`setup_closure_entry` is the suspending counterpart. An entered execution has
already installed the callback arguments and dispatch state. The default
native higher-order path may instead return an unentered external-autoload
execution that owns the exact fun and ordered arguments. The interpreter and
scheduler retain the BIF continuation and caller generation, park on the
shared module flight, and re-resolve it on bounded scheduler wakes. The native
BIF and its continuation are not replayed, and the callback enters only after
re-resolution finds a callable owner. Implementors must not treat every
successful execution as proof that a sentinel or callee instruction pointer is
already installed.

### The `Ctx` generic associated type

`apply_fun` carries an `Option<&mut Self::Ctx<'_>>`. The interpreter
sets `type Ctx<'a> = ProcessBifCtx<'a>`, the per-process context that
funs invoked from HO BIFs need so they can re-enter the dispatch loop
and reach `spawn`/`send`/`self`/ETS/HO `lists:*`/`maps:*`.

This was previously a separate `BifCtx` trait whose one method
returned a type-erased `*mut ()` raw pointer; `ProcessImpl<P>::apply_fun`
recovered the `&mut ProcessBifCtx<'_>` from it inside an `unsafe` block.
The erasure existed only because layer 5 could not name the layer-7
`ProcessBifCtx<'a>` and `Any` requires `'static` (the `'a` ruled it
out). That was the ADR 0009 feature-gated-unsafe deviation for this
crate's consumers. The GAT refactor replaces it with the `Ctx<'a>` generic
associated type: layer 5 names the layer-7 context through the GAT, the
HO BIF crates thread `Option<&mut P::Ctx<'_>>` generically, and the
interpreter's `dreamvm-interp` crate is back to `#![forbid(unsafe_code)]`.
The `BifCtx` trait and the raw-pointer hatch are deleted.

The selected execution-word build does not use either owning-term apply seam.
Generated inline imports are cfg-closed there and `Env::apply` fails closed.
The legacy native higher-order tables and `setup_closure_entry` are also
default-only. Selected production executes the loaded OTP module bodies, whose
ordinary `CallFun` instructions enter callbacks through the resident
interpreter authority.

HO BIF dispatch tables (`dreamvm-bif-lists`, `dreamvm-bif-maps`,
`dreamvm-ets`) consequently expose a *generic* `dispatch<P: BifProcess>`
rather than a `dyn BifProcess` + `fn`-pointer registry: a GAT makes
`BifProcess` non-object-safe, and the interp monomorphizes the dispatch
at its single call site where the concrete `P` is known.

### `Env` and the NIF-1 privileged verbs (v0.7)

`Env<'e, 'a, Proc: BifProcess>` (`src/env.rs`) is the native-BIF call context
of the NIF-1 boundary (ADR 0025). It is a plain forwarder over
`(proc: &'e mut Proc, ctx: &'e mut Proc::Ctx<'a>, caller: Pid)` (the process
context parts used by the native dispatch path) and exposes:
reduction charging (`charge`), exception recording (`set_exception`),
self-identity (`self_pid`, read from the stored `caller`), the yield check
(`should_yield`), fresh VM reference allocation (`make_ref`), `apply` (re-enter dispatch for a user fun, the
`self.proc.apply_fun(.., Some(&mut *self.ctx))` disjoint split borrow), and the
cross-process verbs `send` / `link` / `unlink` / `monitor` / `demonitor` /
`send_exit`. The VM-state verbs used by the Rustler normal-process Env also
include Latin-1 atom intern/existing lookup, canonical-local-pid validation,
observed process liveness, and process-only registered-name lookup. They remain
capability methods here because the shim cannot reach upward into the
interpreter's atom or process tables. Rustler `Env::whereis_pid` composes the
existing `whereis`, canonical-local-pid, and liveness verbs; it does not add a
second registry seam. Rustler `Env::send` uses two additional narrow verbs: an
opaque local-pid VM domain and local-pid-only NIF delivery. It deliberately
does not reuse the general BEAM-send verb, whose success-on-dead and sequence
trace semantics differ from `enif_send`.

Rustler external-term decoding uses a separate `NifExternalTermDecoder`
capability. It exposes only one-term ETF decoding plus the safe/trusted mode,
so the interpreter can provide the live VM atom and export state without
exposing the decoder itself. The ordinary `Env`/`EnvOps` path forwards to the
same capability. Stub processes return `None`.

Rustler initialization uses the object-safe `NifLoadProcessEnv` capability.
OTP's `erts_pre_nif` gives a library `load` callback the real process that
called `load_nif/2`; it does not use the pseudo-process environment reserved
for destructor and resource-`down` callbacks. DREAM therefore projects that
exact caller and VM into a narrow, callback-bounded service: caller/local-pid
identity, atoms, references, liveness, process-only registered-name lookup,
local-pid NIF send, and portable ETF decoding. The `NifReferenceMint` and
`NifExternalTermDecoder` supertraits keep the already-supported initialization
operations on that same exact-VM capability. The adapter exposes neither
`EnvOps`, the process table, nor an ambient current VM, and cannot outlive the
load callback.

Rustler destruction uses the separate object-safe
`NifResourceCallbackEnv`. It has no caller or timeslice and exposes only the
exact-VM atom/reference/ETF operations, local pid domain/liveness/name lookup,
and a no-sender local NIF send. Resource allocation receives a separate hidden
callback-only `VmIdentityDomain`; it is not recovered by widening
`LocalPidDomain`, and the shim uses it only to construct the current
exact-generation allocation capability. The scheduler constructs the
environment for one bounded finalizer job; the facade cannot retain it or
recover `EnvOps`, a process table, or an ambient VM from it.

The interpreter supplies the VM's canonical local node and the same global
counter/three-word reference shape as ordinary `EnvOps::make_ref`.
Initialization send uses the same Rustler-specific prepare/trace/commit
executor as ordinary and dirty calls. A callback veto or panic rolls back
staged resource registration but, like OTP, does not undo already-admitted
atoms, messages, or other external side effects.

The runtime hooks are DEFAULTED methods ON `BifProcess`, then forwarded by
`Env` and the object-safe `EnvOps` facade, because
at layer 5 `Proc::Ctx<'a>` is an OPAQUE associated type: `Env` cannot name its
`ProcessTable` or call `.deliver_send`. Only `dreamvm-interp` (which sets
`Ctx = ProcessBifCtx`) can drive a verb; it overrides each one to route through
`ctx.table`, using the process's own `self.pid` only for effects whose BEAM
semantics need a caller. Most verbs have a benign default (`Ok(())` / `false`
/ `None` / no-op) so non-interpreter test mocks keep compiling untouched.
`make_ref` is intentionally different: uniqueness is a VM-level contract, so
its default panics rather than inventing a node or a private counter. The
interpreter override uses `ctx.table.local_node()` and
`dreamvm_term::next_ref_counter()`, the same counter space used by monitors and
timers. Rustler's `enif_make_ref` requires an Env, not a caller pid. Ordinary
calls route it through `BifProcess`/`EnvOps`; initialization uses
`NifLoadProcessEnv`; dirty calls borrow the selected VM's narrow allocator.
This is the same layering trick as the GAT: layer 5 names the
layer-7 effect surface through the trait without a layer inversion. The shape
was compile-proved on `perf/nif1-env-prototype` (borrow structure + the
two-lifetime `apply` split) before it shipped here.

Zero-added-cost: `Env` is a small borrowed capability bundle; construction is
field moves the optimizer can erase, and every method is `#[inline]`. Pure
BIFs construct no `Env`.
Term construction is ambient (no
`heap()` method). The whole surface is DORMANT until NIF-2+ consumers build an
`Env`; the interp routing is covered by the wiring test
`env_verbs_route_through_process_impl_into_the_table` in `dreamvm-interp`.
That test covers the atom and local-pid capability routes, reference node/
creation/three-word shape, uniqueness across `make_ref` calls and monitor refs,
and the original relationship effects.

`spawn` is deliberately NOT a verb: native-process spawn semantics (MFA vs
native closure, run-queue fairness) belong to the NativeProcess process-tier
chunk (substrate change #3 in `docs/perf/experiments/nif-abi.md`), which has no
NIF-1 consumer and no settled shape: a spawn verb now would be a costume.

Application-environment reads return `Result<Option<Term>,
AppEnvLookupError>`. `Ok(None)` means the key is genuinely unset. Atom-table,
ETS, and runtime-context failures remain errors, with their concrete cause
available through the opaque lookup error's source chain.

`NativeSpawner` is a separate object-safe hook used only by
`dreamvm:spawn_native/2,3`. Its current request and reply carry `OffHeapTerm`,
making the scheduler-channel ownership boundary explicit while preserving the
exact BEAM initialization reason. Slice 5b converts that scheduler-channel
boundary to canonical Fragment or an exact named owner as part of the complete
durable-holder cut. C2 may optimize the already-correct ownership policy, but
cannot retain `OffHeapTerm` or another conversion seam. This crate still does
not become a codec or ETF owner; the host-runtime registration adapter retains
that policy.

### Out of scope

#### Out of domain

- **Concrete implementations.** `dreamvm-interp::ProcessImpl<P>`
  impls `BifProcess`; `dreamvm-interp::LatencyPolicy` impls
  `SchedulingPolicy` (via blanket on the interp trait);
  `dreamvm-bif-erlang::ExportRegistry` impls `ExportLookup`. The
  traits crate stays free of runtime dependencies beyond
  `dreamvm-error` (for `Exception`), `dreamvm-term` (for `Term`), and
  `erly-symbols` (for the canonical `Atom` identity).
- **BIF dispatch table.** `dreamvm-bif-erlang::BifTable` is the
  registry; this crate doesn't enumerate BIFs.

#### Deferred

- **Additional trait surface for process BIFs.** The process-BIF work
  may need methods on `BifProcess` for mailbox push, link table
  mutation, monitor table mutation, etc. The exact surface is
  decided when the consumers exist; v0.2 lands the minimal
  set the macro currently emits against.

- **Reduction-cost model (engineering reason: cross-crate sub-project).**
  The full OTP-faithful reduction-accounting model is a single coherent
  sub-project spanning interp, sched, gc, and the BIF surface. It is
  deferred as a set rather than approximated piecemeal in this crate's
  cost API, because a half-built cost model that scales the wrong number
  on the wrong path is worse than the current honest-but-coarse one: it
  reads as correct while diverging from C BEAM on reduction-sensitive
  observables (yield timing, `process_info(reductions)`). The other
  reduction items across the workspace (sched/gc/crypto/ir) are deferred
  with the same reasoning, so they land together against one design.

  The trait's current cost surface (`SchedulingPolicy::COST_MULTIPLIER_*`
  plus the single `charge_reductions(cost)` hook) intentionally
  does NOT model the following OTP semantics. They are the design surface
  of the deferred sub-project and are recorded here so the future work
  starts from a settled target rather than re-deriving it:

  - **Pre-charge, not post-charge.** C BEAM charges the body-BIF base
    reduction BEFORE invoking the body: `c_p->fcalls = FCALLS - 1`
    executes ahead of `result = (*bf)(...)` on every path, including the
    error and trap paths. DREAM's dispatch path charges descriptor cost before
    the body, but the *base* call cost is not separated from the per-BIF
    variable cost. The observable divergence is at
    the last-reduction boundary (whether the BIF runs or context-switches
    first). OTP source: `erts/emulator/beam/emu/bif_instrs.tab:227-246`
    (`c_p->fcalls = FCALLS - 1;` before the call); `erts/emulator/beam/
    bif.h:230-233` (`BIF_ERROR` sets `freason`, returns `THE_NON_VALUE`,
    and does NOT touch `fcalls`: the error path keeps the pre-charged
    base cost, it is not refunded).

  - **Guard-BIF vs body-BIF base cost.** Guard BIFs are free: C BEAM's
    `CALL_GUARD_BIF` restores `c_p->fcalls = FCALLS` with no decrement,
    while body BIFs pay the `-1` base. This is an opcode-level distinction
    (which dispatch path invokes the BIF: `GcBif*`/guard vs
    `CallExt*`/body), NOT a property of the BIF or a multiplier value.
    The trait currently has no `is_guard` flag and no base-cost hook; the
    intended shape is a `charge_bif_call_base(is_guard: bool)` method that
    is a no-op for guard and decrements one for body, called at the
    dispatch site (not inside the generated shim, which cannot know which
    opcode reached it). OTP source: `erts/emulator/beam/emu/
    bif_instrs.tab:34-61` (guard, `c_p->fcalls = FCALLS`, no decrement)
    vs `:246` (body, `FCALLS - 1`); per-call decrement in
    `erts/emulator/beam/emu/macros.tab:154-165` (`DISPATCH` does `FCALLS--`).

  - **The `COST_MULTIPLIER_DENOMINATOR = 0` "free BIF" sentinel conflates
    two things.** Zeroing the denominator currently means "free BIF", but
    guard/body is the opcode-level distinction above, not a multiplier
    property. A zero denominator also zeroes the variable
    `BUMP_REDS`-equivalent costs, which is wrong: pool scaling should
    apply only to the variable per-work cost, never to the fixed base 0/1.
    The intended shape removes the sentinel and handles guard/body via the
    `charge_bif_call_base` hook above, leaving the multiplier to scale only
    `BUMP_REDS`-equivalent work. OTP source: `erts/emulator/beam/emu/
    bif_instrs.tab:34-61`; `erts/emulator/beam/erl_vm.h:53`
    (`CONTEXT_REDS 4000`, the reduction budget the scaling targets).

  - **No yield/trap return convention.** `BifProcess::apply_fun` has no channel for a
    BIF to yield or trap back to Erlang mid-execution. C BEAM long-running
    BIFs trap by setting `freason = TRAP` and returning `THE_NON_VALUE`;
    the dispatch loop tests for the trap bit after the call and reschedules
    via the continuation pointer rather than treating `NON_VALUE` as an
    exception. DREAM currently bounds the residual synchronous HO-BIF
    recursion by native-stack headroom (`apply_fun_stack_exhausted`, a
    crash-to-typed-error guard), which is a correctness bound, not yield
    fidelity. The intended shape replaces the
    bare `Term`/`Result<Term, Exception>` convention with a three-way
    `BifOutcome` (`Return(Term)` / `Exception(Exception)` / `Yield(..)`)
    that the interp dispatch loop pattern-matches. OTP source:
    `erts/emulator/beam/error.h:182` (`TRAP` bit, `1 << EXC_OFFSET`);
    `erts/emulator/beam/emu/bif_instrs.tab:260-303` (dispatch-loop trap
    check and reschedule); `erts/emulator/beam/bif.h` (`ERTS_BIF_YIELD*`
    trap macros).

  This is the v0.6 substrate work item for scheduler fairness. When the
  sub-project lands, these become the acceptance target for this crate's
  cost API. Until then the trait keeps the coarse single-charge surface,
  which is honest about being approximate rather than silently wrong on a
  per-path basis.

## Dependencies

- `dreamvm-term`: for the `Term` type referenced in macro output.
- `dreamvm-error`: for `Exception` referenced in `BifProcess::set_exception`.
- `erly-symbols`: for the canonical `Atom` identity the
  `ExportLookup` trait keys on (interned, pointer-hashed per ADR 0004;
  DREAM wraps but never forks this type).

No other dreamvm-* deps; no external deps.

## Performance budget

Not applicable. This crate defines traits only; it contains no runtime
code. The cost of trait method dispatch appears in the implementing
crates (`dreamvm-interp` for `BifProcess`; monomorphized away for
`SchedulingPolicy` via `const` associated items).

## Tests

Trait crates with no concrete runtime implementations have minimal direct test
surface. The real coverage is via consumers (`dreamvm-interp` impl + `dreamvm-bif-erlang`
applications) and the macro's compile-pass test in
`dreamvm-bif-macro/tests/compile_pass/wants_process.rs` (run by
`dreamvm-bif-macro/tests/macro_tests.rs`), which exercises the generated
process-aware shim against the concrete process-table signature.
The interpreter wiring test
`env_verbs_route_through_process_impl_into_the_table` proves the live ordinary
`make_ref` route and its shared collision-free reference space. The runtime
loading and Rustler callback tests prove initialization uses the same canonical
shape through `NifLoadProcessEnv`; dirty tests prove their call-bounded exact-VM
mint and worker-local term arena.

## Runtime stance

Sans-io. No tokio. No async. No I/O. The traits describe per-call
hooks; the impls are runtime crates that have their own I/O posture.

## Open questions

- **Trait surface evolution**: the process BIFs shipped; `BifProcess` grew the
  `apply_fun` surface at v0.4. Further growth (e.g. `charge_bif_call_base`
  for the deferred reduction-cost model) lands per-method as part of the
  v0.6 reduction-cost sub-project. See the reduction-cost deferred section
  above for the target.

## Definition of done

ADR 0005's 7-item checklist: release-readiness walk clean.
v0.2 ship criteria:

- Traits defined with the shape above (`ExportLookup`, `BifProcess`,
  `SchedulingPolicy`).
- `dreamvm-interp::ProcessImpl<P>` impls `BifProcess` (lands with the interpreter impl).
- `dreamvm-bif-erlang` BIFs wear real `#[bif]` and their process-aware paths
  compile against the trait bounds (lands with the BIF migration).
- `cargo xtask check-layers` clean.
- BIF differential oracle (`crates/dreamvm-bif-erlang/tests/oracles/
  bif_oracle.toml`) passes with no value drift.
