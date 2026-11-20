# Typed imports

A typed import is a Rust function signature that stands for a BEAM function.
You declare `Elixir.MyApp.Pricing.quote/2` once, with Rust types, and call it
like any other Rust function: DREAM encodes the arguments, runs the BEAM
function, and decodes the reply.

The alternative is assembling a module, function, and argument list by hand and
picking the result apart afterwards. That is still available for genuinely
dynamic targets, but for a function you call repeatedly it is worth declaring
once. The runnable version is the
[calling-beam example](../../examples/calling-beam/).

## Declaring imports

`beam_module` names the BEAM module; each `#[import]` is a body-less signature:

```rust
use dreamvm_native::imports::{ImportError, beam_module};
use dreamvm_native::prelude::*;

#[derive(Decode, Encode)]
#[term(tuple)]
struct Quote {
    cents: u64,
}

#[beam_module("Elixir.MyApp.Pricing")]
mod pricing {
    /// `Elixir.MyApp.Pricing:quote/2`.
    #[import]
    pub fn quote(sku: String, quantity: u64) -> Quote;
}
# fn main() {}
```

The target MFA comes from the pieces you already wrote: the module from the
attribute, the function from the Rust name, and the arity from the parameter
count. There is no second place to keep in sync. Types used in a declaration
come from the enclosing module.

> Elixir modules use their full atom name, with the `Elixir.` prefix
> (`"Elixir.String"`). Erlang and Gleam modules use their lowercase atom name
> directly (`"lists"`).

## One declaration, three call styles

A plain `#[import]` generates isolated-call wrappers. Each call runs in a fresh
BEAM process created for it; the three forms differ in how Rust waits:

```rust
# use dreamvm_native::imports::{ImportError, beam_module};
# use dreamvm_native::prelude::*;
# use dreamvm_native::process::Fiber;
# use std::time::Duration;
# #[derive(Decode, Encode)] #[term(tuple)] struct Quote { cents: u64 }
# #[beam_module("Elixir.MyApp.Pricing")]
# mod pricing { #[import] pub fn quote(sku: String, quantity: u64) -> Quote; }
# fn main() {}
// From async code: await it.
async fn from_async(node: &Node) -> Result<Quote, ImportError> {
    pricing::quote(node, "ABC-123".to_owned(), 2, Duration::from_secs(2)).await
}

// From a thread process or ordinary synchronous Rust: block.
fn from_a_thread(node: &Node) -> Result<Quote, ImportError> {
    pricing::quote_blocking(node, "ABC-123".to_owned(), 2, Duration::from_secs(2))
}

// From a fiber: park the fiber, leaving the scheduler thread free.
fn from_a_fiber(fiber: &mut Fiber<'_>) -> Result<Quote, ImportError> {
    pricing::quote_fiber(fiber, "ABC-123".to_owned(), 2, Duration::from_secs(2))
}
```

They differ only in their first argument and how they suspend. Calling a
blocking wrapper from a DREAM scheduler, a fiber, or a current-thread Tokio
runtime panics rather than stalling the VM; use the async or fiber form there.
See [Process homes](process-homes.md) for which is which.

Every form takes an explicit timeout, for the same reason typed calls do: the
BEAM function may block, loop, or never reply. When it elapses, DREAM kills the
helper process.

## Use the original process instead

Declare `#[import(process)]` when the BEAM function must share your process's
pid, mailbox, and dictionary:

```rust
# use dreamvm_native::imports::{ImportError, beam_module};
# use dreamvm_native::prelude::*;
use dreamvm_native::process::AsyncCtx;
# #[derive(Decode, Encode)] #[term(tuple)] struct Quote { cents: u64 }

#[beam_module("Elixir.MyApp.Pricing")]
mod process_pricing {
    #[import(process)]
    pub fn quote(sku: String, quantity: u64) -> Quote;
}

async fn quote_as_me(ctx: &mut AsyncCtx) -> Result<Quote, ImportError> {
    process_pricing::quote(ctx, "ABC-123".to_owned(), 2).await
}
# fn main() {}
```

The async form takes the process's `AsyncCtx`. Thread and fiber bodies use the
generated `_blocking` and `_fiber` siblings with their own context. There is no
timeout argument: the call belongs to the original process. Arguments are
encoded before the call suspends, so borrowed and non-`Send` values are fine.

A service callback uses `quote_prepare(&mut context, sku, quantity)` to get an
owned `ProcessImport<Quote>`, then returns it: a typed callback with
`TypedCallReply::import` or `TypedAction::import`, a raw `gen_server` callback
with `raw::CallReply::import` or `raw::Action::import`. The service runs the call as
itself and resumes the callback with the decoded result. See
[Calling BEAM functions from Rust](../reference/rust-sdk/imports.md#process-imports-under-the-callers-identity).

## Encoding and decoding

Arguments are encoded from your Rust types and the reply is decoded back, so
arguments need `Encode` and results need `Decode`, usually derived. See
[Messages and terms](messages-and-terms.md) for the mapping.

Erlang and Elixir conventionally reply with `{:ok, value}` or
`{:error, reason}`. Model that as an enum and it decodes directly:

```rust
# use dreamvm_native::imports::beam_module;
# use dreamvm_native::prelude::*;
# #[derive(Decode)] #[term(tuple)] struct Product { name: String }
#[derive(Decode)]
enum LookupResult {
    Ok(Product),
    Error(String),
}

#[beam_module("Elixir.MyApp.Catalog")]
mod catalog {
    #[import]
    pub fn lookup(sku: String) -> LookupResult;
}
# fn main() {}
```

This keeps two things apart: `LookupResult::Error` is the application saying
"no such product", which is an ordinary answer. It is not the same thing as the
call failing.

## Errors at the boundary

The signature declares the *successful* return type, and the generated function
returns `Result<T, ImportError>`. Common call failures:

- `Undef`: the function is not exported, for example after a reload removed it.
- `Raised(BeamException)`: the BEAM function raised. Class, reason, and
  stacktrace are kept as BEAM values rather than flattened into a string, so
  you can match on them.
- `Timeout`: an isolated call's deadline elapsed before a reply arrived.
  Process imports have no per-call timeout.
- `Decode`: a reply arrived but did not fit the declared Rust type.
- `Unavailable`: this VM has no BEAM engine, so there is nothing to call.

The [import reference](../reference/rust-sdk/imports.md#handle-import-errors)
lists encoding and transport failures too. A raise in Elixir code becomes an
`Err` in Rust rather than an unwind through your program. Modelling application
outcomes as an enum and call failures as `ImportError` keeps the two apart,
which matters when you decide which of them deserves a retry.

## When not to use a typed import

Use a process context's `apply` for a dynamic target that should run as the
caller. Use `Node::eval` for an isolated one-off call where a generated wrapper
would only add indirection. Typed imports earn their keep on stable functions
you call from more than one place.

## What to read next

- [Call BEAM code from Rust](calling-beam-from-rust.md): the wider picture,
  including dynamic evaluation.
- [Messages and terms](messages-and-terms.md): the codec these signatures use.
- [Calling BEAM example](../../examples/calling-beam/): typed imports and eval
  from all three process homes, with each failure shown.
