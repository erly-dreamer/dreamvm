# Restore and preserve Rustler compatibility through runtime delivery

## Current boundary

The high-level Rustler 0.37.4 profile has earlier unchanged-source stock
Rustler/DREAM certification. Linked application callbacks execute through current module-load and
normal/dirty owners. An external Rustler-only consumer uses the public VM
builder to load a real wrapper and checks return, exceptions, dirty CPU/I/O
resource identity, repeated-load rejection, and VM isolation against the same
source on stock Rustler 0.37.4 and pinned OTP. The
[public native-function reference](../reference/rust-sdk/native-functions.md)
describes that available surface. Exact intended APIs, caveats, and
declines remain in the [shim ledger](rustler-shim-ledger.md). This plan restores
and protects that compatibility contract while
[shared runtime delivery](runtime-architecture-ceiling-removal.md) changes
ownership, mailbox, continuation, and native execution boundaries.

The ledger remains the compatibility-profile authority consumed by inspection
tools. It is not proof that the current application runtime can invoke every
listed surface. Restoration must reconcile inspection, current availability,
and actual selected-runtime evidence. Do not advertise a newer Rustler version
without its own source and oracle qualification.

## Restore the application consumer

Use the shared Rust-function registration and callback work in the
[interop plan](rust-beam-process-convergence.md#application-rust-functions-and-compatible-nifs).
Extend the existing unchanged-source linked function and resource consumer
through remaining generation, resource-terminal, and lifecycle cases. Reuse
the stock OTP oracle to qualify the changed C1 ownership and scheduler boundary. Codec unit tests and the old owning-term program do not
qualify that activation.

Linked Rust callbacks do not require broad JIT/AOT coverage. General callback
reentry uses the same process-owned parent as interpreted apply. Evaluate the
upstream-version choice early enough to avoid restoring one generated API only
to replace it immediately. Common callback/ownership work can proceed while
that comparison runs. If an upgrade is selected, qualify it in the same public
activation; the old certification does not certify the newer source surface.

## Contracts to preserve

- Rustler calls are gated by the exact activated module, VM, and generation.
  Current external calls and retained local calls keep their distinct code
  semantics. Reload cannot skew admission and body authority.
- Call arenas and dirty workers receive explicit exact-VM capability. No
  ambient current VM, handleless thread, raw term constructor, or arbitrary
  environment copy becomes an ownership shortcut.
- Unchanged dirty Rustler bodies run to completion once admitted. Caller death
  may discard completion; it does not retrofit cancellation into the body.
  DREAM-native dirty cancellation remains its own explicit contract.
- Owned values and resources retain exact provenance and final-owner lifetime
  across workers, callbacks, reload, and teardown. Borrowed process terms never
  escape into a worker or parked continuation.
- Resource destructor, down, monitor, resource-backed binary, duplicate load,
  rollback, and two-VM behavior retain their qualified ordering and once-only
  terminals. Final thread requirements are honored.
- Normal scheduling, consume_timeslice, codec errors, ETF, and panic containment
  match the supported compatibility profile. Physical instruction counts do
  not invent reductions.
- Compatibility-only generated hooks remain private in authority and confined
  to the Rustler facade. DREAM-native callers use the canonical shared API.

## Use the joint interop consumer

When the Rustler boundary is affected, extend the same process-owned operation
with a supported compatible callback or resource. Reuse the existing stock
oracle and focused terminal/generation cases. General Rust-to-BEAM reentry must
not preserve a heap borrow or execute a second caller beneath the Rustler Env.
A bounded leaf optimization needs actual effect and lifetime facts.

Measure pure-BEAM and DREAM-native controls alongside the compatible path when
shared helper, allocator, or root work changes. Costs which serve compatibility
belong on the compatible path rather than every process or BIF.

## Scope boundaries

The high-level profile does not reproduce the general C erl_nif ABI, dynamic C
resource calls, raw NIF_ENV/NIF_TERM constructors, ERTS allocator, handleless
OwnedEnv/SavedTerm, or arbitrary-thread handleless send. Existing explicit
VM/process handles and canonical owned values remain the supported alternative.
Native code remains trusted in-process code, not a hostile-tenant sandbox.

A new requested surface or upstream version needs a concrete consumer, exact
source comparison, unchanged-source oracle, resource/VM/generation assessment,
and public support update. Runtime recovery is not a reason to silently widen
that contract.

## Upstream-version decision still open

Evaluate the previously identified Rustler 0.38.0 surface against the certified
0.37.4 profile: OTP 29's NIF 2.18 and Term::size, changed UTF-8 atom-creation
signatures, and removed deprecated codegen features. Recheck the exact upstream
sources when taking this work; a version number alone does not define support.
The [ecosystem corpus](conformance-corpus-breadth.md) records the symmetric
NIF-version build mismatch rather than a DREAM-only runtime failure.

A selected upgrade updates the shim, generated ABI, supported rows, public
guidance, external consumers, and corpus anchor together. Existing runtime
recovery does not silently abandon this decision or certify the new version.

## Integration

Use focused affected oracle and lifecycle checks while iterating. At a shared
boundary cutover, include external generated consumers, feature composition,
resource and dirty-worker terminals, and supported source compatibility.
Preserve the established dedicated ported-NIF and integrated release checks.
Do not rerun the full certification program for an unrelated inline attribute.

Owning details remain in the [shim scope](../crates/dreamvm-rustler-shim.md),
[resource finalization design](../design/native/rustler-resource-finalization.md),
[public choice guide](../guides/rustler-vs-native.md), and ledger. Source history
retains the completed implementation and certification packages.
