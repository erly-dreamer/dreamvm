# Environment and suspension

Rust code can wait without blocking a VM scheduler, but the mechanism depends
on where that code runs. A BIF returns control to the dispatcher. A fiber parks
its coroutine and later continues on the same Rust stack. Async and thread
processes wait outside the scheduler in their usual Rust idiom.

Choose the process home first. See [Where Rust code runs](01-tiers.md) for that
decision and [Failures, exits, and cancellation](05-lifecycle.md) for what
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

The last three rows do not use `Env` suspension. Their code is already outside
the VM scheduler, or, for a fiber, talks to the scheduler through the fiber's
own park-and-resume protocol.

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
    Ok(Term::reference(dreamvm_term::Ref::new(timer)))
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
[`native-sdk` external consumer](../../tests/external-consumers/native-sdk/src/lib.rs)
compiles regular, environment-aware, and dirty BIFs through that facade.

The concrete runtime type underneath this erased facade is `BifEnv`, a
non-suspending `Env`. The SDK exposes that implemented context and its
`NoSuspend` marker for code that needs to name the concrete type, but BIF
authors should normally use `&mut dyn EnvOps`. They do not construct an
environment themselves.

The lower runtime keeps an internal marker as compile-test scaffolding for a
possible suspendable environment. It is deliberately absent from
`dreamvm-native`: no runtime constructs it, and it has no application-facing
suspend method. The usable suspend-and-resume API is `Fiber`.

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
fn compress(data: Bytes, cancel: CancelToken) -> Result<Term, Exception> {
    if cancel.is_cancelled() {
        return Err(Exception::error(Term::atom(Atom::known("cancelled"))));
    }

    let compressed = compress_owned(data.as_ref(), &cancel)
        .map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term::binary(compressed))
}
```

Dirty BIF arguments must be owned. The macro rejects borrowed parameters such
as `&[u8]` because the closure may move to the blocking pool. Cancellation is
cooperative: long operations should check the supplied `CancelToken` at useful
boundaries.

Dirty scheduling is not a promise that another thread always exists. Without a
Tokio runtime, under DREAM's current-thread embedded driver, or outside a
scheduler slot, the generated wrapper runs the body inline. Code still needs a
bounded synchronous path in those modes.

First-party BIF code can also produce a trap with the lower-level helpers. The
future must be `Send + 'static`, and polling it must not block. Move blocking
work to the appropriate pool before returning the future rather than hiding a
blocking operation inside `Future::poll`.

### `AwaitMailbox` resumes one internal continuation

`AwaitMailbox` is an internal selective-receive outcome. It watches references
at fixed OTP reply positions:

- element zero of `{Ref, Reply}`;
- element one of `{'DOWN', Ref, ...}` or `{timeout, Ref, ...}`.

It does not run a user predicate in the inbox and does not express a general
Rust receive loop. A deadline resolves to `timeout`; an observable exit can
resolve to `interrupted`.

Internal runtime code can attach a single-use continuation with
`MailboxAwait::resume`. The scheduler invokes it after a watched message,
deadline, or exit interruption resolves the await. That continuation can
decode the owned reply, update captured Rust state, release protocol-owned
routing state, and return either the BIF's final term or an exception. It runs
on the scheduler thread, so it must remain short and must not block or suspend.

The continuation does not turn a BIF into a resumable Rust stack. Local
variables from the original BIF body are gone unless they were moved into the
callback, and the callback runs only once. Use a fiber when Rust needs a receive
loop, several waits, or blocking-looking control flow. `AwaitMailbox` remains
internal runtime plumbing rather than an application-facing suspension API.

## Fibers resume the Rust body

A fiber owns a coroutine stack. Its methods record a request, yield the
coroutine, and let the scheduler perform the mailbox or process-table effect.
The scheduler later supplies a result and execution continues after the method
call:

```rust
let spec = ProcessSpec::fiber(name, move |fiber| {
    loop {
        match fiber.recv::<Command>() {
            Delivery::Info(Command::Check(server, request)) => {
                let reply = fiber
                    .call(server, request, Deadline::ms(500))
                    .map_err(|error| ExitReason::stop(error.to_string()))?;
                handle(reply);
            }
            Delivery::Info(Command::Stop) => return Ok(()),
            Delivery::Foreign(_) => continue,
            _ => {}
        }
    }
});
```

The current `Fiber` surface provides receive, timed receive, reference-selective
receive, sleep, self pid, send, call, local multi-call, pg monitoring, and
local and distributed pid lifecycle effects, node monitoring, and timer
effects. It can also evaluate a BEAM MFA with `eval` or `eval_terms`, parking
the coroutine while a crash-isolated runner executes the call. It does not
dereference to `Env`; scheduler-owned effects stay explicit methods on the
fiber handle.

Fiber methods that need process-table access may park for a scheduler slot even
when the corresponding BEAM operation is normally immediate. For example, the
first `self_pid` query and `send` use the scheduler-side request protocol.
Treat the methods as cooperative scheduling points rather than relying on
their current poll count.

## Borrowed values and suspension

The safe rule is simple:

> A borrowed term may cross a suspension only when an owned Rust value keeps
> its detached, stable backing alive.

### BIF arguments stay within the call

`DecodeRef` can borrow strings, byte slices, and term views directly from a BIF
argument. That borrow is valid only for the synchronous call. It cannot move
into a dirty closure or trap future. Decode to an owned Rust type or detach an
unknown term as `OwnedTerm` before crossing that boundary.

`TermRef<'_>` is deliberately not `Send`. Dirty-BIF macro checks provide a
clearer error earlier, but the type itself is a second line of defense against
moving a process-heap view to another thread.

### Fiber deliveries own their backing

Fiber receives return `Delivery<T>` values that own detached storage. Decoded
protocol values use the owned `Decode` trait. `Down` and `Exit` reasons carry
owned `OffHeapTerm` values, and `Delivery::Foreign` retains the original owned
term.

`Delivery::borrow()` returns `Some(TermRef<'_>)` only for the `Foreign` arm.
That view borrows the `Delivery`, not the fiber or a process heap, so it remains
valid while the delivery remains alive, including across another fiber wait:

```rust
let delivery = fiber.recv::<Command>();

if let Some(term) = delivery.borrow() {
    fiber.sleep(10);
    inspect(term);
}
```

Do not generalize this into permission to retain arbitrary `Term` or `TermRef`
values. The ownership of this particular `Delivery` is what makes the example
safe.

## Keep the scheduler safe

- Keep synchronous BIF work bounded. Use a dirty BIF or another process home
  for blocking and long-running work.
- Do not block inside a trap future's poll implementation.
- Do not call blocking OS, filesystem, network, FFI, or sleep APIs from a
  fiber. A fiber parks only when it calls a `Fiber` method; ordinary blocking
  Rust blocks the entire VM scheduler thread.
- Use `ProcessSpec::async_task` for async libraries and
  `ProcessSpec::thread` for truly blocking or thread-affine libraries.
- Do not use `Node::eval_blocking`, `Node::call_blocking`, or
  `Node::compile_and_load_blocking` from a Tokio worker or scheduler-owned
  context.
- Do not move or poll a fiber from another thread. DREAM pins each fiber to its
  first scheduler and enforces that invariant at runtime.
- Keep values crossing traps, threads, and off-VM channels owned. Use codec
  types or `OwnedTerm`, not a borrowed view into a process heap.

The focused tests live in `dreamvm-bif-traits` for pole diagnostics,
`dreamvm-bif-macro` for dirty-argument ownership, `dreamvm-messaging` for owned
delivery borrows, and `dreamvm-sched` for trap, mailbox-await, and fiber
behavior.
