# Environment and suspension

Rust code can wait without blocking a VM scheduler, but the mechanism depends
on where that code runs. A native function never waits: it finishes inside the
call. A fiber parks its coroutine and later continues on the same Rust stack.
Async and thread processes wait in their usual Rust idiom.

Choose the process home first. See [Where Rust code runs](process-homes.md) for that
decision and [Failures, exits, and cancellation](lifecycle.md) for what
happens when a wait is cancelled or fails.

## Choose the waiting mechanism

| Context | How it waits | Does the Rust body continue after the wait? |
| --- | --- | --- |
| `#[bif]` native function | It does not wait | Not applicable |
| `ProcessSpec::fiber` | Calls a `Fiber` method | Yes |
| `ProcessSpec::async_task` | Uses `.await` | Yes |
| `ProcessSpec::thread` | Uses blocking APIs | Yes |
| Off-VM `Node` caller | Uses async or blocking `Node` methods | Yes |

Async and thread processes run their bodies away from BEAM code. A fiber talks
to the scheduler through its own park-and-resume protocol.

## Native functions get the call, not the process

A DREAM-native function receives the call context and its arguments, and
returns a result or an error. Declare the BEAM arity explicitly:

```rust
use dreamvm::bif::{BifEnvDecode, BifErr, BifRet, BifVal, CoreBifEnv, bif};

#[bif(module = "demo", arity = 1)]
fn double<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(n) = args[0].as_small() else {
        return BifRet::err(BifErr::BadArg);
    };
    match env.encode(&(i128::from(n) * 2)) {
        Ok(doubled) => BifRet::ok(doubled),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}
```

`CoreBifEnv` (also aliased as `BifEnv`) lends the
caller's heap and the VM's atom table, ETS, resources,
and persistent terms for this call only; a function that needs none of them can
take a plain `BifCtx`. Neither is a process handle: a native function cannot
receive, monitor, link, start timers, or call another process. Use a native
process, a typed service, or `Node` for those effects.

## A native function must give the scheduler back

A native function runs on the calling process's scheduler thread. Keep it
bounded; do not perform a blocking system call, wait on a condition variable,
call `Handle::block_on`, or spin until another process replies.

Untyped `#[bif]` functions (taking `&mut CoreBifEnv` / `&[BifVal]`) run only on
the calling process's normal scheduler thread and do not accept a `schedule`
attribute. When a bounded CPU-heavy or blocking I/O function must leave the
scheduler thread, use `#[bif(..., typed, schedule = "dirty_cpu")]` or
`schedule = "dirty_io"` with owned parameter types (`Bytes`, `String`,
`Vec<u8>`) so DREAM can stage arguments onto the off-scheduler blocking pool
while parking only the calling BEAM process; see
[Writing native functions](native-functions.md#write-a-typed-bif-with-biftyped).
Use an async or thread process when work needs its own mailbox or lifecycle, or
a fiber for scheduler-owned operations that read like synchronous Rust.
Supported Rustler dirty callbacks use their documented worker protocol; see
[Using Rustler resources](rustler-resources.md).

## Fibers resume the Rust body

A fiber owns a coroutine stack. Its methods record a request, yield the
coroutine, and let the scheduler perform the mailbox or process effect. The
scheduler later supplies a result and execution continues after the method
call:

```rust
use std::time::Duration;
use dreamvm::prelude::*;
use dreamvm::process::FiberProcessSpec;

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Price {
    sku: i64,
}

fn price_checker() -> FiberProcessSpec {
    ProcessSpec::fiber(|fiber| loop {
        match fiber.recv::<i64>() {
            Delivery::Info(sku) => {
                let price = fiber
                    .call("prices", Price { sku }, Duration::from_millis(500))
                    .map_err(|_| FiberExit::stop("price_unavailable"))?;
                println!("{sku} costs {price}");
            }
            Delivery::Exit { .. } => return Ok(()),
            _ => {}
        }
    })
    .trap_exit(true)
}
# let _ = price_checker;
```

`Fiber` provides receive (`recv`, `recv_timeout`, `try_recv`), `sleep`,
`self_pid`, `register`, `send`, `cast`, `call`, `reply`, links and exits
(`link`, `unlink`, `exit`, `trap_exit`), monitors (`monitor`, `demonitor`), and
timers (`send_after`, `start_timer`, `cancel_timer`, `read_timer`). `apply`
and `apply_caught` run a loaded BEAM function in the fiber's own process;
`eval` and `eval_mfa` run one in a separate, isolated process. Each parks the
coroutine until the result is ready, and a VM without BEAM execution reports
`FiberApplyError::BeamUnavailable`.
Process effects stay explicit methods on the fiber handle.

A fiber method may park for a scheduler slot even when the corresponding BEAM
operation is normally immediate. Treat every `Fiber` method as a cooperative
scheduling point.

## Values and suspension

Use Rust-owned decoded values or `OwnedTerm` whenever work crosses a
suspension or thread boundary. The codec's `Decode` produces owned application
values; a `BifVal` is valid only during its call.

Fiber receives return `Delivery<T>` values backed by owned storage. Decoded
protocol values use `Decode`. `Down` and `Exit` carry the exact reason as an
`OwnedTerm`, and `Delivery::Foreign` holds a message that did not decode as `T`.

## Keep the scheduler safe

- Keep native function work bounded. Use an async or thread process for
  blocking and long-running work.
- Do not call blocking OS, filesystem, network, FFI, or sleep APIs from a
  fiber. A fiber parks only when it calls a `Fiber` method; ordinary blocking
  Rust blocks the entire VM scheduler thread.
- Use `ProcessSpec::async_task` for async libraries and
  `ProcessSpec::thread` for truly blocking or thread-affine libraries.
- Prefer async `Node` methods from Tokio tasks. A `_blocking` twin occupies the
  thread that calls it.
- Do not move or poll a fiber from another thread. DREAM pins each fiber to its
  first scheduler.
- Keep values crossing threads and off-VM channels owned. Use codec types or
  `OwnedTerm`, not a `BifVal`.
