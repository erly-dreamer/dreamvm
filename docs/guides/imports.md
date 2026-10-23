# Typed imports

A typed import is a Rust function signature that stands for a BEAM function.
You declare `Elixir.MyApp.Pricing.quote/2` once, with Rust types, and call it
like any other Rust function: DREAM encodes the arguments, runs the BEAM
function, and decodes the reply.

The alternative is assembling a module, function, and argument list by hand and
picking the result apart afterwards. That is still available for genuinely
dynamic targets, but for a function you call repeatedly it is worth declaring
once.

The runnable version is the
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
```

The target MFA comes from the pieces you already wrote: module from the
attribute, function from the Rust name, arity from the parameter count. There
is no second place to keep in sync.

> Elixir modules use their full atom name, with the `Elixir.` prefix
> (`"Elixir.String"`). Erlang and Gleam modules use their lowercase atom name
> directly (`"lists"`).

## One declaration, three call styles

A plain `#[import]` declaration generates isolated-call wrappers. Each call
runs in a separate BEAM process; the three forms differ in how Rust waits:

```rust
// From an async process or Tokio task: await it.
let quote = pricing::quote(&node, "ABC-123".to_owned(), 2, Duration::from_secs(2)).await?;

// From a thread process or ordinary synchronous Rust: block.
let quote = pricing::quote_blocking(&node, "ABC-123".to_owned(), 2, Duration::from_secs(2))?;

// From a fiber: park the fiber, leave the scheduler thread free.
let quote = pricing::quote_fiber(fiber, "ABC-123".to_owned(), 2, Duration::from_secs(2))?;
```

They differ only in what they take as their first argument and how they
suspend. Calling a blocking wrapper from a scheduler or Fiber panics; it must not
block the scheduler. A current-thread Tokio task must also use the async form. See
[Process homes](process-homes.md) for which is which.

Every form takes an explicit timeout, for the same reason typed calls do: the
BEAM function may block, loop, or fail to reply at all.

## Use the original process instead

Declare `#[import(process)]` when the BEAM function must share your process's
pid, mailbox and dictionary:

```rust
#[beam_module("Elixir.MyApp.Pricing")]
mod process_pricing {
    #[import(process)]
    pub fn quote(sku: String, quantity: u64) -> Quote;
}

let quote = process_pricing::quote(&mut ctx, "ABC-123".to_owned(), 2).await?;
```

The Async form takes an exclusive `AsyncCtx` or borrowed `ServiceInitContext`.
Thread and Fiber bodies use the generated `_blocking` and `_fiber` siblings
with their own context. There is no timeout argument: the call belongs to the
original process's lifecycle. Borrowed and non-Send arguments encode and
retire before suspension. Dropping a dispatched async call terminates that
process, so retain and await it when the caller must continue.

A serialized service callback uses `quote_prepare(context, sku, quantity)` to
return an owned `ProcessImport<Quote>`, then returns
`TypedCallReply::import(call, resume)` or `TypedAction::import(call, resume)`.
Raw services use the corresponding actions with their owned state. Preparation
retains no callback borrow; the continuation receives the decoded result and
a fresh context after the original state resumes. See
[Call BEAM as your Rust process](calling-beam-from-rust.md#call-beam-as-your-rust-process)
and the [embedded-rules example](../../examples/embedded-rules/).

## Encoding and decoding

Arguments are encoded from your Rust types and the reply is decoded back, so
arguments need `Encode` and successful results need `Decode`, usually derived.
See [Messages and terms](messages-and-terms.md) for the mapping.

Erlang and Elixir conventionally reply with `{:ok, value}` or `{:error,
reason}`. Model that as an enum and it decodes directly:

```rust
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
```

Note what this keeps separate: `LookupResult::Error` is the application saying
"no such product", which is an ordinary answer. It is not the same thing as the
call failing.

## Errors at the boundary

The signature declares the *successful* return type, and the generated function
returns `Result<T, ImportError>`. Common call failures include:

- `Undef`: the module or function does not exist, or was dropped by a reload.
- `Raised(BeamException)`: the BEAM function raised. Class, reason, and
  stacktrace are preserved as BEAM values rather than flattened into a string,
  so you can match on them.
- `Timeout`: an isolated call's deadline elapsed before a reply arrived.
  Process imports have no per-call timeout.
- `Decode`: a reply arrived but did not fit the declared Rust type.
- `Unavailable`: this VM has no BEAM engine, so there is nothing to call.

The [import reference](../reference/rust-sdk/imports.md#handle-import-errors)
lists transport and encoding failures too. A raise in the Elixir code becomes
an `Err` in Rust rather than an unwind through your program. Modelling
application outcomes as an enum and call failures as `ImportError` keeps the two apart, which matters when you decide
which of them deserves a retry.

## When not to use a typed import

Use a process context's `apply` or `apply_fun` for dynamic targets that should
share the caller. Use `Node::eval` for isolated one-off evaluation where a
generated wrapper would only add indirection.
Typed imports earn their keep on stable functions you call from more than one
place.

## What to read next

- [Call BEAM code from Rust](calling-beam-from-rust.md): the wider picture,
  including dynamic evaluation.
- [Messages and terms](messages-and-terms.md): the codec these signatures use.
- [Calling BEAM example](../../examples/calling-beam/): typed imports and eval
  from all three process homes, with each failure shown.
