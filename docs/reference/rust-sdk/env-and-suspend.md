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

Async and thread processes run outside the VM scheduler. A fiber talks to the
scheduler through its own park-and-resume protocol.

## Native functions use a scoped call capability

A DREAM-native BIF receives `BifArgs` and `NativeCall`, and returns
`NativeOutcome`. The argument cohort grants lexical access to this call's
values; the call capability installs a result or stages an exception in the
executing process. Declare the BEAM arity explicitly:

```rust
use dreamvm_native::bif::{bif, BifArgs, NativeCall, NativeOutcome};

#[bif(module = "demo", arity = 0)]
fn always_true<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_bool(args, true)
        .expect("the result fits in the current process")
}
```

The scoped call capability is the callback environment. Application BIFs do
not receive a general process table or an ambient term-construction context.
Use explicit native process, service, or `Node` APIs for messaging, monitors,
timers, and other process effects.

## A BIF must give the scheduler back

A normal BIF runs on the calling process's scheduler thread. Keep it bounded;
do not perform a blocking system call, wait on a condition variable, call
`Handle::block_on`, or spin until another process replies.

The DREAM-native `#[bif]` surface does not support dirty registration. Use
an async or thread process for work that needs to wait or block. A fiber suits
a sequence of scheduler-owned operations that should read like synchronous
Rust. Supported Rustler dirty callbacks use their documented worker protocol;
see [Using Rustler resources](rustler-resources.md).

Runtime-owned trapping operations retain a future and park the calling
process. Completion returns through the scheduler's destination transaction.
Such a future must be `Send + 'static`, and its poll implementation must not
block. This internal protocol does not make an application BIF's Rust stack
resumable.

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
an ambient callback environment; scheduler-owned effects stay explicit
methods on the fiber handle.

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

- Keep synchronous BIF work bounded. Use an async or thread process home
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
