# Restore and preserve Rustler compatibility through runtime delivery

## Current boundary

The high-level Rustler 0.37.4 profile has earlier unchanged-source stock
Rustler/DREAM certification. Linked application callbacks execute through current module-load and
normal/dirty owners. An external Rustler-only consumer uses the public VM
builder to load a real wrapper and checks return, exceptions, dirty CPU/I/O
resource identity, repeated-load rejection, and VM isolation against the same
source on stock Rustler 0.37.4 and pinned OTP.

The same linked consumer also exercises independent same-target resource
monitors, exact-token demonitor, callbacks and dirty inspection under retained
old code, final-owner monitor cancellation and separate live VMs. Its unchanged
Rustler source and committed BEAM control agree on stock Rustler 0.37.4 and
pinned OTP. These cases protect that existing resource contract; they do not
recertify every ledger row under the current runtime.

The [public native-function reference](../reference/rust-sdk/native-functions.md)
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
[native-function guide](../guides/native-functions.md).
Extend the existing unchanged-source linked function and resource consumer
through remaining generation, resource-terminal, and lifecycle cases. Reuse
the stock OTP oracle to qualify the changed C1 ownership and scheduler boundary. Codec unit tests and the old owning-term program do not
qualify that activation.

Linked Rust callbacks do not require broad JIT/AOT coverage. DREAM-native
process-aware callbacks use the same process-owned parent as interpreted
apply; Rustler 0.37.4's `Env` has no corresponding owned-call API. That native
entrypoint does not replace Rustler lifecycle and generation qualification.
The source profile remains 0.37.4 under the decision below. A future upgrade
must qualify its concrete consumer through the same public activation; the old
certification does not certify the newer source surface.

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
oracle and focused terminal/generation cases. Every Rustler `Env` and borrowed
term stays inside its call. The separate DREAM-native owned-call API cannot
retain that borrow or select a second caller beneath the Rustler environment.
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

## Retain the Rustler 0.37.4 profile

Keep the supported source profile at 0.37.4 during this runtime delivery arc.
The unchanged linked Rustler consumer also compiles against the exact published
`rustler` and `rustler_codegen` 0.38.0 packages. Its normal/dirty callback,
resource, and retained-generation stock-OTP controls pass with that version.
Those shared APIs do not exercise the new source surface, so this evidence
supports retaining the restored workflow without selecting a package upgrade.

The [upstream changelog](https://rustler.hexdocs.pm/changelog.html#0-38-0-2026-05-25)
and [exact 0.38.0 source](https://docs.rs/crate/rustler/0.38.0/source/src/)
identify the additional qualification needed for a concrete 0.38 consumer:

- `Term::size` adds the NIF 2.18 feature chain and OTP 29 term-size semantics.
- New UTF-8 and existing-atom constructors depend on NIF-version selection.
  The retained deprecated `try_from_bytes` and `try_from_str` also change a
  missing atom from `Ok(None)` to `Err(BadArg)`; this is a behavior change,
  not merely a spelling change.
- `NewBinary::from_iter` and binary serde sequence decoding add construction
  and conversion laws absent from the current qualified profile.
- Codegen removes the deprecated explicit function array in `init!`. New raw
  resource-pointer exposure remains outside DREAM's high-level C-ABI boundary.

A future upgrade needs a consumer of these differences and unchanged-source
stock/DREAM oracles before changing the package identity, feature graph,
generated entry, supported ledger rows, public guidance, and corpus anchor
together. The [ecosystem corpus](conformance-corpus-breadth.md) still records
NIF-version build mismatches separately from DREAM runtime failures. Broader
current-runtime certification continues against 0.37.4; it does not require
this source-profile change.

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
