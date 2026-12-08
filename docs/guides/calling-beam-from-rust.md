# Call BEAM code from Rust

Rust code running on DREAM can call exported Erlang, Elixir, or Gleam
functions, decode their results, and handle BEAM exceptions as values. This
guide covers calling from Rust into BEAM. For the opposite direction, read
[Call Rust from BEAM code](calling-rust-from-beam.md). Real applications often
do both using the same terms, pids, and processes.

There are two kinds of call. An **isolated** call (`Node::eval` or a plain
`#[import]`) runs the target function in a fresh BEAM process with its own
deadline. A **process** call (`apply` on a process context or
`#[import(process)]`) runs the function as your Rust process, sharing its pid,
mailbox, and process dictionary. The
[Rust and Elixir services example](../../examples/06-rust-and-elixir-services/README.md)
demonstrates calling between Rust and Elixir in a runnable project.

## Make one call

Starting a VM gives you a `Node`, which is the handle you call through:

```rust,no_run
use dreamvm::prelude::*;
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::with_otp()?)?;
    let node = vm.node();

    let range: Vec<i64> =
        node.eval_blocking("lists", "seq", &[1_i64, 5], Duration::from_secs(2))?;
    assert_eq!(range, [1, 2, 3, 4, 5]);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

That runs `lists:seq(1, 5)` and decodes the BEAM list into a `Vec<i64>`.
Arguments convert the other way through the same codec: Rust values encode into
BEAM terms automatically.

Three rules apply across every call style in this guide:

- **A module is an atom.** Erlang and Gleam modules use their lowercase name,
  such as `"lists"` or `"my_app_worker"`. Elixir modules carry the `Elixir.`
  prefix emitted by the Elixir compiler, so `IO` is `"Elixir.IO"` and
  `MyApp.Pricing` is `"Elixir.MyApp.Pricing"`. Any exported function BEAM code
  can call is callable from Rust.
- **Isolated calls take a timeout.** BEAM code can block, loop, or wait for a
  message, so `eval` and plain `#[import]` require a `Duration`. When the
  deadline elapses, DREAM kills the helper process. Process calls take no
  timeout because they execute as your process.
- **The outer `Result` describes the call boundary.** A BEAM function that
  returns `{:error, :not_found}` succeeded at the boundary; decode that tuple
  into a Rust enum so application errors stay distinct from transport or
  exception failures.

## Give the VM code to run

`VmConfig::new()` starts with an empty code path. In a project with a
`dreamvm.toml` manifest, call `VmConfig::from_project()` to attach the
configured OTP, Elixir, and project BEAM directories automatically with no
environment variables:

```rust,no_run
use dreamvm::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::from_project()?)?;
    let _node = vm.node();
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

Outside a `dreamvm.toml` project, `VmConfig::with_otp()` and
`VmConfig::with_elixir()` discover the installed OTP and Elixir libraries
automatically (honoring `DREAMVM_OTP_ROOT` and `DREAMVM_ELIXIR_ROOT` if you
set an explicit override). For standalone executables that ship their own
stdlib, use `VmConfig::with_embedded_otp()`, `VmConfig::with_embedded_elixir()`,
a `RuntimeBundle`, or `dreamvm build`.

You can also load individual `.beam` bytes (`VmConfig::with_beam_bytes` at
boot, `Node::load_beam_bytes_blocking` at runtime) or compile Erlang source inside the
VM (requires OTP `stdlib` and `compiler` on the code path):

```rust,no_run
# use dreamvm::prelude::*;
# use std::time::Duration;
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start_blocking(VmConfig::with_otp()?)?;
# let node = vm.node();
let module = node.compile_and_load_blocking(
    "-module(greet).\n-export([hello/1]).\nhello(Name) -> <<\"hello \", Name/binary>>.\n",
    Duration::from_secs(10),
)?;
assert_eq!(module.as_str(), "greet");
# Ok(()) }
```

`Node::load_beam_bytes_blocking` blocks its thread until the module is ready to call. In
async code, await `Node::load_beam_bytes` instead. Both wait at most five
seconds, and both run the module's `-on_load` function if it has one. A refused
load is `EvalError::Raised` with one of these reasons:

| Reason | Meaning |
| --- | --- |
| `badfile` | The bytes are not a module this VM accepts |
| `on_load_failure` | The module's `-on_load` function did not return `ok` |
| `pending_on_load` | An earlier load of the module is still running `-on_load` |
| `not_purged` | The VM keeps two versions of a module, and a process still runs the older one |

Giving up on a load, by timeout or by dropping the future, does not undo it.

## Declare typed imports for functions you call often

Passing module and function names as strings works well for one-off calls or
dynamic targets. For functions you call repeatedly, declare them once inside a
`#[beam_module]` block to get checked Rust signatures. Given an Elixir module:

```elixir
defmodule MyApp.Catalog do
  def lookup("SKU-1"), do: {:ok, {:product, "Widget", 1_500}}
  def lookup(_other), do: {:error, :not_found}
end
```

Declare the matching Rust import and result types:

```rust
use dreamvm::imports::{ImportError, beam_module};
use dreamvm::prelude::*;
use std::time::Duration;

#[derive(Clone, Debug, Decode, Encode, Eq, PartialEq)]
#[term(tuple)]
struct Product {
    name: String,
    cents: u64,
}

#[derive(Clone, Copy, Debug, Decode, Encode, Eq, PartialEq)]
enum LookupError {
    NotFound,
}

#[derive(Debug, Decode)]
enum LookupResult {
    Ok(Product),
    Error(LookupError),
}

#[beam_module("Elixir.MyApp.Catalog")]
mod catalog {
    /// Calls `MyApp.Catalog.lookup/1`.
    #[import]
    pub fn lookup(sku: String) -> LookupResult;
}

fn fetch_product(node: &Node, sku: String) -> Result<LookupResult, ImportError> {
    catalog::lookup_blocking(node, sku, Duration::from_secs(2))
}
# fn main() {}
```

The module name comes from `#[beam_module]`, the function name from the Rust
identifier, and the arity from the parameter count. Modelling `{:ok, value}`
and `{:error, reason}` as `LookupResult` keeps ordinary domain outcomes separate
from `ImportError` call failures. See [Messages and terms](messages-and-terms.md)
for how Rust structs, enums, maps, and tuples map to BEAM terms.

### Pick the call form that matches where your code runs

Each plain `#[import]` generates three isolated-call wrappers, and `Node` /
`Fiber` offer matching `eval` methods. Choose the form that matches your
caller's execution context:

| Where your Rust code runs | Typed `#[import]` | Dynamic `eval` |
| --- | --- | --- |
| Ordinary OS thread, `main`, or `spawn_blocking` | `lookup_blocking(&node, ...)` | `node.eval_blocking(...)` |
| Async task or DREAM async process | `lookup(&node, ...).await` | `node.eval(...).await` |
| DREAM scheduler fiber | `lookup_fiber(fiber, ...)` | `fiber.eval(...)` |

Calling a `_blocking` wrapper from a DREAM scheduler, a fiber, or a
current-thread Tokio runtime panics instead of deadlocking the VM; use the
async or fiber form there. If you reuse a dynamic target string, parse it once
with `Mfa` (`"'Elixir.MyApp.Catalog':lookup/1".parse()?`) and pass it to
`node.eval_mfa_blocking` or `node.eval_mfa`.

## Call BEAM as your Rust process

When BEAM code must observe your Rust process's pid, mailbox, or process
dictionary, use a process call instead of an isolated call. For dynamic
targets, call `apply` (or `apply_caught` to catch BEAM exceptions as values) on
`AsyncCtx`, `ThreadCtx`, or `Fiber`:

```rust
# use dreamvm::prelude::*;
use dreamvm::process::{AsyncCtx, EvalError};

async fn quote_as_me(ctx: &mut AsyncCtx) -> Result<OwnedTerm, EvalError> {
    let me = ctx.pid();
    let _ = ctx.send(me, (atom("quote_request"), 120_u64, 20_u64));
    ctx.apply::<OwnedTerm, OwnedTerm>("order_rules", "quote_in_process", &[]).await
}
# fn main() {}
```

For stable targets, declare `#[import(process)]`:

```rust
use dreamvm::imports::{ImportError, beam_module};
use dreamvm::prelude::*;
use dreamvm::process::AsyncCtx;

#[derive(Decode, Encode)]
#[term(tuple)]
struct Quote {
    net: u64,
}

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

Thread and fiber bodies call the generated `_blocking` and `_fiber` siblings
with their own context. Service callbacks prepare a process import with
`last_quote_prepare(&mut context)` and return it via `TypedCallReply::import`
or `TypedAction::import` (or `raw::CallReply::import` / `raw::Action::import`)
so the service resumes with the decoded result without blocking the scheduler.

To make an OTP `gen_server:call` from your process's pid, use `ctx.call` (or
`Node::call` with `NodeDest` for `{global, Name}` and `{via, Module, Name}`
destinations).

## Borrow a process for several calls

`Node::with_process` runs an async block on your calling task as one real
process so multiple calls share a single pid, mailbox, and process dictionary
while borrowing local non-`Send` values:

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

The process exits `normal` when the block returns and is killed if the block
panics or the future is dropped early.

## Handle call failures

Match on `ImportError` (for declared imports) or `EvalError` (for `eval` and
`apply`) rather than parsing formatted strings:

```rust
# use dreamvm::imports::{ImportError, beam_module};
# use dreamvm::prelude::*;
# use std::time::Duration;
# #[derive(Decode, Encode)] #[term(tuple)] struct Total { cents: i64 }
# #[beam_module("Elixir.MyApp.Orders")]
# mod orders { #[import] pub fn total(order_id: String) -> Total; }
# fn demo(node: &Node) {
match orders::total_blocking(node, "ord-1".to_owned(), Duration::from_secs(2)) {
    Ok(total) => println!("{} cents", total.cents),
    Err(ImportError::Raised(exception)) => {
        // Class (error, exit, or throw) and reason stay structured.
        eprintln!("raised: {exception}");
    }
    Err(error) => eprintln!("call failed: {error}"),
}
# }
# fn main() {}
```

The most common failure variants are `Raised` (the BEAM function raised an
exception, keeping its class and reason intact), `Timeout` (an
isolated call's deadline elapsed and its helper process was killed), `Undef`
(the target module or function is not exported), `Decode` (the returned term
did not match the Rust type), and `Unavailable` (the VM was compiled without a
BEAM engine). Because an isolated call spawns a disposable helper process,
exceptions do not unwind through Rust, and state does not persist across calls.

## Where to go next

- [Rust and Elixir services example](../../examples/06-rust-and-elixir-services/README.md):
  runnable project combining `VmConfig::from_project()`, `#[beam_module]`,
  resources, and live reload.
- [Calling BEAM functions from Rust (SDK reference)](../reference/rust-sdk/imports.md):
  exhaustive error variants, `eval`/`apply`/`fiber` submodules, and cancellation
  contracts.
- [Messages and terms](messages-and-terms.md): mapping structs, enums, maps,
  and tuples across the boundary.
- [Call Rust from BEAM code](calling-rust-from-beam.md): the reverse direction.
