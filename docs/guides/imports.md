# Typed imports

A typed import is a Rust function signature that stands for a BEAM function.
You declare `Elixir.MyApp.Pricing.quote/2` once, with Rust types, and call it
like any other Rust function — DREAM encodes the arguments, runs the BEAM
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

The declaration generates a wrapper for each process home, because how you wait
for a reply depends on where you are running:

```rust
// From an async process or Tokio task: await it.
let quote = pricing::quote(&node, "ABC-123".to_owned(), 2, Duration::from_secs(2)).await?;

// From a thread process or ordinary synchronous Rust: block.
let quote = pricing::quote_blocking(&node, "ABC-123".to_owned(), 2, Duration::from_secs(2))?;

// From a fiber: park the fiber, leave the scheduler thread free.
let quote = pricing::quote_fiber(fiber, "ABC-123".to_owned(), 2, Duration::from_secs(2))?;
```

They differ only in what they take as their first argument and how they
suspend. Picking the wrong one is a compile error rather than a stalled
scheduler, which is the reason for three names instead of one. See
[Process homes](process-homes.md) for which is which.

Every form takes an explicit timeout, for the same reason typed calls do: the
BEAM function may block, loop, or fail to reply at all.

## Encoding and decoding

Arguments are encoded from your Rust types and the reply is decoded back, so
both directions need `Encode` and `Decode` — usually derived. See
[Messages and terms](messages-and-terms.md) for the mapping.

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
returns `Result<T, ImportError>`. `ImportError` is about the call itself:

- `Undef` — the module or function does not exist, or was dropped by a reload.
- `Raised(BeamException)` — the BEAM function raised. Class, reason, and
  stacktrace are preserved as BEAM values rather than flattened into a string,
  so you can match on them.
- `Timeout` — the deadline elapsed before a reply arrived.
- `Decode` — a reply arrived but did not fit the declared Rust type.
- `Unavailable` — this VM has no BEAM engine, so there is nothing to call.

A raise in the Elixir code becomes an `Err` in Rust rather than an unwind
through your program. Modelling application outcomes as an enum and call
failures as `ImportError` keeps the two apart, which matters when you decide
which of them deserves a retry.

## When not to use a typed import

Use `Node::eval` when the target module or function is decided at runtime, or
for one-off evaluation where a generated wrapper would only add indirection.
Typed imports earn their keep on stable functions you call from more than one
place.

## What to read next

- [Call BEAM code from Rust](calling-beam-from-rust.md) — the wider picture,
  including dynamic evaluation.
- [Messages and terms](messages-and-terms.md) — the codec these signatures use.
- [Calling BEAM example](../../examples/calling-beam/) — typed imports and eval
  from all three process homes, with each failure shown.
