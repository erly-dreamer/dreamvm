# Call BEAM code from Rust

Rust code running on DREAM can call exported Erlang, Elixir, or Gleam
functions, decode their results, and handle BEAM exceptions as values. This
guide covers that direction. For the opposite one, exposing Rust so BEAM code
can call it, read
[Call Rust from BEAM code](calling-rust-from-beam.md). Real applications
usually do both, and the two directions use the same terms, pids, and
processes.

Use `#[import(process)]` for a declared function or a process context's `apply`
for a dynamic target when BEAM must share your Rust process's pid, mailbox and
dictionary. Plain `#[import]` and `Node::eval` run isolated calls with their
own process and deadline.

The [calling-beam example](../../examples/calling-beam/) shows isolated calls.
[Embedded rules](../../examples/embedded-rules/) runs Async and Thread
process-owned calls through a bundled Erlang module and a linked Rust helper.

## Reuse one process from a borrowed async body

Use `Node::with_process` when an external request handler needs one real caller
across several operations. The body runs on your executor and borrows an
exclusive `AsyncCtx`; local values and typed call inputs need neither `Send`
nor a static lifetime.

For a request type that implements `Request`, a borrowed view can enter the
ordinary process-owned service call:

```rust
let values = vec![20_u64, 22];
let reply = node.with_process(async |ctx| {
    ctx.call(service_pid.clone(), Sum { values: &values }, CALL_TIMEOUT).await
}).await??;
```

That body can also use `apply` and `apply_fun` before or after the call. Each
operation retains the same pid, mailbox and process dictionary. Encoding stays
on the caller's executor; only an owned inert recipe crosses into the VM, where
ordinary heap limits and argument checks still apply.

Normal return closes the process before returning the body result. A caught
BEAM exception stays available through `apply_caught`; a typed process request
preserves its own resolver, server, timeout, and reply-decoding errors.
An uncaught exception or VM stop returns `ProcessScopeError::Closed`. A Rust
panic returns `Panicked` and exits that process with `rust_panic`. Dropping the
scope future kills its original process and retires pending work. Unread mail
and resource ownership belong to that same lifetime.

`Node::try_assume_pid_scope` imports a sending address; it does not create an
execution context. `Node::eval` keeps its separate process and per-call deadline.

## Make one call

Starting a VM gives you a `Node`, which is the handle you call through:

```rust
use dreamvm_native::prelude::*;

let vm = Vm::start_blocking(config)?;
let node = vm.node();

let range: Vec<i64> = node.eval_blocking("lists", "seq", &[1_i64, 5], CALL_TIMEOUT)?;
```

That runs `lists:seq(1, 5)` and decodes the BEAM list into a `Vec<i64>`. The
arguments go the other way through the same conversion: Rust values are encoded
into BEAM terms for you.

Three things in that line make up the vocabulary the rest of this guide uses.

**A module is just an atom.** Erlang and Gleam modules use their lowercase
name, like `"lists"` or `"my_app_worker"`. Elixir modules carry the `Elixir.`
prefix the Elixir compiler gives them, so `IO` is `"Elixir.IO"` and
`MyApp.Pricing` is `"Elixir.MyApp.Pricing"`. There is no separate registry of
callable functions; if BEAM code could call it, so can you.

**Isolated calls require a timeout.** Eval and plain imports take a `Duration`,
because the code can block, loop, or wait for a message. Process imports use the
original process lifecycle and take no timeout argument.

**The result is a `Result`.** The error type describes the *call*, not your
application's idea of failure. A function that returns `{:error, :not_found}`
returned successfully as far as the boundary is concerned; decode that tuple
into a Rust enum.

## Give the VM some code to run

The most common first surprise is an empty VM. `VmConfig::new()` can execute
bytecode but starts with **no BEAM code path at all**, so `lists` is not there
yet. During development, point it at installed OTP and Elixir:

```rust
VmConfig::new()
    .library_dirs([otp_root.join("lib"), elixir_root.join("lib")])
    .start_application("elixir")
```

Drop the Elixir entries if you only need Erlang. For something you ship, swap
the filesystem directories for a `RuntimeBundle`, or assemble the application
with `dreamvm build`. Your call sites do not change. See
[Embedding DREAM](../reference/rust-sdk/embedding.md) for the packaged forms.

## Call BEAM as your Rust process

An Async, Thread or Fiber process can enter an exported BEAM function through
its own context. BEAM observes the original pid, mailbox, dictionary and group
leader. Return resumes the original Rust body with an independently owned
`OwnedTerm`; the Thread form returns on the same OS thread.

For example, the async body in [embedded rules](../../examples/embedded-rules/)
queues an order request before entering Erlang:

```rust
ctx.send(ctx.self_pid(), (atom("quote_request"), 120_u64, 20_u64))
    .map_err(|error| SelectedNativeExitSource::shutdown(error.to_string()))?;
let result = ctx.apply(atom("order_rules"), atom("quote_in_process"), vec![])
    .await
    .map_err(|error| SelectedNativeExitSource::shutdown(error.to_string()))?;
```

`quote_in_process/0` selectively receives that request, computes the quote
using a registered Rust service and a linked `#[bif]` fee helper, stores it in
the process dictionary, and returns `{process_quote, self(), Quote}`. Rust can
read the dictionary through another apply and receive messages left by BEAM.
The runnable example uses generated process imports to decode the result and
checks identity, dictionary and unread mail for both homes. The lower-level
`apply` form above returns an `OwnedTerm` for an explicit decoder.

`ctx.apply_caught(...)` returns `ProcessApplyError::Exception` with the exact
class, reason and BEAM stacktrace. An uncaught exception terminates the process.
An owned local or external fun uses `apply_fun` or `apply_fun_caught` with the
same result and process-state rules. VM-provided builtin funs work without a
loaded OTP wrapper module. An invalid fun or wrong argument count includes the
runtime's `dreamvm_native_apply:apply/2` entry frame in its exception stacktrace.
Accepted tail calls discard that frame, even if the called function raises.

A process started with `spawn(Module, Function, Arguments)` or resumed by
`erlang:hibernate/3` has no BEAM caller above its entry function. A native BIF
entry follows the same rule: `erlang:error(boom)` exits with `{boom, []}`,
while an invalid `hd/1` call retains its genuine failing-BIF frame and argument
list. Internal entry code does not add another caller frame. BEAM callbacks
retain their own call frames through yields, collection, return and exceptions.
Invalid `hibernate/3` arguments fail before the stack is discarded, preserving
the faulting BIF frame and its original arguments in the exception.

After OTP bring-up, `erlang:fun_info(Fun, pid)` reports the VM's original init
process for a local fun, even if another process created the fun. Its ETF
encoding uses that same identity. Unregistering the `init` name does not change
it. A fun's reported PID does not identify the process that executes it.
Thread calls use the same method names without `.await`.

A target entered directly from Rust does not emit an initial function-call
trace event. BEAM call instructions executed inside that target retain their
ordinary tracing behavior. When tracing a wrapper, observe its nested BEAM
calls rather than relying on an event for the Rust-selected entry itself.

Initial targets use the runtime's ordinary code path and error handler. A
missing module can load before the call enters its function; an absent export
or unavailable file follows ordinary BEAM `undef` behavior. Embedded runtimes
require explicit code admission and do not load absent modules automatically.
A native-only runtime reports `Unavailable`. Dropping a dispatched async
apply future before it returns terminates the applying process and closes the
context, including
when a result was published concurrently. This also applies to racing the call
in `select!`. Admission errors preserve the caller. See
[Process homes](../reference/rust-sdk/process-homes.md) for the full contract.

## Call a service as your Rust process

Use `ctx.call(destination, request, timeout).await` from an Async body when
registry lookup and the service request must use your process's pid and
dictionary. The request implements `Request` and `Encode`; its associated
`Reply` is decoded for you. A Thread body uses the same call without `.await`. Its request and destination
may borrow non-Send local data; they encode and retire on that thread before
BEAM runs. `ServiceInitContext::call` seals its inputs synchronously too, so an
async factory can release local Rc values before awaiting the returned future.

```rust
let count = ctx.call(service_pid, GetCount, Duration::from_secs(1)).await?;
```

Destinations are encoded as ordinary BEAM values: a pid, a registered-name
atom, `{Name, Node}`, `global`, or `{via, Module, Name}`. The process-home
request uses the caller's pid and mailbox with one monitor-alias request
transaction. `global` and `via` resolution run under that original process, so
a resolver sees its dictionary and can send to its mailbox. Direct local pid
and name requests also work in a native-only runtime. Registry destinations
require BEAM execution.

`Fiber::call` and `Fiber::multi_call` use the same process-owned request
protocol. They accept borrowed request values and `Timeout::infinity()`;
direct calls also work in a native-only VM. Resolver failures retain their
exception source on `ProcessCallError::Resolve`. A resolver result of
`undefined` reports `ServerDown(noproc)`; another non-pid result is retained
as `ProcessCallError::InvalidResolverResult(source)`. `Fiber::send` uses the same
original-process resolver and accepts borrowed message inputs. It returns
after message publication, without waiting for recipient processing.
Resolver exceptions and absent targets return `UnroutableDestination`.
That copyable send error summarizes other resolver failures; request calls
preserve their resolver error sources.

The [calling-beam example](../../examples/calling-beam/) keeps a direct async
request beside the same request forwarded by a serialized typed service action.
Its output test checks both paths.

The request timeout starts after registry resolution and covers resident
admission, send, and reply waiting. It does not bound arbitrary registry code.
A timeout retires its alias, monitor, and queued matching reply before the
caller can reuse the mailbox; accepted server work continues and a late reply
is dropped. Dropping an admitted AsyncCtx or initialization request future
performs the same caller-preserving cleanup. ThreadCtx and Fiber calls are
synchronous, with no separately droppable wait. Serialized service call
actions retain their request through the continuation, timeout, or service
teardown.
Calling yourself returns `ProcessCallError::CallingSelf` before publication,
leaving the context usable. A matching reply that fails typed decoding retains
the exact source and conversion cause on `ProcessCallError::Decode` or
`ProcessCallError::DecodeRejected`.
Source encoder failures preserve their `EncodeRejection` in
`ProcessCallError::EncodeRejected`; `EncodingUnavailable` identifies request
admission or result storage refusal.

These process-home requests are not ordinary `gen_server:call/3`: self-call
and caller-cancellation behavior are intentionally different. Use
`ctx.apply("gen_server", "call", ...)` or `ctx.apply_caught(...)` when the
ordinary OTP call's exception and process-terminal cancellation semantics are
required. Dropping an active `apply` future or async `global`/`via` resolver
still follows the existing process-terminal apply policy.

The [calling-beam example](../../examples/calling-beam/) also returns a
`Resource` and an opaque `OwnedTerm` from one typed service call. The retained
map contains large binaries and an anonymous fun. The example passes the same
map back to `maps:size/1`, extracts its fun, and invokes it through
`erlang:apply/2` without decoding the map's children into Rust types.

Service callbacks use `TypedCallReply::call(&mut context, destination,
request, timeout, resume)` or the matching raw `CallReply::call` constructor.
The serialized one-shot continuation retains the service state and original
reply capability while its process sends the monitored request. It resumes
with the typed reply or exact `ProcessCallError`. `ServiceInitContext::call`
uses the same request protocol before initialization returns its state.

## Call BEAM while keeping service state exclusive

A typed call handler prepares a generated import and returns an action to
suspend its callback and run BEAM under the service's pid. The embedded rules
service queues its request through the borrowed context, then enters the loaded rules module:

```rust
let service_pid = context.self_pid().clone();
context.send_self((atom("discount_request"), request.subtotal, request.credits))
    .expect("live service queues its owned request");
let prepared = process_rules::discount_in_process_prepare(context)
    .expect("discount arguments encode");
TypedCallReply::<_, Self>::import(prepared, move |_, result, _| {
    let discount = result.expect("rules return the declared discount");
    assert_eq!(discount.caller, service_pid);
    TypedCallReply::Reply(Discounted {
        net: discount.net, service_fee: discount.service_fee,
    })
})
```

The runnable [embedded rules](../../examples/embedded-rules/) consumer contains
the generated declaration and complete handler. Erlang receives that request
from the service's original mailbox, calls the linked Rust fee helper, retains its
discount in its dictionary, and returns the service pid with the discount.
The Rust continuation checks that pid before replying.

The callback's return type is `TypedCallReply<Reply, Self>`; the second type
names the state resumed by its one-shot continuation. That continuation gets a
fresh borrowed `ServiceContext`, so it never holds a context across an await.
Other service callbacks remain queued while BEAM runs. Generated imports
return caught BEAM exceptions as `ImportError`. For a dynamic target, use
`apply_caught` to inspect a BEAM exception in its `ProcessApplyResult`
continuation. Raw `CallReply<State>` has the same
actions; capture the original `Call` to retain its reply capability.

Startup, cast, info and foreign-message handlers use `TypedAction<Self>` for
the same operation. Their continuation updates the state and returns its next
action without a call reply.

For raw services, cast, info and continue callbacks return `raw::Action<State>`.
An apply continuation consumes and returns their state. `Action::ContinueWith`
chains another continue callback before the next mailbox message; it keeps that
ordering even when the current callback suspends for BEAM. Synchronous state
factories receive no process context. A `typed_async` factory borrows an
exclusive `ServiceInitContext`, so it can call BEAM or another service before
returning state. Returning state completes initialization; the borrowed context
cannot be retained in that state. The typed `started` callback and raw init
continue instruction run after initialization.

A service apply uses the ordinary target-loading and owned-result rules above.
Caller timeout or cancellation closes the caller's reply alias without interrupting
the service operation. Service exit or VM shutdown cancels it. Deferred reply
work remains a separate choice that allows the service to handle more messages
while the deferred future runs.

## Declare the calls you make often

Passing module and function names as strings is fine for a one-off. For a
function you call repeatedly, declare it once and get a real Rust signature:

```rust
#[beam_module("Elixir.CallingBeam.Orders")]
mod orders {
    /// `Elixir.CallingBeam.Orders:total/2`.
    #[import]
    pub fn total(subtotal: i64, credits: i64) -> super::Total;
}
```

The Rust function name becomes the BEAM function name, and the number of
parameters becomes the arity, so this declares `total/2`. Call it like any
other Rust function:

```rust
let total = orders::total_blocking(node, 1_000, 150, CALL_TIMEOUT)?;
```

Although the declaration says `-> super::Total`, the generated function returns
`Result<Total, ImportError>`.

`Total` here is an ordinary Rust struct that describes the term the Elixir
function returns:

```rust
#[derive(Clone, Copy, Debug, Decode, Encode, Eq, PartialEq)]
#[term(tuple)]
struct Total {
    cents: i64,
}
```

That maps to the Elixir tuple `{:total, cents}`: the type name is the tag, and
the fields are the elements in order. No term unpacking appears at the call
site. [Terms and the codec](../reference/rust-sdk/terms-and-codec.md) covers the
full mapping between Rust types and BEAM values.

Declaring imports buys you two things beyond tidiness: the argument and return
types are checked by the Rust compiler, and DREAM knows the target exists so it
can be validated at boot and after a code reload.

Use a declared import when the target and its types are stable. Use
`Node::eval` when the target is decided at runtime, or when writing a
declaration would just restate a single call site. Both forms use ordinary BEAM
dispatch semantics: a VM-provided built-in such as `erlang:atom_to_list/1` can
be the direct target and takes precedence over the stub body in `erlang.beam`.

## Pick the form that matches where your code runs

Each plain `#[import]` generates three isolated-call functions, and
`Node`/`Fiber` offer the matching `eval` forms. Which one you call depends on
where the *calling* code runs, not on what you are calling:

| Your code runs on | Import | Dynamic |
| --- | --- | --- |
| An ordinary OS thread, `main`, or `spawn_blocking` | `total_blocking(node, …)` | `node.eval_blocking(…)` |
| An async task or a DREAM async process | `total(&node, …).await` | `node.eval(…).await` |
| A DREAM scheduler fiber | `total_fiber(fiber, …)` | `fiber.eval(…)` |

The example makes the same call all three ways and gets the same value each
time. The forms differ only in how they wait: the blocking form parks an OS
thread, the async form yields a future, and the fiber form parks just that
fiber rather than the scheduler thread it is running on.

Getting this wrong is caught rather than silently slow. Calling a `_blocking`
form from inside a DREAM scheduler or fiber panics instead of deadlocking the
VM, and calling it on a current-thread Tokio runtime panics too. From a
multi-thread Tokio task it works but stalls that task, so prefer the async form
there.

If your target is dynamic but reused, parse it once:

```rust
let target: Mfa = "'Elixir.CallingBeam.Orders':total/2".parse()?;
let from_eval: Total = node.eval_mfa_blocking(&target, &[1_000_i64, 150], CALL_TIMEOUT)?;
```

That text is Erlang atom syntax, which is why the Elixir module name needs the
quotes Erlang would need. When arguments do not share one Rust type, encode
them individually and use the `_terms` forms; the example shows
`Elixir.Enum.join/2` taking a list and a separator that way.

## Generate a call for the original process

When the target and its types are stable, declare `#[import(process)]`:

```rust
#[beam_module("order_rules")]
mod rules {
    #[import(process)]
    pub fn last_quote() -> Quote;
}

let quote = rules::last_quote(&mut context).await?;
```

The async wrapper accepts an exclusive Async or service initialization context.
A Thread body calls `last_quote_blocking(&mut context)`; a Fiber calls
`last_quote_fiber(fiber)`. BEAM code uses that process's PID, mailbox and
dictionary, and the return term decodes as `Quote`.
There is no timeout parameter or isolated helper. Dropping an in-flight Async
import future cancels the original process. Thread and Fiber wrappers are
synchronous; terminating their process remains terminal.
Arguments encode and their Rust owners retire before suspension, and before the
returned Async future is polled. Borrowed non-Send inputs therefore do not have
to survive a suspension.

The [embedded-rules example](../../examples/embedded-rules) uses this form for
its Async and Thread quote callers and borrowed service initialization.
Serialized callbacks prepare `function_prepare(context, arguments)` and pass
that owned call to `TypedCallReply::import` or `TypedAction::import`. Raw
callbacks use the corresponding `CallReply::import` and `Action::import` with
their owned state. Their continuation receives the decoded result after the
original process returns, while other callbacks stay queued. The example uses
this form for its Rust discount service. See the
[import reference](../reference/rust-sdk/imports.md) for the complete error and
cancellation contract.

## Understand what a call actually does

Eval and plain `#[import]` wrappers run the function in **a fresh BEAM process**
created for that call and thrown away afterwards. This explains their
isolation and failure behavior:

- **A raise does not reach you as a panic.** The helper process dies; your Rust
  code gets an `Err`. The Rust program keeps running.
- **A timeout can be enforced.** When the deadline passes, DREAM kills the
  helper. Nothing keeps running behind your back.
- **Dropping the future cancels the work.** An async call you stop awaiting
  takes its helper process with it.
- **State does not persist between calls.** The helper has its own mailbox and
  dies at the end. Use `Node::with_process` or process-owned calls when several
  operations should share a caller. Use a
  [service or supervised worker](supervision.md) when state should outlive
  that request.

## Handle the ways a call fails

Match the error rather than reading its text. The variants say what went wrong
at the boundary:

```rust
match orders::boom_blocking(node, "invalid order".to_owned(), CALL_TIMEOUT) {
    Err(ImportError::Raised(exception)) => {
        // exception.class is error, exit, or throw; reason and stacktrace
        // are preserved as BEAM values.
    }
    ...
}
```

The common variants:

| Variant | What happened |
| --- | --- |
| `Raised` | The BEAM function raised. Class, reason, and stacktrace survive as BEAM terms, not as a formatted string. |
| `Timeout` | Your deadline elapsed; the helper process was killed. |
| `Undef` / `InvalidModuleName` | The target does not exist, or the name cannot be a BEAM atom. |
| `Decode` | The call succeeded but the returned term is not the Rust type you asked for. |

`EvalError` (for `eval`) and `ImportError` (for declared imports) cover the
same ground with slightly different variants. Both keep the BEAM reason intact,
so you can decode a structured error term instead of parsing a message.

## Where to go next

- The [calling-beam example](../../examples/calling-beam/) shows isolated
  imports, eval, and a process-owned service request.
- [Embedded rules](../../examples/embedded-rules/) shows generated process
  imports, service initialization, and serialized service BEAM actions.
- [Calling BEAM functions from Rust](../reference/rust-sdk/imports.md) is the
  complete reference: process imports, every eval variant, and the exact
  cancellation contract for each.
- [Terms and the codec](../reference/rust-sdk/terms-and-codec.md) for mapping
  richer values across the boundary.
- [Call Rust from BEAM code](calling-rust-from-beam.md) for the other
  direction.
