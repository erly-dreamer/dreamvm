# Calling BEAM functions from Rust

Rust code can call Erlang, Elixir, and Gleam modules through the same module,
function, and arity convention used by BEAM code. Use a typed import for a
stable function you call repeatedly. Use `Node::eval` when the target is
dynamic, the call should be asynchronous, or a generated wrapper would add no
value.

This guide uses the application-facing `dreamvm_native::prelude::*`. For the
term representation used by arguments and return values, see
[Terms and the codec](02-terms-and-codec.md).

## Declare a typed module

`beam_module` turns body-less Rust signatures into typed wrappers:

```rust
use dreamvm_native::prelude::*;

#[derive(Decode, Encode)]
#[term(tuple)]
struct Quote {
    cents: u64,
}

#[beam_module("Elixir.MyApp.Pricing")]
mod pricing {
    #[import]
    pub fn quote(sku: String, quantity: u64) -> Quote;
}
```

Call the generated function with a `Node` followed by its declared arguments:

```rust
let quote = pricing::quote(&node, "ABC-123".to_owned(), 2)?;
```

The declaration says that the BEAM target is
`Elixir.MyApp.Pricing:quote/2`. The wrapper encodes both arguments, runs the
function, and decodes its return term as `Quote`. Although the declaration says
`-> Quote`, the generated Rust function returns
`Result<Quote, ImportError>`.

Use an Elixir module's full atom name, such as `"Elixir.MyApp.Pricing"`. Erlang
and Gleam modules use their lowercase module atom, such as `"lists"` or
`"my_app_worker"`. Invalid module names are compile errors. The Rust function
name becomes the BEAM function name, and the number of arguments determines
the arity.

Every item inside the module needs `#[import]` or `#[import(inline)]`. Imported
functions cannot be async, take `self`, or be generic. Visibility and rustdoc
comments on the module and functions are preserved.

## Model application results as terms

`ImportError` describes failure of the call boundary. It does not represent an
application's normal error result. If the BEAM function returns
`{:ok, value}` or `{:error, reason}`, decode that shape into a Rust enum:

```rust
#[derive(Decode)]
struct Product {
    name: String,
}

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

Declaring an imported function as `-> Result<T, E>` is a compile error. BEAM
does not assign one universal meaning to tagged result tuples, so the protocol
type must describe the actual returned term.

## Choose a call mode

### Await an isolated call with `Node::eval`

`Node::eval` runs the MFA in a fresh BEAM process. The helper has its own
mailbox, reductions, and failure boundary. The caller awaits a result and may
set a timeout:

```rust
let absolute: i64 = node
    .eval(
        "erlang",
        "abs",
        &[-42_i64],
        std::time::Duration::from_secs(2),
    )
    .await?;
```

If the BEAM code raises, the helper exits and the Rust caller receives
`EvalError::Raised`; it does not crash the native process. On timeout, DREAM
cancels the helper. Use `eval_blocking` only from an ordinary OS thread, never
from a Tokio worker or the scheduler thread.

An async process home can capture its `Node` and await `Node::eval`. A thread
home can use `eval_blocking`. Fibers do not yet expose eval; see
[Known issues](known-issues.md#the-process-home-effect-surfaces-are-incomplete).

### Use a typed import from synchronous host code

Generated import wrappers are currently synchronous. With a public `Node`
host, the wrapper uses the same crash-isolated runner as `eval_blocking` and
therefore must also run off Tokio worker and scheduler threads:

```rust
let quote = pricing::quote(&node, sku, quantity)?;
```

Typed imports are useful when the MFA and its Rust types are stable enough to
declare once. They give call sites a normal Rust signature and register the
target for boot and reload validation.

There is not yet an async generated wrapper. In async code, call `Node::eval`
directly or move the synchronous import to `tokio::task::spawn_blocking`.

### Inline apply is an in-scheduler integration tool

`#[import(inline)]` declares that a target may run on the calling BEAM
process's stack and reductions:

```rust
#[beam_module("Elixir.MyApp.Units")]
mod units {
    #[import(inline)]
    pub fn millimetres_to_inches(value: f64) -> f64;
}
```

Inline code cannot receive, trap, or otherwise suspend. If it tries, DREAM
returns `ImportError::InlineSuspended` naming the MFA. Raised exceptions are
returned as `ImportError::Raised` to the Rust integration that invoked it.

The application-facing `Node` has no calling BEAM process, so it always uses
isolated evaluation and does not honor the inline marker. DREAM's internal
in-scheduler import host has the opposite constraint: it cannot wait for an
eval helper, so every call through that host runs inline. The current public
SDK does not expose a context where changing `#[import]` to
`#[import(inline)]` changes execution. Treat the marker as runtime-integration
metadata for now, not as an application-level performance switch. This gap is
tracked in [Known
issues](known-issues.md#typed-import-execution-modes-are-not-exposed-consistently).

## Handle import errors

Match `ImportError` rather than parsing its display text:

```rust
match pricing::quote(&node, sku, quantity) {
    Ok(quote) => use_quote(quote),
    Err(ImportError::Undef {
        module,
        function,
        arity,
    }) => eprintln!("missing import: {module}:{function}/{arity}"),
    Err(ImportError::Raised(exception)) => {
        eprintln!("BEAM code raised: {exception}");
    }
    Err(ImportError::Decode(error)) => {
        eprintln!("unexpected return term: {error}");
    }
    Err(error) => eprintln!("import failed: {error}"),
}
```

The variants are:

- `Undef`: the imported MFA itself is not exported;
- `Raised`: the target ran and raised, preserving class, reason, and
  stacktrace;
- `InlineSuspended`: inline code attempted to suspend;
- `Timeout`: the host's timeout elapsed;
- `Decode`: the success term did not decode as the declared Rust type;
- `Dispatch`: the call could not be submitted to the VM;
- `Closed`: the VM stopped before replying; and
- `InvalidReply`: the runtime returned an invalid transport envelope.

`Timeout` is part of the host contract, but neither shipped host currently
provides a timed import path: `Node` blocks without a timeout, while the
in-scheduler host runs inline. Use `Node::eval` when the call needs a bound.

An `undef` raised deeper inside an existing import is `Raised`, not `Undef`.
DREAM checks that the first stack frame names the declared target before using
the specialized variant.

For the relationship between `ImportError`, `EvalError`, BEAM exceptions, and
process exits, see [Failures, exits, and cancellation](05-lifecycle.md).

## Boot and reload validation

Each generated import registers its MFA in the final Rust binary. A VM checks
those registrations against its own code server:

- At boot, an import whose module is already loaded but whose export is missing
  causes `Dream::start` to return `BootError::MissingNativeImports`. The error
  lists every missing target found in that pass.
- A module not loaded at boot is allowed. DREAM checks its imports when the
  module is loaded later.
- A normal reload that removes an imported export is accepted, matching BEAM
  hot-code behavior. DREAM records the dangling import. Calling it returns
  `ImportError::Undef`.
- Set `DREAM_STRICT_IMPORTS=1` (or `true`) before constructing the VM to reject
  a load that would break an import. The previous module generation remains
  active. The setting is captured when each VM is created; changing the
  environment later does not update a running VM.

Imports resolve the MFA at call time. A successful reload therefore serves the
next call without rebuilding the Rust binary.

From BEAM code, `dreamvm:native_info(NativePid)` includes the VM's current
`dangling_imports` list. The strict setting has no `DreamConfig` builder yet;
the environment variable is the only application-facing configuration.

## Prefer a process boundary for state or waiting

An imported function is a good fit for a stateless computation or a one-shot
operation whose result is the function's return term. Use a process or service
boundary instead when the BEAM side:

- owns mutable state across calls;
- needs to receive messages or wait for I/O;
- should be supervised and restarted independently;
- needs backpressure through a mailbox; or
- has a lifecycle that Rust callers should monitor.

For a stateful request/reply service, define a `Request` and use
`Node::call`, `ProcessHandle::call`, or `Fiber::call`. The target may be an
Elixir GenServer or a native typed service with the same wire protocol. See
[Messaging between Rust and BEAM processes](04-messaging.md) and [Choosing a
process home](01-tiers.md).
