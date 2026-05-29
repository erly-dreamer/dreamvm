# dreamvm-resources

Status: ready
Milestone: v0.2 (ErasedResource + ResourceRef relocated to dreamvm-term at v0.4 P1; socket_delivery added at v0.5 A7; async_bif added at v0.5 K1)
Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The resource-handle subsystem for DREAM. Owns `Resource<T>`, the
typed wrapper that allows Rust values to be handed into the BEAM
term universe as opaque handles, and the explicit-close BIF pattern
that lets Erlang code release a resource before GC collects it.
Provides the Drop coordination hook (`ResourceRef`, now in `dreamvm-term`)
that `dreamvm-gc` calls when a resource-bearing term is collected.

## Design background

BEAM supports "resources" (OTP's `enif_make_resource`) as opaque
handles that NIF / BIF code can allocate, pass as terms, and release.
DREAM's v0.2 `Resource<T>` provides the same contract: a Rust value
wrapped in a reference-counted handle, representable as a `ResourceRef`
(type-erased for term storage), with an explicit-close path that drops
the value immediately and a Drop path that runs when the last Arc
reference is collected by the GC. The explicit-close pattern prevents
resource leaks in long-lived processes that hold open handles (sockets,
file descriptors, DB connections) without waiting for GC. v0.2 ships
the core `Resource<T>` + `ResourceRef` shape and the Drop hook
interface; per-resource-type BIFs (socket, file, etc.) land at v0.3+
with the modules that use them.

## Allocator choice

**Option B (system allocator).** `Resource<T>` wraps
`Arc<ResourceInner<T>>` where `ResourceInner<T>` lives on the system
heap (not the process heap arena). GC does not trace into it; Drop
runs when the Arc refcount reaches zero. This is the recommended
default from the gc-strategy design. Option C (hybrid: small/owned
state in process heap, large/Drop-having state in Arc'd resources) is
the v0.4+ upgrade path if the per-process memory observability gap
becomes a priority.

## Scope

- `Resource<T>`: reference-counted typed wrapper over an arbitrary
  Rust `T: ResourceState` (`Send + Sync + 'static` marker trait).
- `ResourceState`: marker trait (blanket impl for all `Send + Sync +
  'static`). May gain associated types at v0.4+ for the `#[resource]`
  macro surface.
- `ResourceRef`: type-erased handle stored in `Repr::Resource(ResourceRef)` (the
  Repr variant was added to `dreamvm-term` at v0.4 P1; `ResourceRef` itself now
  lives in `dreamvm-term::resource` and is re-exported from `dreamvm-resources`).
  Backed by `Arc<dyn ErasedResource>` where `ErasedResource` also lives in
  `dreamvm-term` and is implemented by `ResourceInner<T>` here.
- Explicit-close operation: `Resource::close(self)` and
  `ResourceRef::close(&self)` drop the wrapped value immediately
  (idempotent; `Option`-take pattern so `T::Drop` runs at most once).
  All surviving clones observe `is_closed() == true`.
- `with_value<F, R>(&self, f: F) -> Result<R, ResourceError>`: borrows
  the inner `T` through the `Mutex` guard; returns
  `Err(ResourceError::AlreadyClosed)` after close.
- `ResourceError`: `AlreadyClosed` and `TypeMismatch { expected, actual }`.
- `strong_count()` on both `Resource<T>` and `ResourceRef` for
  debugging / tracing.
- `socket_delivery` module (A7, v0.5): a process-global registry that pumps
  active-mode socket messages from the socket BIF crates' reader tasks to the
  scheduler. See below.
- `async_bif` module (K1, v0.5): the blocking-I/O BIF trap-and-resume registry.
  See below.

## `async_bif` -- blocking-I/O BIF trap registry (K1)

The substrate for the BIF trapping convention. When a process calls a blocking
I/O BIF (`gen_tcp:accept/recv/send`, `ssl:*`), the BIF must not `block_on` the
single scheduler thread (that wedges the whole VM). It instead **traps**: spawns
a tokio driver task for the I/O future, registers the result channel here under
the caller pid (`arm`), and raises the trap-intent thread-local
(`set_pending_trap`). The interpreter consumes the flag after dispatch
(`take_pending_trap`) and parks the caller; the scheduler drains completed traps
each slot (`drain`) and resumes the caller with the result term.

Same layer-placement reasoning as `socket_delivery`: the producer (a BIF crate,
L6/L7) and the consumer (the scheduler, L7) both reach down to this L5 registry,
neither up to the other. Stays sans-IO -- holds a `std::sync::mpsc::Receiver`
and two thread-locals (the trap-intent flag and the current-process pid the
scheduler publishes via `set_current_pid` so a BIF can recover its own pid);
the tokio driver task lives in the BIF crate. `TrapResult` is a plain `Term`
(blocking socket BIFs return `{ok|error, _}`, never an async Erlang exception),
so resume is a single `X[0]` write with no exception-injection path. A disconnected
channel (driver task dropped without sending) resumes the process with
`{error, closed}` rather than leaking a permanently-parked process. Full
convention: `docs/design/03-concurrency-run-loop.md`. (This module adds the
`dreamvm-error`-free `erly-symbols` dependency for the `{error, closed}` atom;
it does not depend on `dreamvm-error`.)

## `socket_delivery` -- active-mode socket message registry (A7)

The `socket_delivery` module is the shared home for active-mode socket
delivery, sitting between the producer (the tokio reader tasks spawned by
`dreamvm-bif-inet` at L6 / `dreamvm-bif-ssl` at L7) and the consumer (the
scheduler's `run_one` at L7). It lives here, not in `dreamvm-port` (L7) beside
`PortTable`, because `dreamvm-bif-inet` (L6) cannot depend upward on L7: ports
are opened by the runtime, but sockets are opened inside the BIF crates, so the
shared table must sit *below* both producers. `dreamvm-resources` (L5) is the
lowest crate the inet (6), ssl (7), and sched (7) crates all already depend on
-- and a socket is exactly the kind of long-lived `Resource<T>` whose async
lifecycle this crate exists to coordinate. The module is sans-IO: it holds a
`std::sync::mpsc::Receiver` and an active-mode state machine
(`ActiveMode::{Passive, Once, Multi(n), True}`, mirroring `inet_drv.c`'s
`INET_CHECK_ACTIVE_TO_PASSIVE`), with no tokio and no `.await`; the tokio reader
task feeding the channel lives in the BIF crates. Public surface: `register`,
`arm`, `set_owner`, `active_mode`, `deregister`, `drain`, and the
`message_term` / `passive_term` term builders (which intern atoms via a caller
closure, keeping this module free of an atom-table dependency).

## Public API

```rust
// Marker trait -- blanket impl for T: Send + Sync + 'static.
pub trait ResourceState: Send + Sync + 'static {}

// Typed, ref-counted resource handle.
pub struct Resource<T: ResourceState> { /* priv */ }

impl<T: ResourceState> Resource<T> {
    pub fn new(value: T) -> Self;
    pub fn strong_count(&self) -> usize;
    pub fn is_closed(&self) -> bool;
    pub fn close(self);   // idempotent; runs T::drop immediately
    pub fn with_value<F, R>(&self, f: F) -> Result<R, ResourceError>
    where F: FnOnce(&T) -> R;
    pub fn as_resource_ref(&self) -> ResourceRef;
    pub fn type_name(&self) -> &'static str;
}

impl<T: ResourceState> Clone for Resource<T> { /* manual; no T: Clone bound */ }
impl<T: ResourceState> Debug for Resource<T> { /* shows type/closed/count */ }

// Type-erased handle for Term storage. Defined in dreamvm-term; re-exported here.
pub struct ResourceRef { /* priv; defined in dreamvm_term::resource */ }

impl ResourceRef {
    pub fn is_closed(&self) -> bool;
    pub fn close(&self);  // idempotent
    pub fn strong_count(&self) -> usize;
    pub fn type_name(&self) -> &'static str;
    pub fn ptr_eq(&self, other: &Self) -> bool;  // Arc identity check
    // Note: type_mismatch_error removed at v0.4 P1 (ResourceError is in
    // dreamvm-resources; ResourceRef is now in dreamvm-term which cannot
    // depend on ResourceError). Construct ResourceError::TypeMismatch directly
    // at BIF call sites; a convenience helper will land in a BIF-facing crate
    // at B2.
}

impl Clone for ResourceRef { /* via Arc clone */ }
impl Debug for ResourceRef { /* shows type/closed/count */ }

// Error type.
pub enum ResourceError {
    AlreadyClosed,
    TypeMismatch { expected: &'static str, actual: &'static str },
}

impl Display + Error for ResourceError {}
```

## Dependencies

At v0.4 P1: `dreamvm-term` (path dep). `ErasedResource` and `ResourceRef`
moved to `dreamvm-term` at P1 so that `Repr::Resource(ResourceRef)` can
live at layer 4 without inverting the dependency graph. `dreamvm-resources`
implements `ErasedResource` on its `ResourceInner<T>` and re-exports both
types for backwards-compat. No other DREAM-crate dependencies.

## Out of scope

### Out of domain

- **GC heap layout.** Where `ResourceRef` lives on the process heap
  is `dreamvm-gc`'s concern. `dreamvm-resources` owns the ref-count
  and drop logic; GC owns the allocation and collection mechanics.
- **Socket / file / DB handle implementations.** Per-resource-type
  BIFs land in their respective BIF crates (v0.3+). `dreamvm-
  resources` provides the generic `Resource<T>` substrate only.
- **NIF ABI.** NIFs as an external C interface are a v0.4+ concern
  per `docs/design/02-roadmap.md`. `dreamvm-resources` serves
  internal Rust BIFs only at v0.2.

### Deferred (with engineering reason)

- **`#[resource]` proc-macro.** v0.4+. Engineering reason: no
  internal consumer exercises the macro surface until
  `dreamvm-rust-process` lands (v0.3+); a non-trivial proc-macro
  without a real consumer is speculative infrastructure. The macro
  would generate explicit-close BIF wiring and the `Closed` variant;
  those are hand-wired at v0.2 in the handful of resource types that
  land.
- **Typed downcast from `ResourceRef`.**  v0.3+. Engineering reason:
  the only v0.2 consumers of `Resource<T>` are internal BIFs that
  hold `Resource<T>` directly (not through `ResourceRef`); no
  term-level downcast is needed until per-resource-type BIFs land.
- **Weak references / observer pattern.** v0.3+. Engineering reason:
  the only v0.2 consumers hold strong refs; weak-ref semantics require
  a use-case (e.g., process monitors over resource handles) that does
  not exist until v0.3 distribution work.
- **Per-resource-type type tags for Erlang introspection
  (`erlang:resource_info/2`).** v0.3+. Engineering reason: the BIF
  machinery to expose type metadata safely requires the `#[bif]`
  macro surface (B3) to be stable first; the metadata shape is
  spec'd there.
- **Differential oracle.** v0.2 C3 chunk. Engineering reason: oracle
  entries for resource lifecycle require atom/tuple term notation
  (C2 chunk) to express the resource-closed error in oracle form.

## Definition of done

- [x] `Resource<T>` defined with `new`, `clone`, `close`, `is_closed`,
  `with_value`, `as_resource_ref`, `strong_count`, `type_name`.
- [x] `ResourceRef` defined with `is_closed`, `close`, `strong_count`,
  `type_name`, `ptr_eq`. (`type_mismatch_error` removed at v0.4 P1;
  see Public API section note.)
- [x] `ResourceState` marker trait with blanket impl.
- [x] `ResourceError::AlreadyClosed` and `ResourceError::TypeMismatch`.
- [x] Explicit-close idempotent (Option-take; T::drop runs at most once).
- [x] Tombstone observable via `is_closed()` on all clones.
- [x] Drop coordination hook: `ResourceRef` backed by
  `Arc<dyn ErasedResource>` with `is_closed` / `force_close`; GC
  can wire it in at A6 without further changes to this crate.
- [x] 21 constructed-input unit tests: create / clone / drop / close /
  use-after-close / ResourceRef lifecycle / error display.
- [x] ADR 0005 7-item release-readiness checklist (Z3 walk: clean).

## Performance budget

- `Resource<T>` creation: one Arc allocation; acceptable for BIF
  call frequency.
- Ref-count increment/decrement (clone, close, drop): atomic ops;
  under 10ns on the hot path.
- `with_value`: one Mutex lock/unlock; under 50ns uncontended.
- Benchmarks: criterion harness (C4 chunk); resource-lifecycle
  baselines included.

## Test strategy

- **Constructed-input tests (21)**: create / access / close sequence;
  close is idempotent (T::drop runs exactly once); use-after-close
  returns `AlreadyClosed`; `ResourceRef::close` runs drop immediately;
  `strong_count` reflects all clone contributions; error Display.
- **Real fixtures**: deferred to C3. Resource lifecycle is
  transitively exercised by the B3 process BIF rewrite's end-to-end
  tests.
- **Differential tests against C BEAM**: C3 chunk; resource BIF
  error semantics verified against OTP's `enif_*` equivalents.

## Runtime stance

Sans-io. `Resource<T>` uses `Arc` and `Mutex` from `std`. No async,
no I/O. Per ADR 0002, layer-5 crates are foundation tier. The
`socket_delivery` registry (A7) preserves this: it holds a
`std::sync::mpsc::Receiver` and a state machine but performs no I/O and no
`.await`; the tokio reader task that feeds its channel lives in the socket BIF
crates, not here.

## Open questions

- **`strong_count` includes all Arc clones.** *(resolved in A5 fix
  pass: doc note added to `Resource<T>::strong_count`.)*
- **Re-entrant deadlock in `with_value`.** `with_value` acquires the
  `Mutex` guard. If a caller calls `with_value` from within the closure
  passed to `with_value` (re-entrant call on the same `Resource<T>`),
  the Mutex deadlocks. At v0.2 this cannot occur: BIF bodies are
  short and do not re-enter the resource they are borrowing. Revisit
  at v0.5 multi-tenant hardening when user-supplied BIF code may
  introduce re-entrant patterns. The re-entrant case is a programming
  error detectable by a `try_lock` + explicit error, but the API
  change is non-trivial. Severity: low at v0.2 single-tenant scope.

- **Mutex poisoning is treated as closed.** If a thread panics while
  holding the `ResourceInner` lock, the Mutex becomes poisoned. The
  current impl treats a poisoned lock as "closed" in `is_closed` and
  silently skips `force_close`. This is conservative (no double-drop)
  but may silently leak the resource if the panic didn't actually
  drop the value. Real-world impact: zero for v0.2 (single-tenant,
  no user-supplied BIF code). Revisit at v0.5 multi-tenant hardening.
  Severity: low for v0.2, tracked here for v0.5.
