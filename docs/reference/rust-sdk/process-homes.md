# Choose where native Rust runs

A native DREAM process has a pid, mailbox, links, monitors, a registered name,
and an exit reason. Its *process home* chooses where the Rust body executes.
Changing the home does not change how other Rust or BEAM processes address it.

A BIF is different. It runs as part of a BEAM function call and belongs to the
calling process. Use a BIF for short caller-owned work; use a process when the
Rust code needs state, a receive loop, independent failure, or supervision.

## Pick the smallest suitable home

| API | Runs on | Choose it when | Main constraint |
| --- | --- | --- | --- |
| Normal `#[bif]` | The caller's VM scheduler | A short operation belongs inside a BEAM module API | It must not block and has no separate pid |
| Dirty `#[bif]` | DREAM's blocking pool | One BEAM call performs bounded CPU-heavy or blocking work | Arguments are owned and cancellation is cooperative |
| `TypedGenServer` | A Tokio task | A long-lived service owns state and handles typed calls, casts, or info messages | Callbacks are synchronous and should stay bounded |
| `ProcessSpec::async_task` | A Tokio task | A receive loop uses async Rust libraries or I/O | Await async work; do not call blocking `Node` methods |
| `ProcessSpec::thread` | A dedicated OS thread | A library blocks, requires thread affinity, or owns blocking FFI state | Each process consumes one configured thread permit |
| `ProcessSpec::fiber` | A coroutine stack on the VM scheduler | A short receive loop benefits from sequential, blocking-looking code | Only fiber operations cooperate with the scheduler |

`TypedGenServer` and the three `ProcessSpec` homes create ordinary DREAM
processes. They use BEAM-compatible process semantics even in a Rust-only
`native-processes` build.

## Borrow an external async process context

`Node::with_process(async |ctx| { ... })` creates one real process and lends its
exclusive `AsyncCtx` to your external future. The body may borrow local values
and remain on a current-thread executor with non-Send state. A multithreaded
executor may move a Send body between threads; this does not grant Thread or
Fiber affinity. Repeated MFA, fun, typed service call and mailbox operations
share its pid and dictionary. Async call inputs are sealed on that executor
before their owned recipe enters the original process heap. Encoding and source
retirement happen outside heap loans.

The result is `Result<BodyResult, ProcessScopeError>`. Normal body return closes
the original process before exposing its result. `Spawn` preserves admission
errors. `Panicked(message)` contains Rust panic and selects the original
`rust_panic` terminal. Process exit and VM stop return `Closed` and destroy the
pending borrowed body on its external executor. Dropping a pending future
requests the original process's kill; an already selected exit keeps its cause.
Caught apply exceptions and typed call errors remain values inside the body;
uncaught apply exceptions close the scope.

Only sending addresses may be cloned. A handle imported through
`try_assume_pid_scope` grants no execution context. See
[reusable external calls](../../guides/calling-beam-from-rust.md#reuse-one-process-from-a-borrowed-async-body)
for the smallest borrowed example.

## Start with a typed service for state

`TypedGenServer` is the usual choice for a stateful request/reply service. A
request declares its reply type, and the service implements one
`HandleCall<Request>` for each accepted request:

```rust
impl TypedGenServer for Counter {
    type Calls = calls![Increment, Get];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Increment> for Counter {
    fn handle_call(
        &mut self,
        request: Increment,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Count, Self> {
        self.value += request.by;
        TypedCallReply::Reply(Count { value: self.value })
    }
}
```

Spawn the service through the VM's `Node`:

```rust
let counter = node.spawn_service_blocking(
    ServiceSpec::typed(|| Counter { value: 0 }),
)?;
let count = counter.call_blocking(
    Increment { by: 1 },
    std::time::Duration::from_secs(2),
)?;
```

The returned `ProcessHandle` is scoped to that VM. Its `pid()` retains exact
VM provenance; `erly_pid()` is the explicit canonical projection used at
protocol and diagnostic boundaries.

Callbacks run synchronously on the service's Tokio drive task. Keep state
updates bounded. When preparing only the reply requires async work, return
`TypedCallReply::defer(future)`; the service can continue handling messages
while DREAM routes the eventual result through the original call alias. The
future remains part of the service: a panic exits the service, and service or
VM shutdown cancels unfinished work.

A call handler can return `TypedCallReply<Reply, Self>::apply(...)` to run a
BEAM function as the service. The action owns its arguments and a
one-shot continuation that receives `&mut Self`, an owned result, and a fresh
`ServiceContext`. BEAM uses the same pid, mailbox, dictionary and group leader.
Other service callbacks wait until the continuation returns its next action;
the continuation can return another apply action. `apply_caught` includes exact
BEAM exceptions in the result. An uncaught exception stops the service without
invoking the continuation. `apply_fun` and `apply_fun_caught` accept an owned
local or external fun. Initial targets use ordinary code-path loading and
error-handler rules; embedded runtimes require explicit code admission.
Builtin funs need no loaded OTP wrapper. A native-only build reports
`Unavailable` to the continuation.

The action's `call` constructor uses the service's pid and mailbox for a
monitored, alias-backed request, then passes its typed reply or
`ProcessCallError` to the same one-shot continuation. Registry resolution
observes this service's dictionary. The timeout starts after resolution and
covers admission, send, and reply waiting. A timeout retires the request while
accepted target work continues. If the service exits before its continuation
runs, the owner retires the request as part of process teardown. Raw actions and
`ServiceInitContext::call` use the same process-owned request. Direct pid and
registered-name requests work in native-only runtimes; `global` and `via`
require BEAM execution. Use explicit `apply` when ordinary
`gen_server:call/3` exception behavior is required. External `Node::call`
remains its separate host-side API.

Startup, cast, info and foreign-message callbacks return
`TypedAction<Self>`. Its apply constructors use the same state and fresh-context
contract without promising a call reply. A continuation can return
`TypedAction::Continue`, arm a timeout, hibernate, stop or apply again.

Raw calls use `CallReply<State>` with a consuming state continuation. Capture
the original `Call` or `ReplyTo` to answer it after BEAM returns. Raw cast, info
and continue callbacks return one `raw::Action<State>` with the same apply
constructors. `Action::ContinueWith` invokes the next continue callback before
receiving another mailbox message, including after suspended BEAM work.
Synchronous state factories receive no process context. Async factories borrow
`ServiceInitContext` and return a boxed future, so they can call BEAM
code or exchange ordinary mailbox messages as the reserved service pid before
returning state. Returning state completes initialization. The context cannot be
retained in that state. The typed `started` callback runs after initialization.
See [Initialization and restarts](lifecycle.md) for an example and cancellation
contracts.

For a declared target, `#[import(process)]` also generates `function_prepare`.
Call it with the borrowed callback context, then pass its owned
`ProcessImport<T>` to `TypedCallReply::import` or `TypedAction::import`. Raw
services use `CallReply::import(state, call, resume)` and
`Action::import(state, call, resume)`. Preparation encodes borrowed arguments
and retains no callback scope; the existing continuation receives the decoded
`Result<T, ImportError>` after the service returns. An unused prepared call
releases its arguments without executing BEAM.

These actions keep one callback active; ordinary deferred replies
continue to let other callbacks run. A caller timeout expires its reply alias
and leaves the service's operation running. Stopping the service cancels the
active operation. See the [embedded rules](../../../examples/embedded-rules/)
service and [calling guide](../../guides/calling-beam-from-rust.md).

Messages outside the declared protocol have safe channel-specific defaults:
an unknown call stops with `{bad_call, Request}`, while unknown casts and info
messages are dropped. Override `handle_foreign_call`,
`handle_foreign_cast`, or `handle_foreign_info` only when an open protocol is
part of the service contract. A typed mismatch uses that foreign path. A
projection, resource, or storage refusal reaches
`handle_call_decode_rejected`, `handle_cast_decode_rejected`, or
`handle_info_decode_rejected` instead. Each hook receives the exact source
and `OwnedDecodeRejection`. Their default stops with `system_limit` for storage
refusal and `badarg` for other codec refusals. A call hook returns the ordinary
`TypedCallReply`, with its original reply capability preserved by the service
driver.

Use raw `GenServer` instead when callbacks need `EtfTerm` values, gen-call
envelopes, or system messages. It starts through the same `Node` API.

The [native counter](../../../examples/native-counter) is a complete Rust-only
typed service. BEAM callers can start runtime-installed compiled Rust service
factories with `dreamvm:spawn_native/2,3`; see
[Use Erlang and Rust](../../guides/erlang-with-rust.md).

## Use an async process for async Rust

`ProcessSpec::async_task` accepts an async receive-loop body:

```rust
let spec = ProcessSpec::async_task(move |mut ctx| async move {
    while let Some(delivery) = ctx.recv::<Command>().await {
        handle(delivery).await?;
    }
    Ok(())
}).registered(name);

let worker = node.spawn_process_blocking(spec)?;
```

Waiting for mail is an ordinary await.
Use `AsyncCtx::call` for a typed service request under the original process;
use `Node::call` for an externally initiated request. `AsyncCtx::recv_timeout`
adds a deadline selected by the resident mailbox owner. `probe().await` inspects
eligible queued work without waiting for another arrival. The owner may need
several turns to prepare a large delivery. Some graph discovery and final
copying/sealing still run synchronously, so work per turn is not fully bounded.

Unread mail stays in the process mailbox and is visible to BEAM introspection.
Dropping a receive before the owner commits preserves mail. Dropping after
commit discards the owned delivery, including when another `select!` branch
wins concurrently. Receive tracing still settles once. If losing a selected
message would break your protocol, keep one receive active and send control
messages through the same mailbox instead of racing it against unrelated work.

[Embedded rules](../../../examples/embedded-rules/) is a runnable Async and
Thread example: BEAM observes the original pid, selectively receives queued
mail, updates the dictionary and calls an application-authored Rust helper.
[Call BEAM code from Rust](../../guides/calling-beam-from-rust.md#call-beam-as-your-rust-process)
walks through that process-owned call.

With the `beam` feature, an async process can enter a BEAM
function through `ctx.apply(module, function, owned_arguments).await`. It runs
under the Rust process's pid and retains that process's mailbox, dictionary,
and group leader. The result is an independently owned term; the original Rust
body then resumes and can receive the remaining mail.

`apply` lets an uncaught BEAM exception terminate the process. `apply_caught`
returns `ProcessApplyError::Exception` with the original exception class, reason
and BEAM stacktrace. Caught calls still terminate on process shutdown or an
untrappable kill. Initial targets use ordinary code-path loading and error
handlers. Embedded runtimes require explicit code admission.

Use `ctx.apply_fun(fun, owned_arguments).await` when BEAM has returned an
owned local or external fun. `apply_fun_caught` returns its caught
exception through the same error type. The fun runs under this process
with the same mailbox and dictionary; its initial callable target follows
ordinary code-loading rules. VM-provided builtin funs work without a
loaded OTP wrapper module. An invalid fun or argument count follows BEAM's
ordinary `badfun` or `badarity` exception behavior. These entry failures include
`dreamvm_native_apply:apply/2` in the stacktrace. Once the tail call accepts its
target, that entry frame disappears, including when the called function raises.
A directly owned fun from another VM is rejected with
`ProcessApplyError::Arguments`, leaving the caller usable. A fun received as
ETF bytes and decoded by the receiving VM instead resolves there: local funs
use their matching defining generation, while external funs use the current
export. Purging that local generation makes later invocation raise `badfun`;
it does not rebind the local fun to newer code.

Admission errors leave the original context available; `Resources` reports that
process storage could not admit the call.

After dispatch, dropping the apply future before it returns terminates the
process and closes its execution context, including when a result was published
concurrently. Later sends, receives and lifecycle effects from that context
refuse. Returning a result disarms cancellation. Node-level eval remains an
explicit isolated operation with a separate process.

If the body performs initialization before its first receive, call
`ctx.ready()` when initialization succeeds. Otherwise the first receive, apply
or process-owned call acknowledges readiness.

By default each `Vm` owns a Tokio runtime. A Tokio application can lend its
current runtime with `VmConfig::tokio_handle`; the application must keep
that runtime alive until the VM stops. See
[Tokio host](../../../examples/tokio-host).

## Use a bounded thread for blocking work

`ProcessSpec::thread` gives a blocking integration its own OS thread:

```rust
let spec = ProcessSpec::thread(move |mut ctx| {
    ctx.ready();
    while let Some(delivery) = ctx.recv::<Command>() {
        handle_with_blocking_library(delivery)?;
    }
    Ok(())
}).registered(name);

let worker = node.spawn_process_blocking(spec)?;
```

`ThreadCtx::recv` blocks only that process's thread.
`ThreadCtx::recv_timeout` adds an owner-selected deadline. `ThreadCtx::probe`
blocks for an owner roundtrip and returns queued mail or `TryRecvError::Empty`
without waiting for a later arrival. Unread messages stay in the same resident
mailbox used by BEAM and async processes.

`ThreadCtx::apply` and `apply_caught` enter an exported BEAM
function under this pid, then return on this exact OS thread. Mailbox,
dictionary and group leader persist across the call. The admitted thread and
its ceiling permit remain owned until its body finishes. An uncaught exception
closes the process; `apply_caught` returns its class, reason and stacktrace.
`apply_fun` and `apply_fun_caught` accept an owned BEAM fun and the same owned
argument vector, with the same thread, mailbox and exception rules.
`ThreadCtx::call` also accepts borrowed non-Send request and destination
values. They encode and retire on the admitted thread before the monitored
process-owned request runs. A service initializer can borrow local inputs
in `ServiceInitContext::call` too; it returns a Send future after sealing them,
so factory-local Rc values need not remain live across its await.
A lost apply completion closes the execution context immediately, so later
sends, timers and lifecycle effects refuse while owner teardown proceeds.
Blocking `Node` calls and sends run directly on this thread home. From an async
host, prefer their async siblings or move synchronous composition to
`tokio::task::spawn_blocking`.

Each live thread process consumes one permit from
`VmConfig::thread_ceiling`. Once the ceiling is reached, spawning another
thread process returns `SpawnError::ThreadPoolSaturated { ceiling }`. DREAM
does not queue it or create an unbounded fallback thread.

## Use a fiber for scheduler-coupled control flow

`ProcessSpec::fiber` runs a sequential body on a VM-owned coroutine stack:

```rust
let spec = ProcessSpec::fiber(move |fiber| {
    loop {
        match fiber.recv::<Command>() {
            Delivery::Info(Command::Stop) => return Ok(()),
            Delivery::Foreign(_) => continue,
            delivery => handle(delivery)?,
        }
    }
}).registered(name)
.stack_size(128 * 1024);

let worker = node.spawn_process_blocking(spec)?;
```

`Fiber` methods such as `recv`, `recv_timeout`, `sleep`, `send`, and `call` park the
coroutine so the scheduler can run another process. Ordinary blocking I/O,
`std::thread::sleep`, and blocking FFI do not cooperate; they block the
scheduler thread. Put blocking work in a thread process and async work in an
async process.

`fiber.call` sends a typed monitored request from the original process.
`global` and `via` resolve with that same pid, dictionary and mailbox. The
request may borrow local Rust values; it is sealed before parking. Use
`Timeout::infinity()` for an unbounded reply wait. Direct destinations work in
native-only VMs too. A self-call returns `ProcessCallError::CallingSelf` before
publication. A timeout cleans up the alias and monitor without terminating
the fiber or undoing accepted server work. `Fiber::call` and
`Fiber::multi_call` are synchronous operations, not independently droppable
futures; terminating the fiber remains terminal for its caller.
`fiber.send` resolves registry names under the same
original process before publishing its sealed message. Successful return
acknowledges publication, not recipient processing. Resolver exceptions or
non-pid results return `UnroutableDestination`; a closed process returns
`ProcessGone`, and encoding or resource admission returns
`EncodingUnavailable`. `ProcessEffectError` is copyable and intentionally
summarizes other resolver failures as `UnroutableDestination`; use `Fiber::call`
or `Fiber::multi_call` when the resolver's exact exception or returned value
matters. For calls, `undefined` means `ServerDown(noproc)` and another
non-pid result is returned as `ProcessCallError::InvalidResolverResult`.
Direct sends also work in native-only VMs.

Use `fiber.apply(module, function, owned_arguments)` to enter an exported
BEAM function under the fiber's pid, mailbox, dictionary and group leader.
`apply_fun` accepts an owned local or external fun through the same operation.
Both park cooperatively and return an owned result on the original scheduler
thread. The `apply_caught` and `apply_fun_caught` counterparts return an exact
exception class, reason and BEAM stacktrace. An uncaught exception or shutdown
terminates the process and destroys its parked coroutine on that thread.
Initial targets follow ordinary loading and error-handler rules; embedded
runtimes admit code explicitly. A runtime without BEAM execution returns
`ProcessApplyError::Unavailable`. Admission errors preserve the caller.
A typed `#[import(process)]` exposes the same operation as a generated
`function_fiber(fiber, arguments)` wrapper. Inputs can borrow local non-Send
values and retire before suspension. `eval` and plain `#[import]` remain
explicitly isolated operations with a separate process.

The first receive or `try_recv` acknowledges Fiber readiness. An apply before
that point is initialization work. Since spawning waits for readiness, that
BEAM code must not depend on messages sent only after the spawn returns.

Fibers are experimental. A fiber stays on the scheduler thread that first
polls it and has a finite stack, which defaults to 1 MiB. Size the stack for
recursion and large frames, and account for values retained on the stack across
a fiber wait. Borrowed inputs are supported where the operation encodes them
before parking. Fiber bodies return `Result<(), SelectedNativeExitSource>`.
Typed exit payloads require `Encode + Send + 'static`. The scheduler builds the
reason after reclaiming the parked process.

BEAM code can bind an ordinary BEAM process to a one-based physical scheduler
with `erlang:process_flag(scheduler, N)`. The call returns its previous explicit
binding, or zero when unbound. Zero clears a binding without moving the
process. A valid offline scheduler delays continuation until it is online.

A process with a parked Rust, Fiber, or linked callback ancestor retains that
ancestor's original executor affinity. A request for another scheduler fails
with `system_limit` before changing its binding. Binding to its current scheduler or
clearing that binding remains supported.

## Keep caller-owned work in a BIF

`#[bif]` exposes a Rust function through a BEAM module. A normal BIF runs in
the calling BEAM process, using that process's reductions and failure context.
It does not create another process.

A normal BIF accepts `Decode` values and returns an `Encode` value or
`Result<T, Exception>`. Borrowed `&str` and `&[u8]` arguments remain valid only
until the BIF returns. Decode failures become BEAM's ordinary `badarg` before
the body runs.

A BIF body cannot wait. Do not perform blocking I/O, wait on a lock or
condition variable, or call `Handle::block_on` from a normal BIF.

Use `schedule = "dirty_cpu"` or `schedule = "dirty_io"` for bounded native work
that cannot run on a scheduler. The wrapper moves owned arguments to DREAM's
blocking pool and supplies a `CancelToken`. Check the token at useful
boundaries; DREAM cannot forcibly interrupt arbitrary Rust or FFI code.

BIF authoring requires the `beam` feature, which is enabled by default. See
[Native call context and suspension](env-and-suspend.md) for the callback
contract.

## Process contracts shared by every home

Async, thread, fiber, and typed-service processes share the same VM-visible
identity and lifecycle:

- messages use ordinary terms and one mailbox;
- links, monitors, names, timers, and supervision work across home types;
- a body return, stop action, panic boundary, link, or VM shutdown determines
  the process exit;
- dropping a `ProcessHandle` does not stop the process;
- `ProcessHandle::wait` observes an exit reason without taking ownership of the
  process;
- call deadlines cancel the caller's wait, not the target process.

Async, thread, and fiber contexts expose home-appropriate forms of typed send,
reply, direct exit, link, monitor, and timer operations. Their delivery types
retain BEAM behavior such as an immediate `DOWN ... noproc` for a dead local
monitor target. The same contexts expose `monitor_nodes` and `trap_signal` for
typed kernel events. Remote pids require a named BEAM-capable runtime with
distribution; the Rust-only runtime reports `RemoteUnsupported` for those
lifecycle effects and `SignalUnsupported` for OS-signal subscriptions.

With receive tracing enabled, messages sent through a live process alias,
including a priority alias, produce receive-trace events when they enter the
mailbox. Tracing keeps the original pid across same-pid apply. Arrival order
in the trace and priority order when receiving are separate observations.

Process bodies must respond to teardown. Async and thread mailbox receives
return `None` after their pid is removed. DREAM cannot interrupt a thread
blocked in arbitrary Rust or FFI code. Fiber teardown unwinds the coroutine on
its scheduler thread.

[Messaging](messaging.md), [Failures and cancellation](lifecycle.md),
and the [Rust process cookbook](../../guides/cookbook.md) cover these shared contracts.

## Supervise long-lived processes

Rust-authored supervisors can own any `ProcessSpec` home. `Child::process`
takes a factory because every restart needs a fresh spec and a fresh `FnOnce`
body:

```rust
let child = Child::process(worker_id, move || {
    ProcessSpec::thread(move |mut ctx| {
        ctx.ready();
        run_blocking_worker(&mut ctx)
    }).registered(worker_name.clone())
})
.restart(RestartType::Transient);

let supervisor =
    node.spawn_supervisor_blocking(SupervisorSpec::new().child(child))?;
```

The returned `SupervisorHandle` supports dynamic child operations as well as
the ordinary process-handle methods. Startup completes after each initial
child acknowledges initialization; a failed child rolls the partial tree back.

The [native supervision](../../../examples/native-supervision) and
[process homes](../../../examples/process-homes) examples show restart policy,
thread admission, linked exits, and clean shutdown without OTP code.

Measure the real workload before moving a hot path between homes. See
[Performance at the Rust and BEAM boundary](performance.md).
