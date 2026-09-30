# Environment and suspension

Rust code can wait without blocking a VM scheduler, but the mechanism depends
on where that code runs. A BIF returns control to the dispatcher. A fiber parks
its coroutine and later continues on the same Rust stack. Async and thread
processes wait outside the scheduler in their usual Rust idiom.

Choose the process home first. See [Where Rust code runs](process-homes.md) for that
decision and [Failures, exits, and cancellation](lifecycle.md) for what
happens when a wait is cancelled or fails.

## Choose the waiting mechanism

| Context | How it waits | Does the Rust body continue after the wait? |
| --- | --- | --- |
| Synchronous BIF | It does not wait | Not applicable |
| Trapping BIF | Returns a trap future | No; the future produces the BIF result |
| Internal mailbox await | Returns `AwaitMailbox` | A one-shot continuation can finish the call |
| `ProcessSpec::fiber` | Calls a `Fiber` method | Yes |
| `ProcessSpec::async_task` | Uses `.await` | Yes |
| `ProcessSpec::thread` | Uses blocking APIs | Yes |
| Off-VM `Node` caller | Uses async or blocking `Node` methods | Yes |

The process-home and off-VM rows do not use `Env` suspension. Async and thread
processes already run outside the VM scheduler. A fiber talks to the scheduler
through its own park-and-resume protocol.

## `Env` is the synchronous BIF capability

A DREAM component BIF that needs process effects opts into an environment:

```rust
#[bif(
    module = "demo",
    name = "notify_later",
    arity = 3,
    cost = 10,
    wants_env = true
)]
fn notify_later(
    env: &mut dyn EnvOps,
    destination: Term,
    delay_ms: u64,
    message: Term,
) -> Result<Term, Exception> {
    let timer = env.send_after(&destination, delay_ms, message)?;
    Ok(Term::reference(timer.into()))
}
```

The macro decodes the typed `u64` before entering the body. A negative or
non-integer BEAM argument raises `badarg`. The two `Term` arguments are
intentional escape hatches because this BIF forwards arbitrary BEAM values.
Typed synchronous arguments may also borrow `&str` or `&[u8]`; those views
cannot escape the call. Return values must be owned and implement `Encode`.

`EnvOps` exposes non-suspending effects such as process identity, sending,
links and monitors, timers, local registration, process flags, reduction
charging, and inline `apply`. These operations complete while the calling BEAM
process owns the scheduler slot. Arming a timer does not suspend the BIF; it
returns a reference immediately and the timer sends a message later.

`dreamvm-native` reexports `#[bif]`, `EnvOps`, the term and exception types,
dirty-work cancellation, and NIF interception through its one-dependency
facade. The
[`native-sdk` external consumer](../../../tests/external-consumers/native-sdk/src/lib.rs)
compiles regular, environment-aware, and dirty BIFs through that facade.

The concrete call context and its non-suspending marker are runtime plumbing,
not part of the SDK. A BIF receives `&mut dyn EnvOps`; it does not construct or
name the environment itself. The usable suspend-and-resume API is `Fiber`.

## A BIF must give the scheduler back

A normal BIF runs on the calling process's scheduler thread. It must finish
quickly enough to preserve scheduler responsiveness. It must not perform a
blocking system call, wait on a condition variable, call `Handle::block_on`, or
spin until another process replies.

There are two supported shapes for work that cannot finish synchronously.

### Trap for asynchronous or offloaded work

A trapping BIF returns a future through the runtime's trap machinery. The
dispatcher stores that future on the calling process, parks the process, and
puts the future's term or exception into the BIF result when it completes.

For CPU-heavy or blocking native work, prefer the macro's dirty scheduling
surface:

```rust
#[bif(
    module = "demo",
    name = "compress",
    arity = 1,
    cost = 10,
    schedule = "dirty_cpu"
)]
fn compress(data: Bytes, cancel: CancelToken) -> Result<Bytes, Exception> {
    if cancel.is_cancelled() {
        return Err(Exception::error(Term::atom(Atom::known("cancelled"))));
    }

    let compressed = compress_owned(data.as_ref(), &cancel)
        .map_err(|_| Exception::badarg_no_interner())?;
    Ok(Bytes::from(compressed))
}
```

Dirty BIF arguments must be owned. The macro rejects borrowed parameters such
as `&[u8]` because the closure may move to the blocking pool. Returns use the
same owned `Encode` types as synchronous BIFs; DREAM encodes them on the worker
before handing the detached term back to the scheduler. Cancellation is
cooperative: long operations should check the supplied `CancelToken` at useful
boundaries.

An attributed scheduler call always hands the body to another thread and
returns a cancellable trap. Tokio-backed schedulers use their blocking pool for
both runtime flavors. A scheduler without a Tokio handle uses a standard worker
from the VM's bounded fallback pool. Four workers share a queue of 64 jobs;
saturation or worker-pool startup failure raises `error:system_limit` instead
of creating another thread. A direct shim call outside a scheduler slot remains
synchronous because no scheduler can resume a trap.

First-party BIF code can also produce a trap with the lower-level helpers. The
future must be `Send + 'static`, and polling it must not block. Move blocking
work to the appropriate pool before returning the future rather than hiding a
blocking operation inside `Future::poll`. DREAM's blocking file helper follows
the same scheduler rule across Tokio-backed and no-runtime drives; runtime
availability is never permission to run attributed blocking work inline.

### `AwaitMailbox` resumes one internal continuation

`AwaitMailbox` is an internal selective-receive outcome. It watches references
at fixed OTP reply positions:

- element zero of `{Ref, Reply}`;
- element one of `{'DOWN', Ref, ...}` or `{timeout, Ref, ...}`.

It does not run a user predicate in the inbox and does not express a general
Rust receive loop. A deadline resolves to `timeout`; an observable exit can
resolve to `interrupted`.

Internal runtime code can attach one single-use, process-owned completion
recipe. After a watched message, deadline, or exit interruption resolves the
await, the scheduler lends that outcome to the recipe under the caller's
destination context. The recipe can decode the reply, update captured Rust
state, release protocol-owned routing state, and install either the BIF's final
term or an exception. It runs on the scheduler thread, so it must remain short
and must not block or suspend.

The recipe does not turn a BIF into a resumable Rust stack. Local
variables from the original BIF body are gone unless the recipe owns their
plain-data or detached-resource form. Match, timeout, and interruption consume
the recipe once; cancellation drops it without invocation. Use a fiber when
Rust needs a receive loop, several waits, or blocking-looking control flow.
`AwaitMailbox` remains internal runtime plumbing rather than an
application-facing suspension API.

## Fibers resume the Rust body

A fiber owns a coroutine stack. Its methods record a request, yield the
coroutine, and let the scheduler perform the mailbox or resident effect.
The scheduler later supplies a result and execution continues after the method
call:

```rust
let spec = ProcessSpec::fiber(move |fiber| {
    loop {
        match fiber.recv::<Command>() {
            Delivery::Info(Command::Check(server, request)) => {
                let reply = fiber
                    .call(server, request, Duration::from_millis(500))
                    .map_err(|error| ExitReason::stop(error.to_string()))?;
                handle(reply);
            }
            Delivery::Info(Command::Stop) => return Ok(()),
            Delivery::Foreign(_) => continue,
            _ => {}
        }
    }
}).registered(name);
```

The current `Fiber` surface provides receive, timed receive, reference-selective
receive, sleep, self pid, send, call, pid multi-call, pg monitoring, local and
distributed pid lifecycle effects, node monitoring, and timer effects. It can
also evaluate a BEAM MFA with `eval` or `eval_terms`, parking the coroutine
while a crash-isolated runner executes the call. It does not dereference to
`Env`; scheduler-owned effects stay explicit methods on the fiber handle.

Fiber methods that need scheduler-owned resident state may park for a scheduler
slot even when the corresponding BEAM operation is normally immediate. For
example, the first `self_pid` query and `send` use the scheduler-side request
protocol.
Treat the methods as cooperative scheduling points rather than relying on
their current poll count.

## Values and suspension

Use Rust-owned decoded values or `OwnedTerm` whenever work crosses a
suspension or thread boundary. The native codec's `Decode` surface produces
owned application values. Lexical runtime projections do not grant a retained
process heap borrow.

### BIF arguments stay within the call

A synchronous native function decodes its declared protocol through the
runtime's bounded codec. For work handed to a trap or worker, retain the owned
Rust input or its detached `OwnedTerm` source. Do not capture a borrowed
resident projection in asynchronous work.

### Fiber deliveries own their backing

Fiber receives return `Delivery<T>` values backed by detached storage.
Decoded protocol values use `Decode`. `Down` and `Exit` reasons carry
`OwnedTerm`, and `Delivery::Foreign` retains the original owned message.

`Delivery::as_foreign_term()` returns `Option<&OwnedTerm>`. Its reference
borrows the delivery, so keep that delivery alive while using it. Clone the
owner when the value must outlive the delivery or move to another task.

## Keep the scheduler safe

- Keep synchronous BIF work bounded. Use a dirty BIF or another process home
  for blocking and long-running work.
- Do not block inside a trap future's poll implementation.
- Do not call blocking OS, filesystem, network, FFI, or sleep APIs from a
  fiber. A fiber parks only when it calls a `Fiber` method; ordinary blocking
  Rust blocks the entire VM scheduler thread.
- Use `ProcessSpec::async_task` for async libraries and
  `ProcessSpec::thread` for truly blocking or thread-affine libraries.
- Prefer async `Node` methods from Tokio tasks. A blocking twin can hand off a
  multi-thread runtime worker, but it pauses the rest of the task and panics on
  a current-thread runtime. Scheduler-owned contexts always reject it.
- Do not move or poll a fiber from another thread. DREAM pins each fiber to its
  first scheduler and enforces that invariant at runtime.
- Keep values crossing traps, threads, and off-VM channels owned. Use codec
  types or `OwnedTerm`, not a borrowed view into a process heap.
