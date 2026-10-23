# Calling BEAM functions from Rust

Rust code can call Erlang, Elixir, and Gleam modules through the same module,
function, and arity convention used by BEAM code. Use a typed import for a
stable function you call repeatedly. Use `Node::eval` when the target is
dynamic or a generated wrapper would add no value. If dynamic code stores or
shares the target, parse it into an `Mfa` once and use the `*_mfa` methods.

This page is the complete reference for that boundary: every call form, its
arguments, and its exact error and cancellation contract. If you have not made
a call from Rust before, start with
[Call BEAM code from Rust](../../guides/calling-beam-from-rust.md), which
introduces the same material at a higher altitude and points at a runnable
example.

This page uses the application prelude for codec and process types, then
imports the typed-import macro from its `imports` module. For the term
representation used by arguments and return values, see [Terms and the
codec](terms-and-codec.md).

## Declare a typed module

`beam_module` turns body-less Rust signatures into typed wrappers:

```rust
use dreamvm_native::prelude::*;
use dreamvm_native::imports::beam_module;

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

In async application code, call the generated function with a `Node`, the
declared arguments, and a timeout:

```rust
let quote = pricing::quote(
    &node,
    "ABC-123".to_owned(),
    2,
    std::time::Duration::from_secs(2),
).await?;
```

The declaration says that the BEAM target is
`Elixir.MyApp.Pricing:quote/2`. The wrapper encodes both arguments, runs the
function, and decodes its return term as `Quote`. Although the declaration says
`-> Quote`, each generated Rust function returns
`Result<Quote, ImportError>`.

Binary data uses `Bytes`. The macro rejects bare `Vec<u8>` arguments and
returns to catch binary/list mistakes; the native codec has no `ByteList`
wrapper. An explicitly modeled byte-list field uses `#[term(byte_list)]`, or
an owned-value call can carry an existing BEAM list. Other supported `Vec<T>`
imports keep the ordinary list contract.

Use an Elixir module's full atom name, such as `"Elixir.MyApp.Pricing"`. Erlang
and Gleam modules use their lowercase module atom, such as `"lists"` or
`"my_app_worker"`. Invalid module names are compile errors. The Rust function
name is converted to canonical snake case for the BEAM function name, and the
number of arguments determines the arity. For example, `HTTPStatus` targets
`http_status`, while a raw Rust identifier such as `r#type` targets `type`.

Every item inside the module needs `#[import]` or `#[import(process)]`. The body-less declarations
cannot be async, take `self`, or be generic. Plain imports generate the async `quote`
function plus `quote_blocking` and `quote_fiber`. The declaration remains an
ordinary function signature because the macro owns all three implementations.
Visibility and rustdoc comments on the module and functions are preserved.

The checked [embedded-rules example](../../../examples/embedded-rules) uses this
declaration against an Erlang module compiled into a live DREAM VM. That module
calls a typed Rust service before returning its decoded result.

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

### Call under the original process identity

Use `#[import(process)]` when BEAM code must use the caller's PID, mailbox,
process dictionary, or links:

```rust
#[beam_module("erlang")]
mod process_beam {
    #[import(process)]
    pub fn get_keys() -> Vec<Atom>;
}

let keys = process_beam::get_keys(&mut context).await?;
```

Pass an exclusive `&mut AsyncCtx` or `&mut ServiceInitContext` to the generated
async function. Pass `&mut ThreadCtx` to `get_keys_blocking`, or a cooperative
`&mut Fiber` to `get_keys_fiber`. These calls share the
original resident mailbox and run ordinary BEAM loading and error-handler
semantics. An init call runs before service readiness; only the state factory
can finish initialization.

Arguments encode and their original Rust owners retire when the generated
function is called, before suspension or polling its returned Async future.
Borrowed values and non-Send input owners therefore do not have to survive a
suspension. The Async future retains the exclusive process borrow and the
encoded arguments. Successful results decode into the declared Rust type.
BEAM exceptions return `ImportError::Raised` or `ImportError::Undef`, leaving the context usable.

Process imports have no per-import timeout. Dropping an active call cancels its
original process, so retain and await the future when the process must continue.
Dropping an unpolled future retires its prepared arguments without submitting a
BEAM call. Native-only runtimes return `ImportError::Unavailable`.

Generated process wrappers support Async, Thread, Fiber and borrowed service
initialization contexts. Fiber execution parks cooperatively and resumes on its
original scheduler thread; exiting a waiting Fiber retires its prepared inputs
and continuation there. Fiber seals arguments before execution admission even
without a BEAM engine, so an encoding failure can precede `Unavailable`.
In a serialized service callback, call the generated `get_keys_prepare(context)`
first. It returns an owned `ProcessImport<Vec<Atom>>` without retaining the
borrowed callback context. Pass it to `TypedCallReply::import` or
`TypedAction::import`; raw services use `CallReply::import(state, call, resume)`
or `Action::import(state, call, resume)`. The existing action loop retains the
original state and reply capability, then gives the continuation a decoded
`Result<T, ImportError>` and a fresh callback scope. Other callbacks stay queued
until it returns its next action. Handle preparation errors before returning an
action. Dropping an unused prepared call retires its arguments without running
BEAM; original process termination suppresses an active continuation. If
encoding or source retirement panics, the original process stops with `system_limit`.
The driver discards the callback's unpublished reply or action and retains its
state for termination, even if discarding a captured owner also panics.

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

When the same dynamic target is reused, a canonical `Mfa` keeps its module,
function, and arity together and avoids reparsing the names on every call:

```rust
use dreamvm_native::process::Mfa;

let absolute: Mfa = "erlang:abs/1".parse()?;

let result: i64 = node
    .eval_mfa(
        &absolute,
        &[-42_i64],
        std::time::Duration::from_secs(2),
    )
    .await?;
```

`eval_mfa` checks that the MFA's arity matches the argument count before it
dispatches. `eval_terms_mfa`, `eval_mfa_blocking`, and
`eval_terms_mfa_blocking` provide the same target form for heterogeneous terms
and OS-thread callers. The existing string methods remain convenient for
one-off calls.

If the BEAM code raises, the helper exits and the Rust caller receives
`EvalError::Raised`; it does not crash the native process. On timeout, DREAM
cancels the helper. DREAM also validates the dynamic module and function names
before dispatch. A name that cannot be a BEAM atom returns
`EvalError::InvalidModuleName` or `EvalError::InvalidFunctionName`; the source
is an `AtomError`. Both error types live in `dreamvm_native::process`. Prefer
`eval` in async code. `eval_blocking` follows the blocking-context contract
described below.

`eval` accepts a slice whose arguments all have the same Rust type. A
blocking caller can supply heterogeneous Rust values through selected sources:

```rust
use dreamvm_native::codec::EncodeSource;

let reply = node.eval_selected_sources_blocking(
    "audit",
    "record",
    vec![
        EncodeSource::from_owned("orders".to_owned()),
        EncodeSource::from_owned(vec![1001_u64, 1002]),
    ],
    std::time::Duration::from_secs(2),
)?;
```

The result remains an `OwnedTerm`; decode it with `OwnedDecodeSession` when its
shape is known. This is a blocking interface and follows the blocking-context
contract below. Async code can use a typed import for heterogeneous arguments,
or `eval_terms` when it already owns the argument terms.

`eval_terms` consumes its `OwnedTerm` arguments and returns the result as an
`OwnedTerm`. It has the same timeout, exception, and cancellation behavior as
`eval`. Its blocking counterpart is `eval_terms_blocking`, which also requires
an explicit timeout.

An async process home can capture its `Node` and await `Node::eval`. A thread
home can use `eval_blocking`. A fiber calls the same kind of isolated MFA
through its own handle:

```rust
use dreamvm_native::process::{Fiber, FiberEvalError};

fn absolute(fiber: &mut Fiber<'_>) -> Result<i64, FiberEvalError> {
    fiber.eval(
        "erlang",
        "abs",
        &[-42_i64],
        std::time::Duration::from_secs(2),
    )
}
```

`Fiber::eval` parks the coroutine rather than blocking the scheduler. It uses
the same finite-timeout, runner-cancellation, detached exception, and decoded
return contract as `Node::eval`, including typed dynamic-name validation.
`Fiber::eval_terms` is its heterogeneous owned-term form. A native-only runtime
returns `FiberEvalError::Unavailable` because no BEAM engine is present. A
fiber can reuse an `Mfa` through `eval_mfa` and `eval_terms_mfa`; an arity
mismatch returns without parking.

### Await a typed import from async application code

The generated function uses the same isolated runner, timeout, and cancellation
behavior as `Node::eval`:

```rust
let quote = pricing::quote(
    &node,
    sku,
    quantity,
    std::time::Duration::from_secs(2),
).await?;
```

Typed imports are useful when the MFA and its Rust types are stable enough to
declare once. They give call sites a normal Rust signature and register the
target for boot and reload validation.

The wrapper awaits bounded VM ingress capacity. If its timeout elapses or the
future is dropped, DREAM cancels the isolated helper process. The timeout begins
after Rust arguments have been encoded and bounds VM execution plus the reply
wait.

### Call a typed import from a fiber

Use the generated `_fiber` wrapper from a scheduler fiber:

```rust
let quote = pricing::quote_fiber(
    fiber,
    sku,
    quantity,
    std::time::Duration::from_secs(2),
)?;
```

The wrapper parks the fiber while the isolated BEAM process runs. It preserves
the same typed arguments, decoded return value, timeout, cancellation, and
`ImportError` contract as the async wrapper. Use `Fiber::eval` instead when the
MFA is dynamic or its argument shapes are not worth declaring as an import.

### Call from synchronous host code

The explicit `_blocking` wrapper uses the blocking isolated runner:

```rust
let quote = pricing::quote_blocking(
    &node,
    sku,
    quantity,
    std::time::Duration::from_secs(2),
)?;
```

Its timeout bounds VM execution and the reply wait; on timeout DREAM
unregisters the reply alias and kills the isolated helper. It runs directly on
an ordinary OS thread or in `tokio::task::spawn_blocking`. A direct call from a
multi-thread Tokio task hands the worker off with `block_in_place`; prefer the
async wrapper because the rest of that task pauses. A direct call on a
current-thread runtime panics. A DREAM scheduler slot or fiber also panics; use
the generated async or `_fiber` wrapper there.

## Handle import errors

Match `ImportError` rather than parsing its display text:

```rust
use dreamvm_native::imports::ImportError;

match pricing::quote(
    &node,
    sku,
    quantity,
    std::time::Duration::from_secs(2),
).await {
    Ok(quote) => use_quote(quote),
    Err(ImportError::Undef {
        module,
        function,
        arity,
    }) => eprintln!("missing import: {module}:{function}/{arity}"),
    Err(ImportError::Raised(exception)) => {
        eprintln!("BEAM code raised: {exception}");
    }
    Err(ImportError::Decode { source, error }) => {
        eprintln!("unexpected return term: {error}");
        inspect_or_retry_decode(source);
    }
    Err(error) => eprintln!("import failed: {error}"),
}
```

The variants are:

- `Undef`: the imported MFA itself is not exported;
- `Raised`: the target ran and raised, preserving class, reason, and
  stacktrace;
- `Timeout`: the host's timeout elapsed;
- `Unavailable`: the selected process context has no BEAM engine;
- `EncodingUnavailable`: argument sealing could not prepare a request;
- `Decode`: the success term did not decode as the declared Rust type; the
  exact term remains available in `source`;
- `DecodeRejected`: projection or storage refused the result, with the exact
  term available in `source`;
- `Dispatch`: the call could not be submitted to the VM;
- `VmStopped`: the VM stopped before replying; and
- `InvalidReply`: the runtime returned an invalid transport envelope and the
  variant retains that complete reply as an `OwnedTerm`.

`Timeout` is returned by isolated async, `_blocking`, and `_fiber` wrappers
when their supplied deadline elapses. Process imports have no timeout argument.
`#[import(inline)]` is unavailable.

An `undef` raised deeper inside an existing import is `Raised`, not `Undef`.
DREAM checks that the first stack frame names the declared target before using
the specialized variant.

For the relationship between `ImportError`, `EvalError`, BEAM exceptions, and
process exits, see [Failures, exits, and cancellation](lifecycle.md).

## Boot and reload validation

Each generated import registers its MFA in the final Rust binary. A VM checks
those registrations against its own code server:

- At boot, an import whose module is already loaded but whose export is missing
  causes `Vm::start` to return `BootError::Beam` with stage
  `BeamBootStage::MissingNativeImports`. Its `missing_native_imports` accessor
  exposes every missing target as a typed module, function, and arity record in
  deterministic order.
- A module not loaded at boot is allowed. DREAM checks its imports when the
  module is loaded later.
- A normal reload that removes an imported export is accepted, matching BEAM
  hot-code behavior. DREAM records the dangling import. Calling it returns
  `ImportError::Undef`.
- Set `VmConfig::strict_imports(true)` to reject a load that would break an
  import. The previous module generation remains active. This is a per-VM
  choice, so independent embedded VMs may use different policies.

Imports resolve the MFA at call time. A successful reload therefore serves the
next call without rebuilding the Rust binary.

From BEAM code, `dreamvm:native_info(NativePid)` includes the VM's current
`dangling_imports` list. `VmConfig::new()` is permissive. If an application
wants to choose the policy from an environment variable or configuration file,
it should parse that input itself and pass the resulting boolean to
`VmConfig::strict_imports`.

## Call a service when it owns independent state

Process imports can keep state in the original caller's dictionary and wait
for its mail. Plain imports isolate each call, so state in their temporary
caller does not persist. Use a separately addressed service when the BEAM side:

- owns state independently of the calling process;
- should be supervised and restarted independently;
- needs backpressure through a mailbox; or
- has a lifecycle that Rust callers should monitor.

For a stateful request/reply service, define a `Request` and use
`Node::call` or `ProcessHandle::call` from external Rust, or a process-owned
context/action `call` when its original caller identity matters. `Fiber::call`
uses its monitored request path directly. The target may be an
Elixir GenServer or a native typed service with the same wire protocol. See
[Messaging between Rust and BEAM processes](messaging.md) and [Choosing a
process home](process-homes.md).
