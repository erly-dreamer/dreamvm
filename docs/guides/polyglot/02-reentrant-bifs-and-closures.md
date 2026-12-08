# Call back on the same BEAM process

Let a parcel handler pass a function to Rust that can read the handler's own
process state. You'll call back into BEAM on the original PID (process ID), then
reverse direction and give a BEAM list operation a Rust closure with a captured value.

## Let the caller supply a function

In an [Erlang or Elixir starter](../start/03-start-from-beam.md), put this built-in function
(BIF) in a new `native/service/src/parcel_callbacks.rs` file and add
`mod parcel_callbacks;` to `native/service/src/lib.rs`. A *reentrant* BIF
can enter BEAM code again before it returns. DREAM supplies the first Rust
argument, a context for the process making the call. The BEAM caller supplies
the weight and the callback.

```rust
use dreamvm::bif::{BifAsyncCtx, BifCallError, bif};
use dreamvm::prelude::*;

#[bif(module = "parcel_callback")]
pub async fn with_weight(
    ctx: &mut BifAsyncCtx<'_>,
    weight: u64,
    read_weight: OwnedTerm,
) -> Result<(Pid, u64), BifCallError> {
    let caller = ctx.apply::<Pid>("erlang", "self", ()).await?;
    let _: Option<OwnedTerm> = ctx.pdict_put(atom("parcel_weight"), weight).await?;
    let seen = ctx.call_fun::<u64>(&read_weight, ()).await?;
    Ok((caller, seen))
}
```

Here `apply` calls a named export and `call_fun` invokes a function value.
Both take `()` for zero arguments. Rust's `::<Type>` syntax (the
*turbofish*) specifies the result to decode. `pdict_put` writes to the
caller's process dictionary, its private key-value store. Its `Option<T>`
returns the previous entry as `Some(value)` or `None` if the key was
absent. Try these in the development shell.

```erlang
Me = self().
{Me, 12} = parcel_callback:with_weight(12, fun() -> get(parcel_weight) end).
12 = erase(parcel_weight).
```

```elixir
me = self()
{^me, 12} = :parcel_callback.with_weight(12, fn -> Process.get(:parcel_weight) end)
12 = Process.delete(:parcel_weight)
```

The PID returned by Rust matches the one you saved before the call. The
callback read the weight Rust had just written, and removing it back in the
shell returned the very same value. All three steps used one process.

An ordinary BEAM anonymous function can capture local variables. Receive it
as an `OwnedTerm` so it can live across a Rust `.await`, then use `call_fun`
with its arity (the number of arguments it accepts). Returning a `BifCallError` with `?`
propagates an uncaught BEAM exception back to the caller.

## Pick where the Rust body runs

An `async fn` can suspend while waiting for BEAM. If an existing Rust API
needs synchronous control flow, a fiber (a suspendable stack) or a worker
thread can make the same calls without `.await`. Both examples ask BEAM to
identify the process executing the call.

```rust
# use dreamvm::{bif::{BifCallError, bif}, process::Pid};
use dreamvm::bif::{BifFiberCtx, BifThreadCtx};

#[bif(module = "parcel_callback", schedule = "fiber")]
pub fn fiber_pid(ctx: &mut BifFiberCtx<'_>) -> Result<Pid, BifCallError> {
    ctx.apply::<Pid>("erlang", "self", ())
}

#[bif(module = "parcel_callback", schedule = "thread")]
pub fn thread_pid(ctx: &mut BifThreadCtx<'_>) -> Result<Pid, BifCallError> {
    ctx.apply::<Pid>("erlang", "self", ())
}
```

```erlang
true = (self() =:= parcel_callback:fiber_pid()).
true = (self() =:= parcel_callback:thread_pid()).
```

```elixir
true = self() == :parcel_callback.fiber_pid()
true = self() == :parcel_callback.thread_pid()
```

The execution schedule changes where the Rust instructions run. BEAM still
sees your original PID. The default `dreamvm = "0.1"` dependency includes
the `fiber` feature. A fiber can yield at context operations.
Use a thread when a synchronous Rust library needs to block an OS thread.

## Bound a request to another process

Once dispatched, a same-PID `ctx.apply` runs to completion or exception
while the caller lives. It shares the caller's mailbox, process
dictionary, and links (connections that carry exit signals between processes). Dropping a Rust wait doesn't give that BEAM call a deadline.
If a separate server owns the scale reading, bound the wait for its reply
with `ctx.call`.

```rust
# use dreamvm::bif::{BifAsyncCtx, BifCallError, bif};
# use dreamvm::prelude::*;
use std::time::Duration;

#[derive(Encode, Decode, Request)]
#[reply(u64)]
pub enum ScaleCall {
    Weight,
}

#[bif(module = "parcel_callback")]
pub async fn read_scale(
    ctx: &mut BifAsyncCtx<'_>,
    scale: Pid,
) -> Result<u64, BifCallError> {
    ctx.call(scale, ScaleCall::Weight, Duration::from_secs(2)).await
}
```

The request goes to a `gen_server`, the standard BEAM request/reply server.
When the server keeps its current weight as a nonnegative integer, its
callback can return that value directly.

```erlang
handle_call(weight, _From, Weight) ->
    {reply, Weight, Weight}.
```

```elixir
def handle_call(:weight, _from, weight), do: {:reply, weight, weight}
```

Call `parcel_callback:read_scale(ScalePid)` in Erlang or
`:parcel_callback.read_scale(scale_pid)` in Elixir. A timeout ends the wait
for a reply. The server may already have handled the request. If Rust owns
a `Node` and needs to bound execution of a function in a fresh process, use
[`node.eval(module, function, args, timeout)`](03-calling-beam-from-rust.md).

## Give BEAM a captured Rust closure

Sometimes the collection belongs to BEAM and the per-item calculation belongs
to Rust. Here the Rust host starts a VM with `Vm::start` and gets its
`Node` from `vm.node()`, as in [Call BEAM from a Rust application](03-calling-beam-from-rust.md).
Configure it with OTP (Erlang's runtime and standard libraries) to use the
standard list module. Then pass that module a function created with `node.fun`.

```rust
use dreamvm::prelude::*;
use std::time::Duration;

async fn add_tare(node: &Node, tare: i64) -> Result<Vec<i64>, Box<dyn std::error::Error>> {
    let gross: Fun<(i64,), i64> =
        node.fun(move |(net,): (i64,)| net.saturating_add(tare))?;
    let weights = node.eval::<Vec<i64>>(
        "lists", "map", (gross, vec![10_i64, 20]), Duration::from_secs(2),
    ).await?;
    Ok(weights)
}
```

In `move |(net,): (i64,)|`, `move` captures the tare by value and the
trailing comma forms a one-element tuple for the callback argument.
`vec![...]` builds a Rust vector of weights. The return type uses
`Box<dyn std::error::Error>` as a catch-all for errors from creating or
calling the function.

Calling `add_tare(node, 3).await` yields `[13, 23]`. The unary function
carries the tare weight with it, so BEAM can apply the same adjustment to
each element. Here's the corresponding calculation entirely in each language.

```erlang
Tare = 3.
[13, 23] = lists:map(fun(Net) -> Net + Tare end, [10, 20]).
```

```elixir
tare = 3
[13, 23] = Enum.map([10, 20], fn net -> net + tare end)
```

`Fun<(i64,), i64>` describes a DREAM-created function with one integer
argument and an integer result. To start the Rust-owned node used here and
load your own functions on it, continue with
[calling BEAM from a Rust application](03-calling-beam-from-rust.md).
