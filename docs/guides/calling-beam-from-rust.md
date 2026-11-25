# Call BEAM code from Rust

Rust code running on DREAM can call exported Erlang, Elixir, or Gleam
functions, decode their results, and handle BEAM exceptions as values. This
guide covers that direction. For the opposite one, exposing Rust so BEAM code
can call it, read [Call Rust from BEAM code](calling-rust-from-beam.md). Real
applications usually do both, and the two directions use the same terms, pids,
and processes.

There are two kinds of call. An **isolated** call (`Node::eval`, a plain
`#[import]`) runs the function in a fresh BEAM process with its own deadline. A
**process** call (`apply` on a process context, an `#[import(process)]`) runs
the function *as* your Rust process, with its pid, mailbox, and process
dictionary. The [calling-beam example](../../examples/calling-beam/) shows both.

## Make one call

Starting a VM gives you a `Node`, which is the handle you call through:

```rust
use dreamvm::prelude::*;
use std::time::Duration;

# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let otp_lib = dreamvm_test::toolchain::OtpInstallation::discover()?.root().join("lib");
let vm = Vm::start_blocking(VmConfig::new().library_dir(&otp_lib))?;
let node = vm.node();

let range: Vec<i64> = node.eval_blocking("lists", "seq", &[1_i64, 5], Duration::from_secs(2))?;
assert_eq!(range, [1, 2, 3, 4, 5]);
# Ok(()) }
```

That runs `lists:seq(1, 5)` and decodes the BEAM list into a `Vec<i64>`. The
arguments go the other way through the same conversion: Rust values are encoded
into BEAM terms for you.

That line introduces the vocabulary the rest of this guide uses.

**A module is just an atom.** Erlang and Gleam modules use their lowercase
name, like `"lists"` or `"my_app_worker"`. Elixir modules carry the `Elixir.`
prefix the Elixir compiler gives them, so `IO` is `"Elixir.IO"` and
`MyApp.Pricing` is `"Elixir.MyApp.Pricing"`. There is no separate registry of
callable functions; if BEAM code could call it, so can you.

**Isolated calls take a timeout.** The code can block, loop, or wait for a
message, so eval and plain imports take a `Duration`. When it elapses, DREAM
kills the helper process. Process calls take no timeout, because they are part
of your process's own execution.

**The result is a `Result`.** The error type describes the *call*, not your
application's idea of failure. A function that returns `{error, not_found}`
returned successfully as far as the boundary is concerned; decode that tuple
into a Rust enum.

## Give the VM some code to run

The most common first surprise is an empty VM. `VmConfig::new()` can execute
bytecode but starts with **no BEAM code path**, so `lists` is not there yet.
During development, point it at your installed OTP and Elixir libraries (for
example from `mise where erlang` / `mise where elixir`, or via
`dreamvm_test::toolchain::OtpInstallation::discover()` in tests):

```rust,no_run
use dreamvm::prelude::*;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let otp_root = PathBuf::from(
        std::env::var_os("DREAM_OTP_ROOT").ok_or("missing DREAM_OTP_ROOT")?,
    );
    let elixir_root = PathBuf::from(
        std::env::var_os("DREAM_ELIXIR_ROOT").ok_or("missing DREAM_ELIXIR_ROOT")?,
    );
    let config = VmConfig::new()
        .library_dir(otp_root.join("lib"))
        .library_dir(elixir_root.join("lib"));
    let _ = config;
    Ok(())
}
```

Drop the Elixir entry if you only need Erlang. For something you ship, use a
`RuntimeBundle` or `ApplicationBundle`, or assemble the application with
`dreamvm build`; your call sites do not change. A single module can also arrive
as compiled `.beam` bytes (`VmConfig::with_beam_bytes` at boot,
`Node::load_beam_bytes` later) or as Erlang source:

```rust,no_run
# use dreamvm::prelude::*;
# use std::time::Duration;
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start_blocking(VmConfig::new())?;
# let node = vm.node();
// Needs OTP's stdlib and compiler applications on the code path.
let module = node.compile_and_load_blocking(
    "-module(greet).\n-export([hello/1]).\nhello(Name) -> <<\"hello \", Name/binary>>.\n",
    Duration::from_secs(10),
)?;
assert_eq!(module.as_str(), "greet");
# Ok(()) }
```

`compile_and_load` runs OTP's scanner, parser, compiler (`compile:forms/2`), and
loader (`erlang:load_module/2`) inside DREAM without shelling out to `erlc`, so
the `stdlib` and `compiler` applications must be on the code path. A failure
reports the stage in a `CompileError`. Callers generating Core Erlang forms can
similarly compile in-process via `Node::eval` (`compile:forms/2` with
`[from_core, binary, return_errors]` followed by `erlang:load_module/2`)
instead of spawning `erlc +from_core`. See
[Embedding DREAM](../reference/rust-sdk/embedding.md) for the packaged forms.

## Call BEAM as your Rust process

An async or fiber process can call `Module:Function(Args)` under its own
identity. The call resolves as `erlang:apply/3` does: a loaded export, a BIF
such as `erlang:abs/1`, or a module that the code path autoloads on first use.
BEAM observes the original pid, mailbox, and process dictionary, and
the Rust body resumes with the decoded result:

```rust
# use dreamvm::prelude::*;
use dreamvm::process::{AsyncCtx, EvalError};

async fn quote_as_me(ctx: &mut AsyncCtx) -> Result<OwnedTerm, EvalError> {
    // Leave a request in our own mailbox for the Erlang code to receive.
    let me = ctx.self_pid();
    let _ = ctx.send(me, (atom("quote_request"), 120_u64, 20_u64)).await;
    ctx.apply::<OwnedTerm, OwnedTerm>("order_rules", "quote_in_process", &[]).await
}
# fn main() {}
```

Here `order_rules:quote_in_process/0` can selectively receive the
`quote_request` message, because it runs in the process whose mailbox holds it,
and anything it stores with `put/2` is still there for the next call.
`Fiber::apply` is the same operation for a fiber body, parking the fiber while
BEAM runs.

`apply` lets an uncaught BEAM exception end the process, as it would end an
Erlang process. `apply_caught` returns it instead, as
`EvalError::Raised { class, reason }` for an async or thread process, or
`FiberApplyError::Caught { class, reason }` for a fiber. A target that is not exported returns
`Undef`. A runtime without BEAM execution reports `Unavailable`.

`ThreadCtx::apply` and `apply_caught` do the same from a thread process: the
thread waits while its scheduler runs the BEAM code as that process. When an
uncaught exception ends the process, `apply` returns `EvalError::VmStopped`.

`apply_caught` catches what a `try` catches in Erlang. A `max_heap_size` kill
or an exit signal still ends the process, without returning to Rust.

An async `apply` future dropped before the scheduler starts it never runs. Once
the BEAM code runs as the process it cannot be abandoned halfway, so a
`with_process` body that drops the future then, for example in a `select!`, ends
the process with `kill`.

## Call a service as your Rust process

A process context's `call` makes an OTP `gen_server:call` from that process's
own pid, and decodes the reply as the request's `Reply` type:

```rust
# use dreamvm::prelude::*;
use dreamvm::process::{AsyncCtx, CallError};
use std::time::Duration;

#[derive(Encode, Decode, Request)]
#[reply(i64)]
struct GetCount;

async fn count(ctx: &mut AsyncCtx) -> Result<i64, CallError> {
    ctx.call(atom("counter"), GetCount, Duration::from_secs(1)).await
}
# fn main() {}
```

The destination is a pid, a process handle, or a locally registered name. A
thread body uses the same call without `.await`, and a fiber uses `Fiber::call`,
which reports `FiberCallError`. The call is monitored: a server that is gone or
exits first returns `CallError::ServerDown` with its exit reason, and a timeout
returns `CallError::Timeout`, retiring the request so a late reply is dropped.
Calling yourself returns `CallError::CallingSelf` without sending anything.

To reach a `{global, Name}` or `{via, Module, Name}` registration, call through
`Node::call` with a `NodeDest`, which resolves the name with
`Module:whereis_name/1` on each call.

## Borrow a process for a few calls

`Node::with_process` runs an async body on your own task as one real process,
for several operations that should share a caller:

```rust
# use dreamvm::prelude::*;
# use std::time::Duration;
# #[derive(Encode, Decode, Request)] #[reply(i64)] struct GetCount;
# struct Counter(i64);
# impl TypedGenServer for Counter {
#     type Calls = GetCount;
#     type Cast = NoMessage;
#     type Info = NoMessage;
# }
# impl HandleCall<GetCount> for Counter {
#     fn handle_call(&mut self, _: GetCount, _: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
#         self.0 += 1;
#         TypedCallReply::Reply(self.0)
#     }
# }
# #[tokio::main]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start(VmConfig::new()).await?;
# let node = vm.node();
# node.spawn_service(ServiceSpec::typed(|| Counter(0)).registered(atom("counter"))).await?;
let total = node
    .with_process(async |ctx| -> Result<i64, Box<dyn std::error::Error>> {
        let first = ctx.call(atom("counter"), GetCount, Duration::from_secs(1)).await?;
        let second = ctx.call(atom("counter"), GetCount, Duration::from_secs(1)).await?;
        Ok(first + second)
    })
    .await??;
# assert_eq!(total, 3);
# Ok(()) }
```

Both calls come from the same pid. Your task polls the body directly, so it may
borrow local and non-`Send` values, and waiting for a reply yields your
executor instead of blocking a thread. The process exits `normal` when the body
returns, and is killed if the body panics or the `with_process` future is
dropped first.

## Declare the calls you make often

Passing module and function names as strings is fine for a one-off. For a
function you call repeatedly, declare it once and get a real Rust signature:

```rust
# use dreamvm::imports::{ImportError, beam_module};
# use dreamvm::prelude::*;
# use std::time::Duration;
#[derive(Clone, Copy, Debug, Decode, Encode, Eq, PartialEq)]
#[term(tuple)]
struct Total {
    cents: i64,
}

#[beam_module("Elixir.CallingBeam.Orders")]
mod orders {
    /// `Elixir.CallingBeam.Orders:total/2`.
    #[import]
    pub fn total(subtotal: i64, credits: i64) -> Total;
}

fn order_total(node: &Node) -> Result<Total, ImportError> {
    orders::total_blocking(node, 1_000, 150, Duration::from_secs(2))
}
# fn main() {}
```

The Rust function name becomes the BEAM function name and the number of
parameters becomes the arity, so this declares `total/2`. Although the
declaration says `-> Total`, the generated function returns
`Result<Total, ImportError>`.

`Total` is an ordinary Rust struct that describes the term the Elixir function
returns. It maps to the tuple `{:total, cents}`: the type name is the tag, and
the fields are the elements in order. No term unpacking appears at the call
site. [Terms and the codec](../reference/rust-sdk/terms-and-codec.md) covers the
full mapping between Rust types and BEAM values.

Use a declared import when the target and its types are stable. Use
`Node::eval` when the target is decided at runtime, or when a declaration would
just restate a single call site. Both use ordinary BEAM dispatch: a VM-provided
built-in such as `erlang:atom_to_list/1` can be the direct target.

## Pick the form that matches where your code runs

Each plain `#[import]` generates three isolated-call functions, and `Node` and
`Fiber` offer matching `eval` forms. Which one you call depends on where the
*calling* code runs, not on what you are calling:

| Your code runs on | Import | Dynamic |
| --- | --- | --- |
| An ordinary OS thread, `main`, or `spawn_blocking` | `total_blocking(&node, ...)` | `node.eval_blocking(...)` |
| An async task or a DREAM async process | `total(&node, ...).await` | `node.eval(...).await` |
| A DREAM scheduler fiber | `total_fiber(fiber, ...)` | `fiber.eval(...)` |

The forms differ only in how they wait: the blocking form parks an OS thread,
the async form yields a future, and the fiber form parks just that fiber rather
than the scheduler thread it runs on.

Getting this wrong is caught rather than silently slow. Calling a `_blocking`
form from a DREAM scheduler or fiber panics instead of deadlocking the VM, and
so does calling it on a current-thread Tokio runtime. From a multi-thread Tokio
task it works but stalls that task, so prefer the async form there.

If a dynamic target is reused, parse it once:

```rust,no_run
# use dreamvm::prelude::*;
# use dreamvm::process::Mfa;
# use std::time::Duration;
# #[derive(Decode, Encode)] #[term(tuple)] struct Total { cents: i64 }
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start_blocking(VmConfig::new())?;
# let node = vm.node();
// Needs the compiled Elixir module on the code path.
let target: Mfa = "'Elixir.CallingBeam.Orders':total/2".parse()?;
let total: Total = node.eval_mfa_blocking(&target, &[1_000_i64, 150], Duration::from_secs(2))?;
# Ok(()) }
```

That text is Erlang atom syntax, which is why the Elixir module name needs the
quotes Erlang would need.

## Generate a call for the original process

When a process call's target and types are stable, declare `#[import(process)]`:

```rust
# use dreamvm::imports::{ImportError, beam_module};
# use dreamvm::prelude::*;
use dreamvm::process::AsyncCtx;
# #[derive(Decode, Encode)] #[term(tuple)] struct Quote { net: u64 }

#[beam_module("order_rules")]
mod rules {
    #[import(process)]
    pub fn last_quote() -> Quote;
}

async fn last(ctx: &mut AsyncCtx) -> Result<Quote, ImportError> {
    rules::last_quote(ctx).await
}
# fn main() {}
```

A thread body calls `last_quote_blocking(&mut ctx)` and a fiber calls
`last_quote_fiber(fiber)`. BEAM code runs as that process, and the return term
decodes as `Quote`. There is no timeout parameter and no helper process.
Arguments are encoded before the call suspends, so borrowed and non-`Send`
values are fine.

A service callback must return before the service handles its next message,
so it prepares the call with `last_quote_prepare(&mut context)` and returns it:
a typed callback with `TypedCallReply::import` or `TypedAction::import`, a raw
`gen_server` callback with `raw::CallReply::import` or `raw::Action::import`.
The service runs it as itself and resumes the callback with the result; a
caller waits for the reply the resume callback decides. An async service factory
(`ServiceSpec::typed_async`) can also make isolated calls through
`ServiceInitContext::node` before the service is ready. See the
[import reference](../reference/rust-sdk/imports.md) for the complete contract.

## Understand what an isolated call does

Eval and plain `#[import]` wrappers run the function in **a fresh BEAM process**
created for that call and thrown away afterwards. That explains their
isolation and failure behavior:

- **A raise does not reach you as a panic.** The helper process dies, and your
  Rust code gets an `Err`. The Rust program keeps running.
- **A timeout is enforced.** When the deadline passes, DREAM kills the helper.
  Nothing keeps running behind your back.
- **Dropping an async call's future does not cancel it.** The call runs on
  Tokio's blocking pool until it returns or its timeout passes, so choose a
  timeout you are willing to wait out.
- **State does not persist between calls.** The helper has its own mailbox and
  dies at the end. Use a process call when several operations should share a
  caller, and a [service or supervised worker](supervision.md) when state
  should outlive any one request.

## Handle the ways a call fails

Match the error rather than reading its text:

```rust
# use dreamvm::imports::{ImportError, beam_module};
# use dreamvm::prelude::*;
# use std::time::Duration;
# #[derive(Decode, Encode)] #[term(tuple)] struct Total { cents: i64 }
# #[beam_module("Elixir.CallingBeam.Orders")]
# mod orders { #[import] pub fn boom(reason: String) -> Total; }
# fn demo(node: &Node) {
match orders::boom_blocking(node, "invalid order".to_owned(), Duration::from_secs(2)) {
    Ok(total) => println!("{} cents", total.cents),
    Err(ImportError::Raised(exception)) => {
        // The class (error, exit, or throw), reason, and stacktrace are
        // kept as BEAM values.
        eprintln!("raised: {exception}");
    }
    Err(error) => eprintln!("call failed: {error}"),
}
# }
# fn main() {}
```

The common variants:

| Variant | What happened |
| --- | --- |
| `Raised` | The BEAM function raised. Class, reason, and stacktrace survive as BEAM terms, not as a formatted string. |
| `Timeout` | Your deadline elapsed; the helper process was killed. |
| `Undef` | The target is not exported. `Node::eval` also reports `InvalidModuleName` or `InvalidFunctionName` for a name that cannot be an atom. |
| `Decode` | The call succeeded, but the returned term is not the Rust type you asked for. |

`EvalError` (for `eval` and `apply`) and `ImportError` (for declared imports)
cover the same ground with slightly different variants. Both keep the BEAM
reason intact, so you can decode a structured error term instead of parsing a
message.

## Where to go next

- The [calling-beam example](../../examples/calling-beam/) shows isolated
  imports, eval, and a process-owned service request.
- [Calling BEAM functions from Rust](../reference/rust-sdk/imports.md) is the
  complete reference: process imports, every eval form, and the exact error and
  cancellation contract for each.
- [Terms and the codec](../reference/rust-sdk/terms-and-codec.md) for mapping
  richer values across the boundary.
- [Call Rust from BEAM code](calling-rust-from-beam.md) for the other
  direction.
