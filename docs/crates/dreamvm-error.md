# dreamvm-error

Layer: 5

## Purpose

`dreamvm-error` defines the values shared by BEAM exception handling and
native BIF dispatch. It is a synchronous, sans-I/O crate: the interpreter and
scheduler execute these protocols, while this crate owns their common data.

The name reflects the crate's original focus. Native outcomes and resumable
BIF state also live here because the process, interpreter, macro, and BIF
crates all need them from a lower layer.

## Exception contract

`Exception` is the process-local BEAM exception value. It carries:

- the `Error`, `Exit`, or `Throw` class;
- OTP-compatible `freason` flags and a prebuilt reason-code index;
- the caught reason term;
- typed stack frames; and
- optional terms used by `error/2,3`, EEP-54 metadata, synthetic `undef`
  frames, uncaught errors, and `raise/3`.

Named constructors such as `badarg`, `noproc`, `badmap`, and `notsup` produce
OTP's expanded reason and preserve its reason-code index. `error`, `exit`, and
`throw` accept arbitrary reasons. New runtime code should use a named
constructor whenever OTP defines a corresponding `EXC_*` code; constructing
the same atom through generic `error` loses that metadata.

`error/2` and `error/3` keep the caught reason separate from the top-frame
argument list. The interpreter uses the extra fields to reproduce OTP's
observable stacktrace. `raise/3` stores its supplied trace verbatim rather than
rebuilding one from the live call stack.

An innermost frame OTP reports for a runtime path that has no BEAM callee frame
travels in one of two slots. Almost every such frame is an MFA, and
`with_synthetic_top_frame` carries it as module, function, and args-or-arity so
the stacktrace builder keeps the location slot under its own control. The
exception is a frame OTP does not shape as an MFA at all:
`error_handler:crash(Fun, Args)` reports `{Fun, Args, []}` for a local fun whose
module has no current generation, three elements naming the fun value.
`with_prebuilt_top_frame` carries such a frame already assembled and the builder
emits it verbatim. At most one of the two is set, and
`undef_with_lambda_frame` is the named constructor that pairs the second with
`undef`.

`ExceptionFlags` exposes read-only diagnostics for OTP's packed layout. Raw
flag and reason-code mutation is crate-private so a caller cannot silently set
class bits, reserved bits, or an undefined code index.

## Ownership

In current production, an ordinary `Exception` may contain terms backed by a
process arena and must not cross an ownership boundary unchanged.
`OffHeapException::detach` copies every term into owned storage;
`into_exception` materializes it for the receiving owner. Dirty scheduler work
uses this pair. The selected migration replaces that dirty and trap transfer
with `OwnedException` in V1a.

With `unsafe-arena` enabled, `Exception::detach_from_arena` performs the same
copy for an escaping in-place exception. `term_roots_mut` visits every
collectable term so the copying collector can trace and rewrite it. Adding a
term field requires updating all three paths and their completeness tests.

`StackTrace` holds at most eight most-recent-first typed frames, matching OTP's
default. The interpreter's live stacktrace builder remains the source of truth
for BEAM-visible frame materialization. `CatchFrame` records the label and
stack/heap watermarks needed by interpreter unwinding; this crate does not
perform that unwind.

## Native dispatch

`NativeOutcome` is the internal BIF result protocol:

- `Return` continues with a term;
- `Except` raises an exception;
- `Trap` parks on asynchronous work;
- `Yielding` retains bounded CPU work for the next runnable scheduler turn;
- `AwaitMailbox` parks on a runtime-managed selective receive; and
- `ApplyFunCall` resumes a higher-order BIF after its callback runs.

The type is public only because it crosses crate boundaries and is hidden from
the application facade. It is not `Clone`: trap futures and mailbox
continuations are single-owner computations. `into_sync_result` is a test and
harness convenience for BIFs known to be synchronous; using it on a parking or
yielding outcome is a caller invariant violation and panics.

`YieldingBifContinuation` is the process-owned protocol for bounded CPU work.
Each `resume` reports reductions for the completed slice and either yields or
returns a term or exception. It also enumerates every retained term through
`term_roots_mut`, allowing the scheduler's collector to trace and rewrite the
state between turns. These continuations remain runnable; they are not async
trap futures and do not enter `TrapWaiting`. `term_root_count` is the immutable
exact-count half of the same contract: it must not change continuation state
and must equal the next complete mutable enumeration. The scheduler reserves
from that declaration and rejects the inventory before collection if they
disagree.

`DeferredMessageBuilder` is the corresponding internal protocol for a message
whose payload must be constructed directly in the receiving mailbox's
residency. Each bounded slice reports its reductions and roots; completion
replaces an arrival-ordered signal placeholder with one or more messages. The
builder is deliberately not `Send`, so the process stays on its owner scheduler
until construction finishes. The socket parser or other producer owns the
algorithm; this crate owns only the cross-layer continuation vocabulary. Its
`term_root_count` has the same immutable, exact, enumeration-checked contract
as a yielding continuation.

`MailboxAwait` matches refs only at the fixed positions used by OTP reply,
monitor, and timer messages. It never runs a user predicate while scanning a
mailbox. One- and two-ref protocols stay allocation-free; larger ref sets are
supported. Cleanup state owns any monitor or reply alias created by the
protocol and must be released on match, timeout, or interruption.

### Selected term-boundary migration

V1a keeps resident and suspended ownership as separate protocols.
`Exception` term fields become resident `ExecutionWord` roots.
`OwnedException` has the same BEAM-visible information but stores every term
field as `OwnedTerm`; it is the only exception shape a future or detached
completion may own.

`TrapFuture` is a `Send` future whose output is exactly one of:

```text
TrapCompletion::Owned(Result<OwnedTerm, OwnedException>)
TrapCompletion::Resume(Box<dyn ResumeRecipe + Send>)
```

`ResumeRecipe` owns typed `Send + 'static` plain data and may own exact detached
resources. It consumes itself under `ResumeContext<'_>`. That context supplies
the exact destination and a `TermBuilder`. The recipe installs its result and
returns only the `Returned` or `Raised` disposition. It cannot return or retain
an `ExecutionWord` or borrowed `TermRef`. Generic producer helpers require
every capture and builder to satisfy the exact owned `Send + 'static` contract,
so resident word capture fails at the type boundary. This preserves both
efficient producer forms: a complete owned graph, or typed data and detached
resources constructed or transferred only after scheduler re-entry.

The process's `MailboxAwait` state owns one move-only `MailboxResumeRecipe`
while parked, beside reference identities, deadline, cleanup authority, and
scan state. The recipe contains no raw `ExecutionWord` or `TermRef`, but may own
typed plain data and exact detached resources. It has zero mutable process-word
roots; zero-root does not mean scalar-only or ownership-free.

Resolution takes the complete await state before the recipe consumes exactly
one of `Message(TermRef<'_>)`, `TimedOut`, or `Interrupted` under the same
`ResumeContext`. Successful installation commits builder transfers.
Construction failure, panic containment, or destination-install failure rolls
back unpublished allocations and releases acquired or untransferred resources
once. Cancellation and process exit take and drop the recipe without invoking
it. Await-install failure consumes and retires the candidate recipe exactly
once, returns a typed failure without the recipe, and leaves no parked owner.
Raw and state-returning built-ins
construct through the context builder. The old raw trap and mailbox-result
constructors are deleted in the V1a migration build; neither trap nor mailbox
await support is disabled.

`YieldingBifContinuation` and `DeferredMessageBuilder` remain non-`Send`,
process-owned state. Their term fields become resident execution-word slots,
and `term_root_count` must equal the next complete mutable root enumeration.
They do not become opaque futures or Fragment owners.

`ApplyFunContinuation` stores resumable state for higher-order list, map, and
ETS operations. Algorithm drivers live in their BIF crates. Every stored term
must pass through `visit_term_roots_mut`; the visitor avoids collector-time
iterator allocation. The arena build also detaches the continuation before it
survives another scheduler slot. `term_root_count` is exhaustive over the same
typed variants and supplies the scheduler's nonmutating capacity declaration.

`BifFn`, `BifRegistration`, `BifVisibility`, and `BifDeclaration` are the
shared stateless-BIF inventory vocabulary. `BifVisibility` distinguishes an
ordinary externally resolvable body from an OTP-style private NIF helper that
only its loaded module's local stub may bind. `BifCostModel` is the executable
descriptor vocabulary:
`Constant` holds flat costs and `NativeCallback` holds both the dynamic callback
and its authored expression. Keeping the expression with the callback gives
dispatch and census code one authoritative representation. `extra_reductions`
lets a synchronous whole-term walk report work discovered by its single
traversal. Charges saturate at `u32::MAX` and are drained immediately after
dispatch.

`BifCostMetadata` is the cold audit vocabulary attached to registrations. It
records `DeclaredBifCostProvenance`, `ReductionChargeOwner`, `BifSchedule`, the
authoring surface, and the source cost expression's kind. Non-callback source
spelling lives there; a dynamic expression lives only in
`BifCostModel::NativeCallback`. The metadata has const constructors and
deliberately has no `Default` implementation. Manual registrations that cannot
supply the source evidence are marked legacy and incomplete. It is descriptive:
runtime dispatch does not branch on it. `EmbeddedBifCostOverlay` is the narrow
construction-time exception: its resolver reads the declaration axes once to
admit only normal, descriptor-owned DREAM defaults, then returns an executable
model plus `SourceExplicit`, `EmbeddedOverlay`, or `SourceDefault` provenance.
Its exact key is pole + MFA + native package + Rust origin.

`BifRegistration` also retains its declaring Cargo package and Rust module path
so an executable-level census can distinguish linked declarations without
using function-pointer addresses. Cross-inventory composition belongs to the
executable composition root, not this foundation crate.

## Other public types

`AppEnvLookupError` preserves a concrete runtime source without exposing
interpreter or ETS error types through application-configuration APIs. A
missing application key remains an ordinary optional result; this error means
the lookup itself failed.

## Deferred

- Migrate workspace uses of the historical `*_no_interner` constructors to
  the clean names, then remove the hidden aliases. The old atom-interner API
  was unused and has been removed.
- Replace generic `Exception::error(atom)` calls with named constructors where
  OTP defines a prebuilt code. Crypto contains many historical `badarg` and
  `notsup` examples; the visible reasons are correct, but their internal
  reason-code metadata is currently zero.
- Decide whether `Exception`'s public fields should become read-only accessors
  plus focused builders. Direct mutation is useful to the interpreter today,
  but it also permits inconsistent flag/optional-field combinations.
- Revisit a lower shared execution-protocol crate if continuation growth makes
  the current `dreamvm-error` placement harder to understand than the added
  crate and dependency edges.

## Out of scope

- Bytecode unwinding and live frame materialization belong to
  `dreamvm-interp`.
- Link, monitor, signal, and mailbox execution belong to `dreamvm-process` and
  the scheduler.
- BIF authoring, argument decoding, and panic isolation belong to the BIF
  macro and traits crates.
- Crash reports and logging sinks belong to the operations layers.

## Verification

Unit and integration tests cover every defined reason code used by a public
constructor, reason shapes, primary flags, bounded stacktrace behavior,
ownership round trips, complete root traversal, application-error sources,
and reduction accounting. The committed oracle checks exception class and
reason shapes against the OTP version pinned in `mise.toml`.

Run:

```bash
cargo test -p dreamvm-error
cargo test -p dreamvm-error --features unsafe-arena
cargo test -p dreamvm-error --doc
```

End-to-end unwind, mailbox-await, CPU-yielding, and higher-order continuation
behavior is covered by the interpreter and scheduler suites. Run `just gate`
before committing.
