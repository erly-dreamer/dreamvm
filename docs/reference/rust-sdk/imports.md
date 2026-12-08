# Calling BEAM functions from Rust

This page specifies the exact contracts for calling Erlang, Elixir, and Gleam
exports from Rust: `#[beam_module]`, `#[import]`, `#[import(process)]`,
`Node::eval*`, `Fiber::eval*`, `verify_beam_module_exports`, and error
handling.

For a task-oriented walkthrough, start with
[Call BEAM code from Rust](../../guides/polyglot/03-calling-beam-from-rust.md). For the term
representation of arguments and results, see
[Terms and the Rust codec](terms-and-codec.md). Every call form requires the
`beam-core` (or default `full`) Cargo feature and BEAM code on the VM's code
path; a Rust-only `actors` runtime returns `Unavailable`.

## `#[beam_module]` declaration rules

- **Module atom:** Pass the exact BEAM module atom to `#[beam_module("...")]`
  (full `"Elixir.MyApp.Pricing"` for Elixir modules; lowercase `"lists"` or
  `"my_app_worker"` for Erlang and Gleam modules).
- **Function name and arity:** Each body-less signature inside the `mod` block
  carries `#[import]` or `#[import(process)]`. The Rust identifier converts to
  snake case for the BEAM function name (`HTTPStatus` -> `http_status`,
  `r#type` -> `type`). Use `#[import(name = "valid?")]` to bind an exact BEAM
  name. Distinct Rust names can bind different arities of the same BEAM
  function. Two imports for the same module, function, and arity conflict.
  Declarations
  cannot be `async`, take `self`, or declare type parameters. Visibility,
  rustdoc comments, and declaration attributes such as `#[cfg]` and
  `#[deprecated]` are preserved: a `cfg` gates the declaration's registration
  and every generated wrapper for it.
- **Byte slices and lists:** Binary arguments and results use `Bytes` (or
  borrowed `&str` / `&[u8]` where supported). Bare `Vec<u8>` is rejected at
  compile time because `Vec<T>` encodes as a proper list.

## Model application results as terms

`ImportError` describes failure of the call boundary itself rather than an
application's domain error tuple. If a BEAM function returns `{ok, Value}` or
`{error, Reason}`, decode that shape into a Rust enum or declare a `Result`
return type:

```rust
# use dreamvm::imports::beam_module;
# use dreamvm::prelude::*;
#[derive(Decode)]
#[term(tuple)]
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
# fn main() {}
```

Declaring `Result<Out, DomainErr>` or an alias of it (where both types
implement `Decode`) maps `{ok, Out}` to `Ok(Out)` and
`{error, DomainErr}` to `Err(ImportError::Domain(err))`, while any unexpected
return shape produces `Err(ImportError::ResultDecode(DecodeFailure))` retaining
the raw term and field path:

```rust
# use dreamvm::imports::{ImportError, beam_module};
# use dreamvm::prelude::*;
#[derive(Decode)]
#[term(tag = "quote")]
pub struct Quote {
    pub cents: u64,
}

#[derive(Decode)]
pub enum PricingError {
    OutOfStock,
}

pub type QuoteResult = Result<Quote, PricingError>;

#[beam_module("Elixir.MyApp.Pricing")]
pub mod pricing {
    #[import]
    pub fn quote(sku: &str, qty: u64) -> QuoteResult;
}

async fn check_quote(node: &Node) -> Result<Quote, ImportError<PricingError>> {
    pricing::eval::quote(node, "SKU-1", 2, std::time::Duration::from_secs(2)).await
}
# fn main() {}
```

The same policy applies when a prepared `#[import(process)]` resumes a service
callback. For a manually decoded return type, implement `ImportResultPolicy`
or use `#[import(bare)]` to decode the entire returned term. `bare` also lets
Rust receive the decoded `Result<T, E>` as the success value.

Each `#[beam_module]` generates three explicit caller-scoped submodules for
every `#[import]` declaration:

- `pricing::eval::quote(&node, sku, qty, timeout).await` runs in an isolated
  BEAM process with a timeout;
- `pricing::apply::quote(&mut ctx, sku, qty).await` runs under the caller's PID
  on `AsyncCtx`, `CallbackCtx`, or `SerializedServiceContext` (supporting
  borrowed `&str` and `&[u8]` arguments without `'static` bounds); and
- `pricing::fiber::quote(&mut fiber, sku, qty)` runs under the fiber's PID on
  `Fiber`.

The submodules exist for every declaration, and each route wrapper carries the
declaration's visibility translated one module deeper: a private declaration
gets `pub(super)` routes inside the generated module, so no route reaches
further than the top-level wrapper does.

At startup, `node.verify_beam_module_exports()` checks every linked
`#[beam_module]` inventory declaration against the loaded `CodeServer` exports,
returning `BeamExportVerificationError` if any module, function, or arity is
missing. Dynamic heterogeneous calls pass a tuple directly to
`node.eval_mfa(&mfa!("mod", "fun", 2), (arg0, arg1), timeout).await` (via
`EvalArgs`), which checks `Mfa.arity` before encoding argument words.

## Choose a call mode

- **Isolated call** (`#[import]`, `Node::eval`, `Fiber::eval`): runs the
  function in a fresh BEAM helper process created for that call. It takes an
  explicit timeout, and a raise or hang leaves the caller alive.
- **Process call** (`#[import(process)]`, `AsyncCtx::apply`, `Fiber::apply`):
  runs the function as the calling Rust process, sharing its pid, mailbox,
  links, and process dictionary without a separate helper timeout.

Dropping an async isolated call after polling it requests termination of its
helper, including a helper waiting for module autoload. Any late reply is
discarded. An unpolled call starts no process. A prepared process import must
resume in the VM that packed it. A different VM reports `ImportError::ForeignVm`
to the continuation.

### Isolated calls with `Node::eval`

`Node::eval` runs the MFA in a fresh process with its own mailbox, reductions,
and failure boundary:

```rust
# use dreamvm::prelude::*;
# use dreamvm::process::EvalError;
async fn absolute(node: &Node) -> Result<i64, EvalError> {
    node.eval::<i64>("erlang", "abs", (-42_i64,), std::time::Duration::from_secs(2))
        .await
}
```

When the same dynamic target is reused, parse it into an `Mfa` once:

```rust
# use dreamvm::prelude::*;
use dreamvm::process::Mfa;

# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let vm = Vm::start_blocking(VmConfig::new())?;
# let node = vm.node();
let absolute: Mfa = "erlang:abs/1".parse()?;
let result: i64 = node.eval_mfa_blocking(&absolute, (-42_i64,), std::time::Duration::from_secs(2))?;
# Ok(()) }
```

`eval_mfa` and `eval_mfa_blocking` check the MFA's arity against the argument
count first; a mismatch returns `EvalError::ArityMismatch` without running
anything. Eval and apply share `EvalArgs`. Use `()` for no arguments,
`(value,)` for one, `((x, y),)` for one BEAM tuple, and `(items,)` for one
BEAM list. Tuples support up to 16 arguments. Slices, arrays, and vectors
support up to 255. Isolated eval rejects larger lists with `system_limit`
before it encodes any argument. Use `&[OwnedTerm]` when a dynamic argument
list mixes types.
The async methods encode borrowed arguments before returning the future.

If BEAM code raises, the helper exits and the caller receives
`EvalError::Raised { class, reason }`. When the target is not exported, the
result is `EvalError::Undef`. A raise of `undef` from deeper inside an exported
function is `Raised`. On timeout, DREAM kills the helper and returns
`EvalError::Timeout`. A module or function name that cannot be a BEAM atom
returns `EvalError::InvalidModuleName` or `EvalError::InvalidFunctionName`
before dispatch. A return value that does not decode returns
`EvalError::ResultDecode`, retaining the returned term and decode path.

### Isolated calls from a fiber

A fiber calls an isolated MFA through its own handle, parking the coroutine
instead of blocking the scheduler:

```rust
use dreamvm::process::{Fiber, FiberApplyError};

fn absolute(fiber: &mut Fiber<'_>) -> Result<i64, FiberApplyError> {
    fiber.eval("erlang", "abs", &[-42_i64], std::time::Duration::from_secs(2))
}
```

`Fiber::eval_mfa` reuses an `Mfa`, and `Fiber::eval_terms_mfa` takes
`OwnedTerm` arguments. Failures are `FiberApplyError`: `Undef`, `Caught` for a
raise, `Timeout`, `Encode`, `Decode`, `VmStopped`, or `BeamUnavailable` in a
runtime without BEAM execution.

### Isolated typed imports

A plain `#[import]` generates three top-level wrappers with the same isolated
semantics as `eval`:

| Caller | Wrapper |
| --- | --- |
| Async code | `quote(&node, ..., timeout).await` |
| Ordinary OS thread or `spawn_blocking` | `quote_blocking(&node, ..., timeout)` |
| Fiber | `quote_fiber(fiber, ..., timeout)` |

```rust
# use dreamvm::imports::{ImportError, beam_module};
# use dreamvm::prelude::*;
# use dreamvm::process::Fiber;
# #[derive(Decode, Encode)] #[term(tuple)] struct Quote { cents: u64 }
# #[beam_module("Elixir.MyApp.Pricing")]
# mod pricing { #[import] pub fn quote(sku: String, quantity: u64) -> Quote; }
fn from_a_thread(node: &Node) -> Result<Quote, ImportError> {
    pricing::quote_blocking(node, "ABC-123".to_owned(), 2, std::time::Duration::from_secs(2))
}

fn from_a_fiber(fiber: &mut Fiber<'_>) -> Result<Quote, ImportError> {
    pricing::quote_fiber(fiber, "ABC-123".to_owned(), 2, std::time::Duration::from_secs(2))
}
# fn main() {}
```

The timeout covers VM execution and the reply wait; when it elapses, DREAM
kills the helper and returns `ImportError::Timeout`.

The async `eval` and import wrappers run their call on Tokio's blocking pool.
Dropping the future does not cancel the call: the helper runs until it returns
or its timeout passes.

### Blocking-context rules

The `*_blocking` forms run directly on an ordinary OS thread or in
`tokio::task::spawn_blocking`. Called directly from a multi-thread Tokio task,
they hand the worker to another thread with `block_in_place`, stalling the rest
of that task; prefer the async form there. They panic on a current-thread Tokio
runtime and on a DREAM scheduler thread or fiber, where blocking would stall
the scheduler. Use the async or `_fiber` form in those contexts.

### Process imports under the caller's identity

Use `#[import(process)]` when BEAM code must run under the caller's pid,
mailbox, process dictionary, or links:

```rust
# use dreamvm::imports::{ImportError, beam_module};
# use dreamvm::prelude::*;
use dreamvm::process::AsyncCtx;

#[beam_module("erlang")]
mod process_beam {
    #[import(process)]
    pub fn get_keys() -> Vec<Atom>;
}

async fn my_keys(ctx: &mut AsyncCtx) -> Result<Vec<Atom>, ImportError> {
    process_beam::get_keys(ctx).await
}
# fn main() {}
```

Each process import generates four functions:

| Caller | Wrapper |
| --- | --- |
| `AsyncCtx` | `get_keys(&mut ctx).await` |
| `ThreadCtx` | `get_keys_blocking(&mut ctx)` |
| `Fiber` | `get_keys_fiber(fiber)` |
| Typed or raw `gen_server` callback | `get_keys_prepare(&mut context)` |

Arguments are encoded and dropped when the generated function is called, before
the returned future is first polled, so borrowed and non-`Send` arguments do
not cross a suspension point. A BEAM exception returns `ImportError::Raised`,
or `ImportError::Undef` when the target is not exported, and the process keeps
running.

A service callback cannot hold the process across a suspension, so
`get_keys_prepare` returns an owned `ProcessImport<Vec<Atom>>`. A typed
callback returns it with `TypedCallReply::import(import, resume)` or
`TypedAction::import(import, resume)`; `resume` receives `&mut self`, the
decoded `Result<Vec<Atom>, ImportError>`, and a fresh `ServiceContext`. A raw
`gen_server` callback uses `raw::CallReply::import(state, import, resume)` or
`raw::Action::import(state, import, resume)`. Dropping an unused
`ProcessImport` runs nothing.

## Handle import errors

Match `ImportError` directly rather than parsing its `Display` text:

```rust
# use dreamvm::imports::{ImportError, beam_module};
# use dreamvm::prelude::*;
# #[derive(Debug, Decode, Encode)] #[term(tuple)] struct Quote { cents: u64 }
# #[beam_module("Elixir.MyApp.Pricing")]
# mod pricing { #[import] pub fn quote(sku: String, quantity: u64) -> Quote; }
# async fn demo(node: &Node) {
match pricing::quote(node, "ABC-123".to_owned(), 2, std::time::Duration::from_secs(2)).await {
    Ok(quote) => println!("{quote:?}"),
    Err(ImportError::Undef { module, function, arity }) => {
        eprintln!("missing import: {module}:{function}/{arity}");
    }
    Err(ImportError::Raised(exception)) => eprintln!("BEAM code raised: {exception}"),
    Err(ImportError::Decode(error)) => eprintln!("unexpected return term: {error}"),
    Err(error) => eprintln!("import failed: {error}"),
}
# }
# fn main() {}
```

Variants:

- `Undef`: the imported MFA is not exported.
- `Raised(BeamException)`: the target ran and raised (`class` and
  `reason`).
- `Domain(E)`: the target returned `{error, DomainErr}` for a `Result<Out, E>`
  signature.
- `ResultDecode(DecodeFailure)`: cohort-based import return term did not match
  the declared type or `{ok, _}` / `{error, _}` shape.
- `Timeout`: an isolated call's deadline elapsed.
- `Unavailable`: the runtime has no BEAM execution engine.
- `Encode` / `Decode`: argument encoding or return decoding failed.
- `Dispatch`: the call could not be submitted to the VM.
- `VmStopped`: the VM stopped before replying.
- `InvalidReply`: the runtime returned a malformed reply envelope.

Imports resolve their MFA when called, so reloading a BEAM module serves the
new export on the next call without rebuilding the Rust binary. For stateful
BEAM actors with independent supervision and mailboxes, use message protocols
instead; see [Messaging](messaging.md) and
[Failures, exits, and cancellation](lifecycle.md).
