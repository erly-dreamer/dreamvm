# Failures, exits, and cancellation

Rust errors, BEAM exceptions, and process exits are different signals. Keep
recoverable protocol outcomes in the protocol, return Rust errors to Rust
callers, and use an exit when the process should stop and let its supervisor
decide what happens next.

This guide covers the boundaries exposed by `dreamvm-native`. For process-home
selection and supervision setup, see [Where Rust code runs](process-homes.md).

## What crosses each boundary

| Boundary | Success | Failure seen by the caller |
| --- | --- | --- |
| `Vm::start` | Running `Vm` | `BootError`, including distinct cancelled and panicked async host tasks |
| `Vm::stop` | Inspectable drained, timed-out, stopped, or scheduler-panicked `ShutdownOutcome` | `ShutdownError` if the async host task is cancelled or panics |
| `Node::intern_atom` | VM-scoped dynamic `Atom` | `AtomInternError`, distinguishing a stopped VM from a typed atom-policy rejection |
| `Node::make_ref` | Provenance-bearing `Ref` owned by that VM | `ReferenceMintError::VmStopped` after ingress or identity teardown |
| `Node::send_owned` or `ProcessHandle::send_owned` | Consumed `OwnedTerm` queued for delivery | `SendError`; the consumed value is dropped on failure |
| `OwnedDecodeSession<T>` | Rust value and retained source | `OwnedDecodeRejection`, including typed `ConvError`, with retained source |
| Native BIF | BEAM term | BEAM exception |
| `Node::eval` or `Node::eval_terms` | Decoded Rust value or `OwnedTerm` | `EvalError` |
| Typed BEAM import | Declared Rust return type | `ImportError` |
| `Node::call` | `Request::Reply` | `CallError` |
| `Node::multi_call` | Ordered `MultiCallOutcome` values | One `CallError` per failed destination |
| `Fiber::multi_call` | Ordered `FiberMultiCallOutcome` values | One `ProcessCallError` per input pid |
| `ProcessHandle::wait`, `wait_timeout`, `wait_blocking`, or `wait_timeout_blocking` | BEAM monitor reason | `WaitError` if the VM closes, a deadline elapses, or the completion route is invalid |
| `ProcessSpec` body | `Ok(())` exits `normal` | `Err(SelectedNativeExitSource)` exits the process |
| `Node::spawn_supervisor` | Settled initial tree | `SpecError::StartFailed` with a typed cause |
| Typed gen_server call | Decoded reply | `CallError::ServerDown` if the service stops without replying or panics |

Use the error enum instead of parsing its `Display` text. Public boundary
errors implement `std::error::Error`, and variants with a nested error expose
it through `source()`.

## Decode errors

A typed shape mismatch returns `ConvError` with a compact expected/observed
message. It has no public kind or nested field/index path API. Explicit
`OwnedDecodeSession<T>` failures retain the original source and distinguish
typed mismatch from projection, capacity and ownership failures through
`OwnedDecodeRejection`. See [Terms and the Rust codec](terms-and-codec.md#conversion-failures).

Rustler-compatible NIF wrappers reject invalid arguments with `error:badarg`.
At Rust-facing call and eval boundaries, typed success-value mismatches become
`CallError::Decode`, `EvalError::Decode`, or `ImportError::Decode`. These
variants carry the exact failed `OwnedTerm` in `source` beside the `ConvError`.
Projection and storage refusals use `DecodeRejected` with the same retained
source. Applications can inspect it or try another decoder without executing
BEAM code again. `EncodingUnavailable` describes argument preparation, not
reply conversion.

A typed gen_server has an open BEAM mailbox. If a call does not match its
declared protocol, the default policy stops with the exact owned reason
`{bad_call, Request}` so a monitored caller receives a prompt server-down
result. DREAM installs that reason before invoking `terminate`. If construction
or resident admission of the exact reason fails, DREAM instead attempts a
`system_limit` process exit; `terminate` is not invoked with a substitute
reason. Unknown casts and info messages are dropped by default. Override
`handle_foreign_call`, `handle_foreign_cast`, or `handle_foreign_info` when an
open protocol is intentional.

A typed mismatch is different from a codec refusal. Only `ConvError` falls
through to another `calls![...]` alternative or a foreign callback. Projection,
resource, and storage refusals reach the channel-specific
`handle_call_decode_rejected`, `handle_cast_decode_rejected`, or
`handle_info_decode_rejected` callback with the exact source and
`OwnedDecodeRejection`. Their default stops the service with `system_limit`
for storage refusal and `badarg` for other codec refusals. A call callback
uses its ordinary reply action and can inspect or retain the rejected request.
See [Messaging](messaging.md) and [Terms and the Rust codec](terms-and-codec.md).

Before either raw or typed callback channel is selected, an envelope storage
refusal stops the service with `system_limit`; a failure to publish a required
magic-reference recovery edge stops it with `badarg`.

## BEAM exceptions in Rust

`Node::eval` runs an MFA in a fresh BEAM process. If that code raises, the
result is `EvalError::Raised(BeamException)`. The exception retains its class,
reason, and stacktrace as owned values:

```rust
let result: Result<i64, EvalError> = node
    .eval("billing", "total", &[account_id], timeout)
    .await;

match result {
    Err(EvalError::Raised(exception)) => {
        eprintln!("{}: {:?}", exception.class.as_str(), exception.reason);
        // exception.reason and exception.stacktrace are OwnedTerm values.
    }
    other => handle_eval_result(other),
}
```

`ExceptionClass` is `Error`, `Exit`, or `Throw`. The reason is preserved rather
than flattened into a string. The stacktrace is the captured BEAM stacktrace,
or an empty list when the runtime has none. Decode `reason` into a known Rust
type when the application understands its shape; otherwise retain the
`OwnedTerm`.

Typed imports report the same information through
`ImportError::Raised(BeamException)`. They also distinguish `Undef`, timeout,
dispatch failure, and return-value decode failure. See
[Calling BEAM from Rust](imports.md).

An ordinary tagged return such as `{:error, :not_found}` is not a BEAM
exception. Model it as a decodable Rust enum. Exceptions are for code that
actually raises.

## Calls are message protocols

`Node::call` sends a gen_call message and waits for a typed reply. A malformed
success value becomes `CallError::Decode { source, error }`, retaining the exact
reply with its mismatch. An invalid gen-call envelope becomes
`CallError::InvalidReply`, which retains the complete reply as an `OwnedTerm`.
A timeout becomes `CallError::Timeout`. Calls monitor the resolved local or
remote server before request delivery. An absent pid or name returns
`CallError::ServerDown(noproc)`; a server that exits mid-call returns
`CallError::ServerDown(reason)` with the exact BEAM reason as an `OwnedTerm`;
remote connection loss returns `CallError::ServerDown(noconnection)`.

Eval and typed-import transport errors follow the same rule:
`EvalError::InvalidReply` and `ImportError::InvalidReply` retain the unexpected
detached term. Registry resolution also keeps a non-pid `whereis_name/1` result
in `ResolveError::NotPid.returned`. Both resolver variants retain the registry
module as a canonical `Atom`, ready to compare or reuse without parsing display
text. Match the variants and inspect or decode the returned term; display text
is only a human-readable summary.

`ResolveError::ResultUnavailable` retains
the exact result when bounded projection or capacity preparation fails before
the value can be classified. It is distinct from `NotPid`.

`Node::multi_call` encodes one request and sends the detached term to several
destinations under one shared deadline. It returns one `MultiCallOutcome` per
input, in the same order:

```rust
for outcome in node.multi_call(&destinations, request, timeout).await {
    let (destination, result) = outcome.into_parts();
    match result {
        Ok(reply) => use_reply(destination, reply),
        Err(error) => report_failure(destination, error),
    }
}
```

`multi_call` accepts any iterator of destinations. Borrowed `NodeDest` values,
process handles, local names, and `{name, node}` pairs are converted for you,
so sharing an existing collection does not require a second allocation or a
manual clone loop.

The result keeps the full `CallError`, including resolution, destination,
timeout, VM shutdown, invalid-reply, and decode failures. `multi_call_blocking`
has the same ordered shape and resolves `global` and `via` destinations through
the blocking BEAM runner. Registry lookup spends the same shared deadline as
ingress and reply collection, so it cannot create a second timeout window.

Inside a scheduler-owned process, `Fiber::multi_call` provides the same
ordered, one-outcome-per-input contract for pids. Its
`FiberMultiCallOutcome` keeps repeated pids distinct and retains the exact
`ProcessCallError` for each slot. A remote connection failure in a BEAM runtime
is `ServerDown(noconnection)`; the same remote pid is `Unroutable` in a
native-only runtime because no distribution driver is present.

Server exit is a process-lifecycle outcome, not a `BeamException`: exceptions
describe BEAM code that raised inside an eval or import. `Node::call` and
`Fiber::call` both report a local target exit through their `ServerDown`
variants. `Node::call` owns an off-VM typed reply boundary and its own
`CallError`; process-home calls share `ProcessCallError`.

Sending does not provide evidence that the destination is alive. A send to a
dead pid succeeds and the message is dropped, as on the BEAM. Use a monitor or
a call when the application needs a lifecycle result.

## Waiting for a process to exit

`ProcessHandle::wait` registers a monitor and returns its exact reason as an
`OwnedTerm`:

```rust
let reason = worker.wait().await?;
match reason.as_atom() {
    Some(atom) if atom.as_str() == "normal" => {}
    _ => report_exit(reason),
}
```

The handle remains a cloneable, VM-scoped address. It does not own the process
and it does not retain a tombstone after exit. If the process is already gone
when registration reaches the scheduler, the reason is `noproc`; a waiter that
registered first receives the later exact reason. Multiple waiters are
independent monitors.

Use `wait_timeout` when the async caller needs a deadline:

```rust
let reason = worker.wait_timeout(Duration::from_secs(5)).await?;
```

The timeout covers monitor registration and exit delivery. Reaching it
unregisters the monitor and returns `WaitError::Timeout`; the process keeps
running. The async forms wait on Tokio's blocking pool, so dropping the future
does not end the wait: it continues until the process exits or the timeout
passes. Prefer `wait_timeout` when a caller may give up.

`wait_blocking` provides the indefinite ordinary-thread form.
`wait_timeout_blocking` applies one deadline to monitor registration and the
exit wait; a timeout unregisters the monitor without stopping the process. Both
follow the same current-thread-Tokio and scheduler/fiber panic rules as other
blocking SDK methods.

`WaitError::VmStopped` means the VM closed before it could deliver a reason.
`WaitError::Timeout` means a bounded wait reached its deadline.
`WaitError::UnexpectedCompletion` is a protocol-boundary defense; it retains
the ordinary completion term that arrived on a monitor-only route.

## Returning from native code

### Inline BIFs

A native BIF returns a value or an `Exception`. Returning an exception raises
inside the BEAM process that called the BIF. A BIF that needs asynchronous work
returns a trap through its supported helper; it must not block the scheduler
thread. [Environment and suspension](env-and-suspend.md) owns that contract.

### Process homes

Async, thread, and fiber process bodies return
`Result<(), SelectedNativeExitSource>`:

```rust
let worker = ProcessSpec::thread(move |mut ctx| {
    ctx.ready();

    run_blocking_worker(&mut ctx)
        .map_err(|error| SelectedNativeExitSource::stop(error.to_string()))?;

    Ok(())
}).registered(name);

let handle = node.spawn_process_blocking(worker)?;
```

`Ok(())` exits with reason `normal`. Async, thread, and fiber homes return
`Result<(), SelectedNativeExitSource>`. Use `normal`, `kill`, `stop`, or
`shutdown` on that type. Typed `stop` and `shutdown` payloads require
`Encode + Send + 'static` because the exact source crosses into the scheduler
before its reason is constructed under resident authority.

Initialization has a separate result boundary. A process acknowledges startup
when it calls `ctx.ready()`, reaches its first receive, or completes. An error or
panic before that acknowledgement returns
`SpawnError::InitFailed { reason }` to the spawner. After acknowledgement,
the same failure is a normal process exit observed through links, monitors, and
supervision. `ProcessSpec::init_timeout` kills a process that never
acknowledges and returns `SpawnError::InitTimeout { timeout }`.
If an accepted startup ends before either outcome, usually because the process,
its supervisor, or its VM stops, the spawn returns
`SpawnError::InitInterrupted`. A VM that stops before its scheduler
completes the spawn request instead returns `SpawnError::VmStopped`.

### Typed services

A `TypedGenServer` normally returns `TypedCallReply::Reply` from a call and a
`TypedAction::Continue` from casts or info messages. Timeout actions accept
`Duration`. Stop variants carry an open `OwnedTerm` reason, which is passed to
`terminate` and becomes the process exit reason without an ETF conversion. The
`stop`, `stop_no_reply`, and `TypedAction::stop` constructors encode ordinary
Rust values for convenience. A stop-with-reply follows OTP's ordering:
`terminate` runs first, but the reply is still sent if that callback panics;
the panic then follows DREAM's ordinary contained process-exit path. A
stop-without-reply leaves the caller waiting only until its monitor observes
the service exit; the call returns `ServerDown(reason)` rather than waiting out
its timeout.

Typed services do not trap linked exits by default. This matches an ordinary
OTP `gen_server`: an abnormal linked exit stops the service. Override
`TypedGenServer::trap_exit` only when `handle_info` or `handle_foreign_info`
needs to receive `{'EXIT', Pid, Reason}` messages.

`TypedCallReply::defer(future)` returns the service to its receive loop and
sends the future's typed value later. `defer_timeout` also arms the service's
receive timeout; `defer_hibernate` hibernates it. DREAM polls the future in a
separate task on the VM's Tokio runtime, so it does not block the callback loop,
but the task remains part of the service's lifecycle and failure boundary. If
it panics, the service exits with `{rust_panic, Message}`; monitored callers and
supervisors see the failure promptly. Stopping the service or VM cancels any
unfinished deferred replies, including when the VM borrows its Tokio runtime.
A caller that times out or cancels does not cancel server work, but its alias is
removed, so a late result is dropped instead of becoming mailbox garbage.
Represent expected failures in the request's reply type.

For detached work, clone a `Node` and use `Node::reply` with the call
capability. That lower-level form is outside the service's failure boundary: a
panic sends no reply and does not stop the service. Use `defer` for
service-owned work and `Node::reply` only when the detached lifecycle is part
of the application design.

Detached work can retain an arbitrary message as `OwnedTerm`. When the work
finishes, `ProcessHandle::send_owned` or `Node::send_owned` consumes that owner
into bounded VM ingress. Dropping the future before ingress accepts it drops
the message and performs no VM-side send. An error also drops it. After
`Ok(())`, the queue owns the message and it cannot be recalled. The blocking
forms have the same ownership boundary.

This is per-value RAII: dropping an `OwnedTerm` or clearing a
`Vec<OwnedTerm>` releases exactly those values and their resource or binary
owners. There is no shared retained environment whose clear operation
invalidates unrelated saved handles. A fresh VM-sensitive correlation
reference comes from `Node::make_ref` as an `Encode`-capable `Ref`; ordinary
portable values remain constructible without a VM.

A service with reconstructible caches or buffers can implement
`TypedHibernate` and start through `ServiceSpec::hibernating_typed`. Use
`ServiceStart::hibernating_typed` when the service value is already built and
will be started only once.
`TypedCallReply::ReplyHibernate` replies before shedding the working state;
`TypedAction::Hibernate` does the same after a cast, info message, or foreign
term. The next message rebuilds the service before its callback runs. An
optional `HibernateAfter` policy provides the same transition after an idle
period. `HibernateAfter::After` takes a `Duration`, and a failed
`TypedHibernate::resume` returns its open reason as an `OwnedTerm`.

Raw ETF callback services use the parallel `Hibernate` trait and
`ServiceSpec::hibernating_gen_server`. Their dormant state has the same
idle and immediate-hibernate lifecycle, while callback messages, replies, and
resume failures retain the raw `EtfTerm` vocabulary.

Initialization failures from fallible `ServiceSpec::typed` and
`ServiceSpec::typed_async` factories use `SpawnError::InitFailed { reason }`,
retaining the exact initialization reason as an `OwnedTerm` after successful
bounded construction. Use
`typed_async` when construction needs to await I/O or call BEAM as the new
service. Its factory borrows an exclusive `ServiceInitContext`; return a boxed
future so that borrow can span awaits. DREAM reserves the process identity and
mailbox before polling the future, so other scheduler work keeps moving and messages sent to a registered service wait in
order until its state is ready. The default constructors wait without a
deadline, while `typed_async_with_init_timeout` and
`hibernating_typed_async_with_init_timeout` set a finite one. Dropping the
start future, stopping its supervisor, or shutting down the VM drops the
initialization future and removes the provisional process.

The context uses the original pid, mailbox and dictionary. `apply` and
`apply_fun` call loaded BEAM targets; their caught forms retain ordinary BEAM
exceptions as values. Native-only runtimes return `Unavailable`. `send_self`
and `recv` can exchange initialization mail without publishing readiness.
Returning the service state is the sole ready acknowledgement. That state
must own its data and cannot retain the borrowed initialization context.

```rust,ignore
let service = ServiceSpec::typed_async(|context| Box::pin(async move {
    context.send_self(42_u64).expect("queue initialization mail");
    let Delivery::Info(value) = context.recv::<u64>().await.expect("live process")
        else { panic!("expected initialization info") };
    Counter { value }
}));
```

Dropping an active BEAM apply cancels the original process, including when an
initialization deadline expires. Cancelling a receive before owner commit
leaves its message unread; after commit it discards that delivery. No callback
runs until initialization returns its state.

Initialization errors implement `Encode`. In the selected term-owner
composition they must also be `Send + 'static`, because DREAM transfers the
encoder unchanged and constructs its exact `OwnedTerm` only after the child is
resident. If typed or raw reason construction or resident publication fails,
DREAM completes that selected publication failure with the portable
`system_limit` terminal. A panic in `trap_exit` is materialized before the
child is named or published; its own bounded construction uses the same
`system_limit` fallback.

## Links, monitors, and supervisors

An abnormal post-start exit follows the ordinary BEAM process rules:

- Linked processes exit too unless they trap exits.
- A process with `trap_exit` receives `Delivery::Exit { pid, reason }`.
- A monitor receives `Delivery::Down { mref, object, reason }`; `object` is a
  `DownObject::Pid` or the original `DownObject::NameOnNode`.
- A supervisor applies the child's configured `RestartType` and restart
  intensity.

`SupervisorSpec::intensity(max_restarts, period)` takes a `Duration`. OTP
accepts zero restarts but requires a positive whole-second period; invalid
periods fail specification validation rather than being rounded at startup.
`Shutdown::Timeout` also takes a `Duration`. A zero timeout is valid; finer
than millisecond precision or overflow of DREAM's internal `u64`-millisecond
form returns `SpecError::InvalidShutdownTimeout` with the child id and original
duration.

For a transient child, `normal`, `shutdown`, and `{shutdown, _}` are graceful
and do not trigger a restart. Use an abnormal reason from `SelectedNativeExitSource::stop`
when a transient child should be restarted.

Rust-authored trees use `Child::service` and `Node::spawn_supervisor`.
`ServiceSpec::typed` owns an `Fn() -> Service`, while `typed_async` owns an
factory borrowing `&mut ServiceInitContext` and returning a boxed future.
In both cases the initial process and every replacement receive fresh state. The hibernating constructors have the same
sync and async split. Registration and hibernation policy stay on that same
specification; a finite async initialization deadline is selected by its
constructor. `Child::process` similarly asks for a fresh
`ProcessSpec` because every process-home restart needs a new `FnOnce` body. Raw
services use `ServiceSpec::gen_server` or `hibernating_gen_server`; `G::init`
runs again for each replacement.

`SupervisorStrategy` offers the named-child `OneForOne`, `OneForAll`, and
`RestForOne` strategies. Group strategies stop affected siblings in reverse
order, wait for each to terminate according to its `Shutdown` policy, and
restart non-temporary children in forward order. Nested supervisors finish
their own subtree before the parent advances; brutal kill and timeout
escalation apply recursively without leaving owned processes behind. The
runnable [`process-homes` example](../../../examples/process-homes) demonstrates
an abnormal thread-child exit, a trapping linked peer, and a supervisor
restart.

Startup follows the OTP initial-child contract. Children start in specification
order, and the call returns only after all of them acknowledge initialization.
The first failure stops startup, skips later children, terminates children that
already started, and removes the failed supervisor. Match
`SpecError::StartFailed` to inspect the child id and its typed
`SupervisorChildStartError`; nested trees retain that source chain rather than
flattening it into text.

The returned `SupervisorHandle` supports the complete named-child lifecycle.
`start_child` adds a new specification, `terminate_child` waits for its
shutdown policy, `restart_child` starts a retained stopped specification, and
`delete_child` removes one that is stopped. `children` and `child_counts`
provide snapshots without losing the VM scope of running pids. These operations
also have blocking twins for ordinary threads.

Keep ownership aligned with the tree's author. Rust-authored trees supervise
Rust services, process homes, and nested Rust supervisors. Put BEAM `{M, F, A}`
children under an Erlang or Elixir supervisor so OTP owns the `start_link`
handshake. Runtime-installed compiled Rust factories can also be started by
BEAM callers with `dreamvm:spawn_native/2,3`. That call links the child to the
caller and returns success after initialization and readiness. The native-only
supervisor examples cover Rust-authored trees.

## Panic containment

DREAM catches unwinding panics at its supported native boundaries:

- A BIF panic raises `error:rust_panic` in the calling BEAM process.
- An async, thread, or fiber process panic exits that process with
  `{rust_panic, Message}`.
- A typed or raw gen_server callback panic exits its backing process with the
  same tuple.
- A panic before process initialization is acknowledged returns that tuple in
  `SpawnError::InitFailed`.

The process panic message is a UTF-8 binary capped at 256 bytes. Links,
monitors, and supervisors observe the resulting exit reason.

Panic containment requires unwinding. `Vm::start` returns
`BootError::PanicAbort` when the binary uses `panic = "abort"`, and DREAM's
assembly command rejects that build configuration.

This is not a native-code security boundary. Memory corruption in unsafe code
or FFI, aborts, out-of-memory termination, fatal signals, and a second panic
during unwinding can still terminate the whole host process. Detached tasks
created directly by application code are also outside DREAM's process panic
boundary unless their failure is routed back into a DREAM process.

Do not panic from `Drop`. In particular, cancelling a suspended fiber unwinds
its coroutine stack so destructors run; a destructor panic during that unwind
is a double panic.

## Timeouts and cancellation

Request/reply operations clean up the work governed by their explicit timeout:

- `Node::eval(..., timeout)` and `Node::eval_terms(..., timeout)` unregister
  their reply alias and kill the temporary eval runner when the timeout expires
  or the pending Rust future is dropped.
- `Node::compile_and_load(..., timeout)` applies one timeout to scanning,
  parsing, compiling, and loading. Dropping it cancels the active eval runner.
  Completed stages are not rolled back, so cancellation can race with a final
  module load that already took effect.
- `Node::call(..., timeout)` unregisters its reply alias and server monitor,
  including an established distribution monitor for a remote destination. A
  late reply is dropped; dropping the pending Rust future performs the same
  cleanup, and the target server is not killed.
- `Node::call_blocking(..., timeout)` applies the same deadline and alias
  cleanup while parking an ordinary OS thread.
- `Node::reply` waits for bounded ingress capacity. Dropping it before ingress
  accepts the reply sends nothing; after `Ok(())`, the queued reply is
  irrevocable. `Node::reply_blocking` applies the same queueing contract from an
  ordinary OS thread.
- `Node::eval_blocking(..., timeout)` and
  `Node::eval_terms_blocking(..., timeout)` unregister the reply alias and kill
  the transient runner on timeout.
- `Node::compile_and_load_blocking(..., timeout)` shares one deadline across
  scan, parse, compile, and load. A completed stage is not rolled back.
- Fiber call deadlines remove their pending reply and monitor state. A timeout
  does not kill the target.

`AsyncCtx::call`, `ThreadCtx::call`, `Fiber::call`, process service call
actions, and `ServiceInitContext::call` use one monitored, alias-backed
request protocol under the original process. A timeout starts after
`global`/`via` resolution and covers admission, send, and reply waiting. A
timeout or dropped admitted async request retires the alias and monitor and
consumes matching queued replies before later mailbox operations proceed. It
does not terminate the caller or undo accepted server work; a final queued
reply may still win the timeout race. `Fiber::call` and blocking
`ThreadCtx::call` retain their coroutine and OS-thread execution models.

Self-call returns `ProcessCallError::CallingSelf` before publishing a request.
Server exits retain the exact monitor reason in `ProcessCallError::ServerDown`.
Reply decode errors retain the exact source and conversion cause. Direct pid
and local registered-name requests work without BEAM execution. `global` and
`via` resolution require BEAM execution and keep the existing process-terminal
cancellation policy while their resolver is running. Use explicit `apply` or
`apply_caught` when ordinary `gen_server:call/3` exception and cancellation
semantics are required.

An unpolled async request publishes nothing; its already-sealed inputs are
retired when the future is dropped. Dropping a generated process import before
it is polled likewise releases its prepared arguments. Apply and
`#[import(process)]` have no per-call deadline; dropping an active async apply
or process import terminates its original caller. An encoding or source
retirement panic selects the original `system_limit` during preparation,
independently of whether the returned future is polled.

Service action continuations retain the original state and reply capability.
A client timeout expires that client's reply alias while the service action
continues. A service terminal suppresses the continuation and unpublished
reply or next action. Ordinary `defer` replies continue to allow other service
callbacks while their independent future runs.

Async process-home lifecycle operations have two commit boundaries:

- `AsyncCtx::link`, `monitor`, `start_timer`, and `send_after` prepare state
  without publishing it. Dropping the future before it returns leaves no new
  link, monitor, or live timer. The commit is queued in the poll that returns
  success, before the relationship handle or timer reference becomes visible.
- `AsyncCtx::monitor_nodes`, `unlink`, `demonitor`, `read_timer`, and
  `cancel_timer` commit to scheduler work on their first poll. Dropping a
  pending `monitor_nodes` future abandons only its connected-node snapshot;
  node events remain subscribed and typed. Dropping the other futures abandons
  only their result: queued removals still apply, and a queued timer read stays
  non-destructive. A future that is never polled queues nothing.

For `Node::eval` and `Node::call`, one deadline covers bounded ingress,
execution, and the reply. Global and via calls include name resolution in the
same deadline. Timing out while a request is still waiting for ingress reclaims
its pending reply sender; timing out after dispatch unregisters the alias and,
for eval, kills the transient runner.

The blocking Node variants park their calling thread with an explicit
`Duration`: call, eval, plain typed imports, and runtime source compilation
require a deadline. Use them from an ordinary OS thread or
`tokio::task::spawn_blocking`. On a multi-thread Tokio task, DREAM enters
`block_in_place` so another worker can keep the runtime moving; prefer the async
sibling because the rest of that task pauses. A direct call on a current-thread
runtime panics. A call from a DREAM scheduler slot or fiber also panics; use the
async or fiber operation there. Thread process imports and apply instead run
on the original process thread, with its lifecycle and no per-call timeout.

Cancellation cleanup never blocks a dropping Rust task. A VM-scoped guard
queues the alias unregister on the scheduler's cleanup ingress; eval cleanup
also kills the transient runner. Normal reply, explicit timeout, and drop
consume the guard once, and a reply arriving after cleanup is discarded at the
spent alias.

Cancelling a process body is cooperative except for a scheduler fiber:

- A killed fiber is dropped on its scheduler thread. Its stack unwinds and its
  destructors run.
- Async and thread homes observe cancellation or VM teardown when their mailbox
  `recv` returns `None`. The body must return promptly.
- DREAM cannot interrupt an arbitrary blocking Rust or FFI call. A thread body
  stuck outside its mailbox may continue until that operation returns.

Runtime shutdown cancellation is not reported as a process panic. Call
`Vm::stop` for the graceful, bounded shutdown path; see
[Embedding DREAM](embedding.md) for the difference between `stop` and drop.

## Testing failure paths

Prefer matching the public enum and decoding owned BEAM reasons:

```rust
match node.spawn_process_blocking(spec) {
    Err(SpawnError::InitFailed { reason }) => {
        let failure: InitFailure = reason.decode()?;
        assert_eq!(failure.code, 42);
    }
    other => panic!("expected init failure, got {other:?}"),
}
```
