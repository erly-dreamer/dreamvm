# Native code inside DREAM

Status: Current.

This document describes the runtime boundary used by built-in functions,
compiled-in Rust replacements for NIF-backed modules, and native Rust
processes. It is a maintainer reference for the current implementation. Rust
application developers should start with the [Rust interop guide](../README.md)
and depend on `dreamvm-native` rather than the crates named here.

The main decisions are:

- [ADR 0025](../../decisions/0025-rust-native-nif-boundary.md): DREAM uses a
  Rust-native boundary and does not load arbitrary C `erl_nif` libraries.
- [ADR 0029](../../decisions/0029-rust-interop-architecture.md): `Env` is a
  non-suspending BIF context; resumable application code runs in a process
  home such as `Fiber`.
- [ADR 0030](../../decisions/0030-exit-interrupt-narrowing.md): exit signals poll
  an in-flight trap once before abandoning it.
- [ADR 0031](../../decisions/0031-native-selective-receive.md): native selective
  receive is process state, not a future that borrows a mailbox.
- [ADR 0033](../../decisions/0033-fiber-tier-unsafe-send-and-park-arms.md): fibers
  provide blocking-looking Rust on a VM-owned stack.

## The boundary at a glance

The boundary has three distinct authoring surfaces:

- A pure `#[bif]` body reads arguments and returns a value without receiving
  an `Env`.
- A stateful `#[bif]` body can request `&mut dyn EnvOps` for non-suspending VM
  effects such as sending, linking, monitoring, timers, registration, and
  reduction accounting.
- A native process runs as an async task, bounded OS thread, scheduler fiber,
  typed service, or the internal in-scheduler specialist. These processes own
  real pids and use the typed API exported by `dreamvm-native`.

`NativeOutcome` is the runtime protocol joining BIF dispatch to the
interpreter. It is public only because several internal crates must name it;
it is not an application-facing result type.

```text
#[bif] body
    |
    +-- value or exception --------------------> resume bytecode
    |
    +-- async trap ----> Process.pending_trap --> resume bytecode
    |
    +-- CPU yield -----> ProcessImpl continuation -> runnable next turn
    |
    +-- mailbox await -> Process.mailbox_await -> resume specialist

native process body
    |
    +-- typed send/call/receive through its process-home handle
    |
    +-- Fiber park desire -> scheduler-owned Process state -> Fiber resume
```

Keeping these surfaces separate matters. A BIF activation has no durable Rust
stack to resume, while a fiber does. Hiding that difference behind a nominally
suspendable `Env` produced an API that could not be constructed or used
correctly, so the public suspension markers were removed before 1.0.

## BIF entry and `Env`

The `#[bif]` macro chooses the entry shape at compile time. Pure BIFs stay on
the bare value path and do not construct an `Env` or match an outcome enum on
their hot path. BIFs that can raise, trap, or invoke a higher-order
continuation use the full dispatch path.

`Env` lives in `dreamvm-bif-traits`. Its two lifetimes separate the borrow of
the activation from the lifetime carried by the process context:

```rust,ignore
Env<'activation, 'context, Process, NoSuspend>
```

The runtime constructs only the non-suspending BIF form. Lower-layer BIF
crates normally see it through the object-safe `EnvOps` trait because they
cannot name the interpreter's concrete process context. The methods are thin
forwards into the executing process and its `ProcessBifCtx`; they do not own a
second implementation of process semantics.

Term construction does not borrow `Env`. Constructors use the active slot's
term arena, which lets a BIF interleave term building and VM effects without
holding a heap-builder borrow across a call.

`Env::apply` is synchronous re-entry. It runs a user function on the caller's
process and reduction budget and cannot park the activation. Code that needs
to wait should use an async trap helper or move into an appropriate native
process home.

## The internal outcome protocol

`NativeOutcome` lives in `dreamvm-error` and has six runtime cases:

- `Return(Term)` completes normally.
- `Except(Exception)` raises in the caller.
- `Trap(Future)` parks the process until asynchronous work completes.
- `Yielding(Continuation)` keeps bounded CPU work runnable across turns.
- `AwaitMailbox(MailboxAwait)` installs a reference-shaped selective receive.
- `ApplyFunCall` transfers a higher-order BIF continuation back to the normal
  dispatch loop.

The enum is deliberately not `Clone`: a trap future is live single-owner
state. Its manual `Debug` and equality implementations avoid inventing an
identity for that future.

Ordinary BIF authors return the type accepted by `#[bif]`; the generated shim
folds values and exceptions into this protocol. Runtime BIF implementations
construct the resumable cases when needed. Application code does not
exhaustively match `NativeOutcome`.

## CPU-yielding BIFs

An unbounded native loop cannot become fair by charging reductions only after
it returns. `YieldingBifContinuation` gives such a BIF explicit owned state and
a bounded `resume` operation. Each step reports the reductions for work it has
already completed and either yields again or finishes with a term or exception.

The interpreter retains this state on `ProcessImpl` and resumes one step at
slot entry. An unfinished step uses the ordinary runnable yield path, so sibling
processes can run; it does not park in `TrapWaiting`. The scheduler includes
every term returned by `term_roots_mut` in the process's collector roots. Call,
tail-call, exception, and spawned-BIF control flow all converge on the same
resume path. A task with an installed continuation is temporarily pinned to its
scheduler because the owned state may contain process-arena terms and is not
`Send`; normal migration resumes when the operation completes.

`jiffy:encode/1,2` is the first producer. Its explicit encoder stack slices by
output bytes according to jiffy's `bytes_per_red` contract. Decode remains a
known residual because its parser and precise error locator still run as one
synchronous operation.

## Asynchronous BIF traps

A blocking BIF must never wait on the scheduler thread. Socket, TLS, file, and
other asynchronous producers instead start work on the Tokio runtime and
return a trap future. The interpreter stores it in `Process::pending_trap` and
parks the caller as `TrapWaiting`.

The shared trap helpers in `dreamvm-bif-inet::trap` enforce two ordering
rules:

- Store the producer result before publishing the completion wake.
- Build process-owned result terms when the scheduler polls the completed
  trap, not on the worker thread.

The first rule prevents a lost-wake race. The second keeps cons cells and other
process-owned data in the resuming process's young region when the copying
collector is enabled. A worker may produce plain owned bytes or another
detached value; it must not retain a term that points into a collectable
process heap.

The scheduler polls published trap candidates with a no-op waker. Ordinary I/O
traps remain published while pending; their producer also wakes an idle
scheduler when the result slot is filled. A ready result is copied into the
resuming process's region and placed in `X[0]`; a ready exception is installed
for the interpreter to raise.

Off-slot calls are a separate mode used by unit tests and synchronous tooling.
The shared helpers either drive the operation synchronously when their
contract permits it or return a typed error when no runtime is available.
Dirty blocking work is offloaded only when a multi-thread runtime and owning
process attribution are both present. This prevents a current-thread runtime
from waiting on work it cannot drive.

If a producer task ends without filling its result slot, the I/O helpers use
the normal closed result shape and emit a warning. That preserves the caller's
protocol while keeping an unexpected task death visible in logs.

### Exit signals while trapped

A fatal or direct `exit/2` signal may arrive while a process is waiting on an
operation that will never complete, such as an accept on a socket being torn
down. DREAM polls the trap once:

- A completed operation keeps its actual result or exception.
- A still-pending operation is abandoned with the operation's closed result,
  then the process resumes and handles the exit signal.

The second case deliberately favors prompt shutdown for direct exits. A trapped
linked exit remains queued until the I/O completes, matching OTP's ordering
between a process's last message and its linked EXIT. This matters when the
trapping process is itself inside a send: abandoning the send can report
`{error, closed}` after the bytes were written and make the caller close the
protocol before its terminator. Stock OTP has different behavior for dirty
NIFs, yielding BIF continuations, and message-driven I/O;
[ADR 0030](../../decisions/0030-exit-interrupt-narrowing.md) records the
comparison and the remaining deviation.

## Native selective receive

`AwaitMailbox` supports the small set of internal protocols that wait for
reply, monitor, or timer references. It is not a boxed future: a `Send +
'static` future cannot borrow the resident mailbox.

The interpreter installs `MailboxAwaitState` on the process. Its specification
contains up to two watched refs and an optional deadline. `Inbox::take_matching`
matches reference equality only at the fixed positions used by OTP reply
envelopes:

- `{Ref, Reply}`
- `{'DOWN', Ref, ...}`
- `{timeout, Ref, ...}`

No user callback runs while the scheduler scans the inbox. A watermark avoids
rescanning old arrivals, while an inbox removal counter forces a conservative
rescan after concurrent removals. Removing a match does not move the bytecode
selective-receive save pointer.

`trap_wants_mailbox` marks a trap that should be republished by mailbox,
signal, monitor, or timer events. A plain I/O trap leaves the flag clear and
does not wake merely because a message arrived. Deadlines use an
`AwaitTimeout` timer carrying a unique ref; a stale timer cannot complete a
later await.

The result is delivered at slot entry. A raw await returns the selected
message, `timeout`, or `interrupted`. An internal specialist can instead attach
a single-use continuation. It receives an owned match, timeout, or interruption
event and returns the final term or exception before bytecode continues.
Protocol-owned monitors and aliases are released on every terminal path before
that continuation runs. No continuation runs during the inbox scan.
[ADR 0031](../../decisions/0031-native-selective-receive.md) defines the exact
precedence and cleanup rules.

## Fibers

A fiber is a real DREAM process whose Rust body runs in a stackful coroutine.
Its `Fiber` handle provides blocking-looking operations such as `recv`,
`recv_refs`, `call`, `sleep`, and process effects. Each operation records a
park desire and yields to the scheduler. The scheduler translates that desire
into ordinary `Process` state and later resumes the coroutine with an owned
result.

The whole coroutine is stored as the process's pending trap, but fibers are
not blind-polled. After a fiber records a mailbox or timer wait, it leaves the
published trap set. The corresponding event republishes it. This lets an idle
VM sleep instead of scanning every parked fiber on every scheduler pass.

Fiber values that survive a park are detached from collectable process heaps.
Received messages are represented by owned deliveries, so keeping one across
a later call or sleep does not retain a dangling heap reference. A fiber is
pinned to the scheduler thread that first polls it; stacks do not migrate.

Use fibers when blocking-looking control flow materially improves the code.
Use async or thread homes for libraries already shaped around those execution
models, and typed services for callback-shaped state machines. The
[process homes guide](../../reference/rust-sdk/process-homes.md) gives the application-level
choice.

## Higher-order BIF continuations

Higher-order BIFs such as `lists` operations cannot recursively call an
arbitrary closure and assume it will remain synchronous. The resumable path
sets up the closure's normal bytecode entry, stores an `ApplyFunContinuation`,
and returns `ApplyFunCall`. The closure then runs through ordinary preemptible
dispatch. When it returns, the scheduler resumes the BIF's saved iteration
state.

The remaining synchronous `apply_fun` path is depth-limited and returns a
catchable resource error rather than overflowing the native stack. It is for
callers whose contract excludes suspension; new higher-order code that may
park must use the continuation path.

Saved continuation arguments are detached when parked and exposed to the GC as
roots. Adding a continuation variant therefore requires both resume logic and
complete root enumeration.

## Resources and panic containment

`Resource<T>` stores opaque native state behind an `Arc` and a synchronized
optional value. Resource terms compare by allocation identity and do not
serialize through ETF. Explicit close is idempotent, and reclaiming the last
resource term runs the same force-close hook.

A poisoned resource is treated as closed; callers never observe possibly torn
state. Resource destruction is caught so a panicking destructor is logged and
leaked rather than aborting the VM.

Native execution requires `panic = "unwind"`. BIF dispatch, native process
drives, and fiber bodies catch Rust panics and convert them into bounded
`{rust_panic, Message}` failures. This contains safe Rust panics to the
affected process. It cannot contain memory corruption, allocation aborts,
stack overflow, or deliberate process termination.

## Term ownership across the boundary

The rule is simple: a term may point into a process heap only while that heap
is the active owner and cannot be collected out from under it. Anything stored
across a slot, sent to another process, moved to a worker, or retained in a
continuation must be copied into the correct owner region or detached off
heap.

Important crossings include:

- messages and signals;
- timer payloads;
- trap results and exceptions;
- fiber resume values;
- spawn arguments;
- higher-order continuation state; and
- terms retained by native host state.

Prefer the shared copy and detach helpers at these seams. Ad hoc clones are not
an ownership proof when the copying collector is enabled.

## Maintainer invariants

Changes to this boundary must preserve the following properties:

- Pure BIFs do not pay for `Env` or asynchronous outcome handling.
- No blocking operation waits on a scheduler thread.
- Trap producers store before waking, and worker threads do not build
  process-owned terms.
- A parked plain I/O trap ignores ordinary mailbox wakes; a mailbox-aware trap
  and a parked fiber are republished by the events they requested.
- Selective receive runs fixed reference matching, not user code, in the
  scheduler path.
- Values retained across a park are detached or registered as GC roots.
- CPU continuations charge completed slices, stay runnable, and enumerate all
  retained terms as GC roots.
- Native panics become process failures when unwinding is possible.
- Every application-facing API is exported through `dreamvm-native`; runtime
  protocol types remain internal even when Rust visibility must be broader.

Follow the [working loop](../../process/loop.md) for checkpoint and integration
validation. Changes to trap wakeups, term ownership, or process homes also need
focused scheduler tests at the relevant integrated boundary. Run the maintained
native boundary benchmark when an integrated performance decision depends on it
or the change retains a measured cost claim.
The relevant crate contracts are
[`dreamvm-native`](../../crates/dreamvm-native.md),
[`dreamvm-host-runtime`](../../crates/dreamvm-host-runtime.md), and
[`dreamvm-core-actor`](../../crates/dreamvm-core-actor.md).
