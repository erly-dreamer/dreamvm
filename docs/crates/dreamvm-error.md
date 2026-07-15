# dreamvm-error

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-error` defines the low-level values shared by exception handling and
native BIF dispatch. It is a sans-I/O crate: it owns data and small synchronous
algorithms, while the interpreter and scheduler own execution.

The name reflects the crate's original center of gravity. Its current public
surface also includes native dispatch outcomes, mailbox-await requests, and
higher-order BIF continuation state. Those types live here because the process,
interpreter, macro-generated BIFs, and individual BIF crates all need a common
lower layer.

## BEAM exceptions

`Exception` is DREAM's process-local exception value. It carries:

- one of the three BEAM classes: `Error`, `Exit`, or `Throw`;
- `ExceptionFlags`, which preserves OTP's `freason` flag and prebuilt-reason
  index layout;
- the reason term;
- the typed `StackTrace` representation; and
- optional materialized terms needed for argument-bearing errors, EEP-54
  `error_info`, synthetic `undef` frames, uncaught error exits, and
  `erlang:raise/3`.

The prebuilt constructors reproduce OTP's reason shapes and reason-code
indices. They cover ordinary atoms such as `badarg`, structured reasons such
as `{badmatch, Value}`, and generic `error`, `exit`, and `throw` values. Both
interner-taking and interner-free forms exist. The latter use canonical,
content-addressed atoms when a dispatch shim has no atom-table reference.

`error/2` and `error/3` keep the caught reason separate from their argument
list. This differs from OTP's internal `fvalue` packing but preserves the same
observable stacktrace: the interpreter substitutes the arguments into the
innermost frame and, for `error/3`, attaches the EEP-54 metadata there.

`erlang:raise/3` stores its supplied trace in `provided_stacktrace`. The
interpreter uses that term instead of rebuilding a trace from the live call
stack. A missing tail-called function can also suppress the live raise-site
frame while retaining a synthetic `{Module, Function, Args, []}` frame. These
details are necessary for byte-for-byte stacktrace compatibility.

`OffHeapException` is the ownership-transfer form. Process-local `Term` values
may point into a process arena, so a dirty scheduler detaches every term before
sending an exception back to its owner thread. The receiving thread then
materializes an ordinary `Exception`. With `unsafe-arena` enabled,
`Exception::detach_from_arena` and `term_roots_mut` provide the corresponding
copying-collector boundaries.

## Stack traces and catch frames

`StackTrace` is a bounded, most-recent-first sequence of typed `StackFrame`
values. Its default capacity is eight frames, matching OTP's default.
`StackFrame` can describe a BEAM frame with an interned source location or a
native Rust frame with a static name.

The interpreter's primary BEAM stacktrace path materializes
`[{Module, Function, ArgsOrArity, Location}, ...]` directly from live call
state and loaded line metadata. The typed `StackTrace` remains part of the
exception representation and is covered independently, but it is not a second
source of truth for live interpreter frames.

`CatchFrame` records the bytecode label and process-stack, Y-stack, and heap
watermarks captured at a `try` entry. `dreamvm-interp` pushes, finds, and
unwinds these frames. This crate only defines the shared shape.

## Native dispatch outcomes

`NativeOutcome` is the internal result protocol for stateless native BIF
dispatch:

- `Return(Term)` continues with a value;
- `Except(Exception)` raises;
- `Trap(Future)` parks on asynchronous work;
- `AwaitMailbox(MailboxAwait)` parks on a narrow runtime-managed selective
  receive; and
- `ApplyFunCall` transfers a higher-order BIF continuation to the interpreter.

The type is public because it crosses crate boundaries, but hidden from the
application SDK. It deliberately is not `Clone`: a trap future and a resumed
mailbox continuation are single-owner computations. `into_sync_result` is only
for callers that already know an outcome cannot park; it panics on an
asynchronous or higher-order variant.

`BifFn` is the canonical stateless BIF function-pointer type.
`BifRegistration` is the link-time inventory record emitted by `#[bif]` and
collected into the runtime dispatch table. A registration carries the MFA,
function pointer, and either a constant reduction cost or a dynamic `BifCostFn`.
`BifDeclaration` is the smaller, execution-independent MFA record submitted by
every `#[bif]` form. Its shared inventory lets NIF wrapper declarations verify
one exact native surface across the stateless, environment, and process
dispatch inventories.

Whole-term algorithms that learn their work only while traversing use
`extra_reductions`. A body records its observed work in thread-local state and
the accounted dispatch path drains it immediately after return. This is a
synchronous-dispatch mechanism; a yielding body must carry its accounting in
its continuation instead.

## Native mailbox awaits

`MailboxAwait` describes a runtime-owned selective receive over at most two
reference-shaped keys. Matching is intentionally narrow: equality at the fixed
positions used by `{Ref, Reply}`, `{'DOWN', Ref, ...}`, and timeout messages.
No user predicate runs while the scheduler scans an inbox.

An await may return the raw runtime result, decode the built-in `get_state`
protocol, or invoke a single-use internal continuation. Optional cleanup owns
the monitor and reply alias that the protocol created. Every terminal path—
message, timeout, or interruption—must release that routing state.

Application code should normally use a `Fiber`, `Thread`, task, or typed
service instead of constructing this protocol. It exists for scheduler-bound
native specialists that must suspend the calling BEAM process without blocking
its scheduler.

## Higher-order BIF continuations

`ApplyFunContinuation` holds the resumable state for higher-order lists, maps,
and ETS operations. The driver logic remains in the owning BIF crate and the
interpreter; this crate provides the common tagged union so a process can hold
it without creating a dependency cycle.

Every variant that stores a `Term` must participate in `term_roots_mut`. Under
the arena collector, `detach_off_heap` also makes the saved snapshot independent
of process heap movement before it survives another scheduler slot. Adding a
variant therefore requires updating the tracing and detachment paths in the
same change.

This is the main design pressure in the crate. Continuation variants mention
lists, maps, and ETS operations even though those algorithms do not belong to
exception handling. Moving them requires a lower shared execution-protocol
crate without introducing same-layer cycles; until that refactor earns its
cost, keeping the dependency graph valid is more important than a perfectly
narrow crate name.

## Application configuration errors

`AppEnvLookupError` preserves the concrete source of an application-config
lookup failure without exposing interpreter or ETS error types through the
typed SDK boundary. Absence remains a normal optional result; this type means
the runtime lookup itself failed.

## Layer boundaries

This crate depends only on `dreamvm-term`, canonical identities from
`erly-symbols`, link-time `inventory`, and `smallvec`. It must remain free of
Tokio, I/O drivers, scheduler ownership, and interpreter dispatch.

The following behavior belongs elsewhere:

- bytecode unwinding and live stacktrace materialization: `dreamvm-interp`;
- process links, monitors, and exit-signal propagation: `dreamvm-process` and
  the scheduler;
- BIF authoring and panic isolation: `dreamvm-bif-macro` and
  `dreamvm-bif-traits`;
- concrete higher-order algorithms: their lists, maps, or ETS crates; and
- crash reports and logging sinks: the logging and operations layers.

`unsafe-arena` only enables ownership operations needed by the optional arena
collector. It forwards to `dreamvm-term/unsafe-arena` and is off by default.

## Verification

Constructed-input tests cover exception classes, every flag bit and prebuilt
reason index, constructor shapes, bounded stacktrace behavior, source-preserving
application errors, and ownership helpers. The committed exception oracle
checks class and reason shapes captured from the pinned OTP:

```bash
cargo test -p dreamvm-error
cargo test -p dreamvm-error --doc
cargo xtask gen-exception-oracle
```

End-to-end stack unwinding, supplied traces, mailbox awaits, higher-order BIF
resumption, and off-heap exception transfer are tested in their interpreter and
scheduler owners. Changes to any cross-slot term field need those integration
tests in addition to this crate's unit suite.

Run `just gate` before committing and `just preflight` at an integration
checkpoint.
