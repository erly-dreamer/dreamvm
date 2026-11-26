# Calling BEAM functions from Rust

Rust code can call Erlang, Elixir, and Gleam functions through the same
module, function, and arity convention BEAM code uses. Use a typed import for a
stable function you call repeatedly. Use `Node::eval` when the target is
dynamic, or when a generated wrapper would add nothing.

This page is the complete reference for that boundary: every call form, its
arguments, and its error and cancellation contract. If you have not made a call
from Rust before, start with
[Call BEAM code from Rust](../../guides/calling-beam-from-rust.md). For the term
representation of arguments and results, see
[Terms and the codec](terms-and-codec.md). Every call form needs the default
`beam` feature and BEAM code on the VM's code path; a native-only runtime
returns `Unavailable`.

## Declare a typed module

`beam_module` turns body-less Rust signatures into typed wrappers:

```rust
use dreamvm::imports::beam_module;
use dreamvm::prelude::*;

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
# fn main() {}
```

The declaration names the BEAM target `Elixir.MyApp.Pricing:quote/2`. In async
code, call the generated function with a `Node`, the declared arguments, and a
timeout:

```rust
# use dreamvm::imports::{ImportError, beam_module};
# use dreamvm::prelude::*;
# #[derive(Decode, Encode)] #[term(tuple)] struct Quote { cents: u64 }
# #[beam_module("Elixir.MyApp.Pricing")]
# mod pricing { #[import] pub fn quote(sku: String, quantity: u64) -> Quote; }
async fn price(node: &Node) -> Result<Quote, ImportError> {
    pricing::quote(node, "ABC-123".to_owned(), 2, std::time::Duration::from_secs(2)).await
}
# fn main() {}
```

The wrapper encodes both arguments, runs the function, and decodes the return
term as `Quote`. Although the declaration says `-> Quote`, every generated
function returns `Result<Quote, ImportError>`.

Binary data uses `Bytes`. The macro rejects a bare `Vec<u8>` argument or return
type, because BEAM would see a list where you probably meant a binary. Other
`Vec<T>` types encode as ordinary lists.

Use an Elixir module's full atom name, such as `"Elixir.MyApp.Pricing"`. Erlang
and Gleam modules use their lowercase module atom, such as `"lists"` or
`"my_app_worker"`. The Rust function name, converted to snake case, is the BEAM
function name, and the number of parameters is the arity: `HTTPStatus` targets
`http_status`, and a raw identifier such as `r#type` targets `type`.

Every item inside the module needs `#[import]` or `#[import(process)]`. The
declarations cannot be async, take `self`, or be generic. Visibility,
rustdoc comments, and declaration attributes such as `#[cfg]` and
`#[deprecated]` are preserved: a `cfg` gates the declaration's registration and
every generated wrapper for it.

## Model application results as terms

`ImportError` describes failure of the call itself. It does not represent an
application's normal error result. If the BEAM function returns `{ok, Value}` or
`{error, Reason}`, decode that shape into a Rust enum:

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

Declaring an imported function as `-> Result<Out, DomainErr>` (where both `Out`
and `DomainErr` implement `Decode`) maps `{ok, Out}` to `Ok(Out)` and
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

#[beam_module("Elixir.MyApp.Pricing")]
pub mod pricing {
    #[import]
    pub fn quote(sku: &str, qty: u64) -> Result<Quote, PricingError>;
}

async fn check_quote(node: &Node) -> Result<Quote, ImportError<PricingError>> {
    pricing::eval::quote(node, "SKU-1", 2, std::time::Duration::from_secs(2)).await
}
# fn main() {}
```

Each `#[beam_module]` also generates three explicit caller-honest submodules for
every `#[import]` declaration so call sites state whether they run in an
isolated process or under the caller's own PID:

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
missing. Dynamic heterogeneous calls use `node.eval_args(&mfa!("mod", "fun", 2),
(arg0, arg1), timeout).await`, which checks `Mfa.arity` before encoding any
argument words.

## Choose a call mode

There are two kinds of call:

- An **isolated** call (`#[import]`, `Node::eval`, `Fiber::eval`) runs the
  function in a fresh BEAM process created for that call. It takes a timeout,
  and a raise or a hang cannot harm the caller.
- A **process** call (`#[import(process)]`, `AsyncCtx::apply`, `Fiber::apply`)
  runs the function as the calling Rust process: same pid, mailbox, and process
  dictionary. It takes no timeout, because it is part of that process's own
  execution.

### Isolated calls with `Node::eval`

`Node::eval` runs the MFA in a fresh process with its own mailbox, reductions,
and failure boundary:

```rust
# use dreamvm::prelude::*;
# use dreamvm::process::EvalError;
async fn absolute(node: &Node) -> Result<i64, EvalError> {
    node.eval("erlang", "abs", vec![-42_i64], std::time::Duration::from_secs(2))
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
let result: i64 = node.eval_mfa_blocking(&absolute, &[-42_i64], std::time::Duration::from_secs(2))?;
# Ok(()) }
```

`eval_mfa` and `eval_mfa_blocking` check the MFA's arity against the argument
count first; a mismatch returns `EvalError::Undef` without running anything.
The async forms take their arguments as an owned `Vec`; the blocking forms take
a slice. All arguments of one call share a Rust type; give them a common enum
or `OwnedTerm` type, or declare a typed import, when they differ.

If the BEAM code raises, the helper exits and the caller receives
`EvalError::Raised { class, reason }`. When the target is not exported, the
result is `EvalError::Undef`. A raise of `undef` from deeper inside an exported
function is `Raised`. On timeout, DREAM kills the helper and returns
`EvalError::Timeout`. A module or function name that cannot be a BEAM atom
returns `EvalError::InvalidModuleName` or `EvalError::InvalidFunctionName`
before dispatch. A return value that does not decode returns
`EvalError::Decode`, which keeps the returned term in `source`.

### Isolated calls from a fiber

A fiber calls the same kind of isolated MFA through its own handle, parking the
coroutine instead of blocking the scheduler:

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

A plain `#[import]` generates three wrappers with the same isolated semantics
as `eval`. They differ only in how the caller waits:

| Caller | Wrapper |
| --- | --- |
| Async code | `quote(&node, ..., timeout).await` |
| An ordinary OS thread, or `spawn_blocking` | `quote_blocking(&node, ..., timeout)` |
| A fiber | `quote_fiber(fiber, ..., timeout)` |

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
they hand the worker to another thread with `block_in_place`, which stalls the
rest of that task, so prefer the async form there. They panic on a
current-thread Tokio runtime, and on a DREAM scheduler thread or fiber, where
blocking would stop the VM from making progress. Use the async or `_fiber` form
in those places.

### Process imports under the caller's identity

Use `#[import(process)]` when BEAM code must use the caller's pid, mailbox,
process dictionary, or links:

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
| An `AsyncCtx` | `get_keys(&mut ctx).await` |
| A `ThreadCtx` | `get_keys_blocking(&mut ctx)` |
| A `Fiber` | `get_keys_fiber(fiber)` |
| A typed or raw `gen_server` callback | `get_keys_prepare(&mut context)` |

Arguments are encoded, and their Rust values dropped, when the generated
function is called, before the returned future is first polled. Borrowed and
non-`Send` arguments therefore never have to live across a suspension. The
result decodes into the declared Rust type. A BEAM exception returns
`ImportError::Raised`, or `ImportError::Undef` when the target is not exported,
and the process keeps running.

Process imports have no timeout. A fiber parks while BEAM runs and resumes on
its original scheduler thread. A thread process blocks its own thread.

A service callback cannot hold the process across a suspension, so
`get_keys_prepare` returns an owned `ProcessImport<Vec<Atom>>` instead. A typed
callback returns it with `TypedCallReply::import(import, resume)` or
`TypedAction::import(import, resume)`; `resume` gets `&mut self`, the decoded
`Result<Vec<Atom>, ImportError>`, and a fresh `ServiceContext`, and returns the
reply or action. A raw `gen_server` callback uses
`raw::CallReply::import(state, import, resume)` or
`raw::Action::import(state, import, resume)`, whose `resume` gets the state and
a fresh `Context`. Either way the service runs the call as its own process and
keeps other callbacks queued meanwhile; a caller waits for the reply `resume`
decides, and `take_reply_to` in `resume` still defers it. Dropping an
unused `ProcessImport` runs nothing.

## Handle import errors

Match `ImportError` rather than parsing its display text:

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

The variants are:

- `Undef`: the imported MFA is not exported;
- `Raised`: the target ran and raised; the `BeamException` keeps the class,
  reason, and stacktrace;
- `Timeout`: an isolated call's deadline elapsed;
- `Unavailable`: the runtime has no BEAM execution engine;
- `Encode`: an argument could not be encoded;
- `Decode`: the result did not decode as the declared Rust type;
- `Dispatch`: the call could not be submitted to the VM;
- `VmStopped`: the VM stopped before replying; and
- `InvalidReply`: the runtime returned a malformed reply envelope.

`#[import(inline)]` does not exist; use `#[import(process)]` to run under the
caller or `#[import]` for an isolated call.

For how `ImportError`, `EvalError`, BEAM exceptions, and process exits relate,
see [Failures, exits, and cancellation](lifecycle.md).

## Code loading and reloads

Imports resolve their MFA when called. A module loaded or reloaded after the
VM starts serves the next call without rebuilding the Rust binary. If a reload
removes an imported export, the next call returns `ImportError::Undef`.

## Call a service when it owns independent state

Process imports can keep state in the caller's process dictionary and wait for
its mail. Isolated imports start a fresh process each time, so nothing persists
between calls. Use a separately addressed service when the BEAM side:

- owns state independently of any caller;
- should be supervised and restarted on its own;
- needs backpressure through a mailbox; or
- has a lifecycle that Rust callers should monitor.

For a stateful request/reply service, define a `Request` and use `Node::call`
or `ProcessHandle::call` from outside the VM, or a process context's `call` to
make the request from that process's own pid. The target may be an Elixir
`GenServer` or a native typed service speaking the same protocol. See
[Messaging between Rust and BEAM processes](messaging.md) and
[Choose where native Rust runs](process-homes.md).
