# First-class Rust/BEAM interoperability

Status: proposed design. This page describes future capability, not available
API. It informs the functionality side of
[runtime delivery](runtime-architecture-ceiling-removal.md); it neither
reorders OTP parity work nor adds a performance campaign. Documentation effect:
future design only. Implementation must update the affected public guides,
checked mixed-language examples, SDK reference, and rustdoc with each usable
slice. Current-code examples below are labeled; every proposed API remains a
design sketch without a compile or lifecycle proof.

## Make existing workflows compose

DREAM already supports same-pid BEAM application from Rust process homes,
typed services, linked native functions, and Rust-owned embedding. The next
ergonomic improvement should let the result of one operation pass naturally
to the next: decode an envelope while retaining its unknown body, call BEAM
without manufacturing raw terms, update service state across suspended work,
and expose native functions as discoverable application modules. Captured Rust
funs are a concrete new consumer of the same boundaries.

Keep execution intent visible: `apply` enters BEAM as the original process,
`eval` uses an isolated caller, and `call` sends a service request. Async,
Thread, and Fiber legitimately wait differently; a shared declaration need
not erase those differences. Contexts remain exclusive, mail remains under its
original owner, and a returned Rust value grants no ambient heap authority.

| Priority | Useful result | Smallest coherent change | Larger change justified only by a consumer |
| --- | --- | --- | --- |
| First | Typed dynamic calls and protocol envelopes retain values, native handles, and actionable failures | Typed argument cohorts and decode-result helpers; complete nested owned-role decoding | A source-aware typed decoder replacing the source-free-only assumption |
| Next | Service logic can express sequential work under its original pid and state | Keep existing actions and deferred replies; add a lending serialized async adapter where it removes real nesting | Complete the same service-request contract across homes using existing monitored request owners |
| Alongside captured funs | Ordinary Rust functions are easy to expose and discover from BEAM | Optional typed `#[bif]` adapter and an opt-in real module companion | Native callable/provider integration with the existing generation owner |
| Consumer-driven | Embedding, selection, and child completion need less lifecycle glue | Checked retained-operation idioms, explicit birth monitor receipt, optional body-and-stop helper | Broader build-plan extraction only when CLI and Rust embedding share a real producer |

These priorities order this design's dependencies, not the active project's
shipping queue. They do not require implementing every optional adapter.

### Typed calls, owned values, and useful failures

Current [`Node::eval<T, A>`](../../crates/dreamvm-host-runtime/src/node.rs)
takes a homogeneous `&[A]`. Heterogeneous dynamic arguments instead use selected
sources and return an `OwnedTerm`. The checked
[calling-BEAM example](../../examples/calling-beam/src/main.rs) implements a
decode loop for `Enum.join/2`; the
[embedded-rules example](../../examples/embedded-rules/src/main.rs) repeats a
generic decoder. The public `OwnedDecodeSession::drive` already supplies that
loop, so the immediate current-code form is smaller:

```rust
let source = node.eval_selected_sources_blocking(
    "Elixir.Enum", "join",
    vec![
        SelectedEncodeSource::from_owned(vec![1_i64, 2, 3]),
        SelectedEncodeSource::from_owned("-"),
    ],
    timeout,
)?;
let (source, joined) = OwnedDecodeSession::<String>::drive(source, 256)
    .map_err(|(_, why)| std::io::Error::other(format!("{why:?}")))?;
drop(source);
assert_eq!(joined, "1-2-3");
```

Proposed typed cohort adapters should make the ordinary operation direct:

```rust
let joined: String = node.eval_args(
    "Elixir.Enum", "join", (vec![1_i64, 2, 3], "-"), timeout,
).await?;

let target: Mfa = "order_rules:quote/2".parse()?;
let quote: Quote = process
    .apply_typed_caught(&target, (120_u64, 20_u64)).await?;
```

The outer tuple is the argument cohort, not one BEAM tuple. A single tuple
argument is `((a, b),)` and a single list argument is `(values,)`. Validate
target arity before dispatch and retain each original argument once. Existing
slices and owned-term methods remain useful escape hatches. Off-thread calls
can move transferable sources; caller-owned process adapters can seal borrowed
or non-`Send` input on that executor before suspension. Do not impose the
off-thread source bound on every call mode.

Fixed signatures already have typed imports. A minimal refinement can generate
explicit `pricing::apply::quote(&mut context, ...)` and
`pricing::eval::quote(&node, ..., timeout)` families from one declaration and
one target inventory, with blocking and Fiber forms where appropriate. Today
plain `#[import]` is isolated in every home; `#[import(process)]` is same-pid
and caught, with no import timeout. The
[generated source](../../crates/dreamvm-nif-derive/src/lib.rs) and
[runtime adapter](../../crates/dreamvm-nif/src/imports.rs) establish that
distinction. A clean-sheet typed callable descriptor could expose `.apply`,
`.eval`, and `.prepare`, but add that indirection only if checked examples
improve. The macro flag or an implicit current process must not quietly choose
caller identity. Preserve caught versus process-terminal application and
service-request semantics rather than flattening them into one call verb.

The more consequential gap is compositional decoding. This desired protocol
cannot currently be derived into a working decoder:

```rust
// Proposed composition; Session is an ordinary registered resource type.
#[derive(Encode, Decode)]
struct Job {
    id: u64,
    payload: OwnedTerm,
    session: Resource<Session>,
}

let target: Mfa = "jobs:next/0".parse()?;
let job: Job = process.apply_typed_caught(&target, ()).await?;
worker.send(job).await?; // Forward the payload and local handle together.
```

[`Decode::decode_owned_root`](../../crates/dreamvm-nif/src/selected.rs) has a
top-level resource hook, but `Resource<T>::begin_decode` rejects source-free
nodes. `OwnedTerm` implements `Encode`, not `Decode`. A derived envelope cannot
currently decode an opaque payload or nested resource merely because the
standalone handle works. Proposed `Fun<Args, R>` must also work as a field,
list member, or service argument; a top-level-only codec would repeat this gap.
The raw-service escape hatch converts through ETF and
[rejects resource-bearing requests](../../crates/dreamvm-host-runtime/tests/service_spec.rs),
so changing to raw callbacks is not an equivalent solution. Whole owned-term
foreign hooks remain useful when the application deliberately handles the
entire open protocol itself.

Prefer an admitted source-aware decode context in the existing codec owner.
Decode scalar structure while retaining the exact source and semantic paths
for requested opaque leaves. Select those leaves as real owned roles through
the Fragment/manifest authority, then project resources from their actual
retained allocation. The existing
[`OwnedTermRolePath` and `select_same_backing_roles`](../../crates/dreamvm-term/src/execution_word/owned_term_visit.rs)
provide a starting point with exact-source recovery on refusal. They reject
persistent-map cross-backing paths today; complete that consumer before
claiming general nested protocols. Do not silently restrict the public codec
to small maps or copy through ETF.

A clean-sheet typed decoder would always receive a bounded source capability,
with scalar reads and explicit retained-leaf operations. The minimal design can
join source roles to current derived decoder state instead. Both keep portable
source-free documents for consumers that actually need host documents; neither
puts resource authority into such a document or revives an owning `Term`
backend. Output roles preserve aliases, VM provenance, and resource identity.
A small retained field may retain a larger backing, so document and test that
lifetime instead of promising either zero-copy or immediate whole-parent
reclamation. Bounded selective detachment remains an owning-layer choice.

Hide routine decoder driving behind typed APIs and an owned-result helper,
while keeping the resumable session available. `drive` slices internal work but
does not yield its host thread; async and scheduler consumers still need their
appropriate cooperative driver. Preserve typed storage/projection failures and
the exact original result on mismatch. A caller should be able to inspect or
decode the returned value differently without repeating an effectful BEAM
operation. Current
[`imports::decode_owned`](../../crates/dreamvm-nif/src/imports.rs) drops the
source on failure and maps non-typed result-decode failures to
`EncodingUnavailable`; a refined boundary must distinguish result conversion
from argument preparation and runtime admission.

Use one shared structured BEAM-exception payload where possible, with distinct
operational errors for eval, apply, import, and service calls. Include target,
argument/result phase, and a bounded field/index path when relevant. Actual
[`ConvError`](../../crates/dreamvm-nif/src/selected.rs) currently contains only
private expected/observed strings; richer path/kind claims in public references
are documentation drift, not existing functionality. Correct the references
while adding the real contract. Keep class, reason, stacktrace, and retained
result accessible; display text should give a useful bounded summary rather
than force applications to parse it. Never retry user code automatically to
improve an error report.

### Sequential service work without losing the service

The current typed service is already concise for synchronous state updates.
For suspended serialized work,
[embedded-rules](../../examples/embedded-rules/src/main.rs) prepares a process
import and returns `TypedCallReply::import`, whose continuation receives state,
the decoded result, and a fresh context. Further calls nest more continuations.
Async initialization already borrows `ServiceInitContext`, whereas ordinary
callbacks return actions. These are real capabilities worth preserving.

A proposed optional serialized async adapter could bind a handler through the
same typed router and callback action owner. This example deliberately turns a
failed import into an application reply; stopping is a different explicit
handler outcome:

```rust
// Proposed binding; QuoteRequest declares QuoteReply as its Request::Reply.
#[derive(Encode, Decode)]
enum QuoteReply {
    Ok(Quote),
    Unavailable,
}

impl AsyncHandleCall<QuoteRequest> for Quotes {
    async fn handle_call(
        &mut self,
        request: QuoteRequest,
        cx: &mut SerializedServiceContext<'_>,
    ) -> TypedCallReply<QuoteReply, Self> {
        let reply = match rules::apply::quote(cx, request.sku, request.quantity).await {
            Ok(quote) => {
                self.last_quote = Some(quote.clone());
                QuoteReply::Ok(quote)
            }
            Err(error) => {
                report_import_failure(&error);
                QuoteReply::Unavailable
            }
        };
        TypedCallReply::Reply(reply)
    }
}

let service = node.spawn_service(
    ServiceSpec::typed_serialized_async(|| Quotes { last_quote: None })
).await?;
```

This is a new lending callback context, not today's borrowed `ServiceContext`
escaping into a `'static` future. The driver owns the exclusive state borrow,
reply capability, pending effects, and terminal. Other callbacks wait until
this handler settles, just as with an action continuation. The adapter must
select `AsyncHandleCall` dispatch without overlapping the synchronous
`HandleCall` implementation; common protocol declarations can stay shared while
handler bounds move to the selected adapter. Constructor and trait spelling
need a compile proof. This constructor is distinct from today's `typed_async`,
which selects an async initializer. A handler can explicitly return a stop
outcome instead of the reply above; expected application errors remain protocol
values. Preserve raw consuming-state actions and existing synchronous traits
when they fit better.

[`TypedCallReply::defer`](../../crates/dreamvm-host-runtime/src/typed_gen_server.rs)
has a different useful meaning: the service keeps handling messages while an
owned `Send + 'static` reply future runs. It cannot borrow mutable service
state or the exclusive process context. Do not turn a sequential async handler
into `defer` behind the reader's back. Share the original invocation/effect
owners with native closure reentry where their contracts match, without a
universal callback scheduler or new mailbox.

Service requests also need a clearer cross-home contract. Current
[`AsyncCtx::call` and `ThreadCtx::call`](../../crates/dreamvm-host-runtime/src/process_tier.rs)
apply `gen_server:call/3`, require BEAM execution, and expose timeout/server
failures as caught exceptions under `CallError::Apply`. The existing native-only
[tests](../../crates/dreamvm-host-runtime/tests/process_owned_call_native_only.rs)
intentionally qualify `Unavailable`. In contrast,
[`Fiber::call`](../../crates/dreamvm-fiber/src/handle.rs) and `Node::call` use
monitored request owners and work without BEAM. This is an implementation
choice, not a limit of same-pid native messaging.

Prefer a coherent typed request contract for direct pid/local-name destinations
through the existing monitored request/alias owner in each home, preserving
ordinary `Timeout` and exact `ServerDown` outcomes. Keep `global`/`via`
resolution under the original process and preserve their registry semantics.
Retain an explicit ordinary OTP `gen_server:call` import when that exact
exception/timeout behavior is required. A cutover needs complete request,
monitor, reply, cancellation, and resource ownership; adding another helper pid
or unread queue would defeat the reason to use a process context.

The proposed direct request rejects the resolved caller's own pid with a typed
`CallingSelf` outcome before delivery, leaving its context usable. While waiting
only for the monitored reply, timeout or future drop deactivates the reply alias
and monitor; it does not kill the caller or cancel accepted server work. A
serialized service continues its state update and effects after a client
timeout unless the service itself stops. BEAM `global`/`via` resolution is a
different phase: dropping an active arbitrary registry application retains the
existing process-terminal apply policy. Context and Fiber reply timeouts start
after resolution; Node's external call has an overall deadline. Preserve and
document these phase distinctions rather than promising one timeout window or
cancellation policy for all destinations. These are deliberate changes to the
apply-backed request path, not claims about the current implementation.
The [current process-call tests](../../crates/dreamvm-host-runtime/tests/process_owned_call.rs)
already prove self-call context survival and late-reply suppression; retain
those outcomes when changing their error mapping.

### Native functions and real module presence

The current
[`service_fee` BIF](../../examples/embedded-rules/src/main.rs) manually projects
a nonnegative integer, handles nested failures, and builds a return for
`u64 -> u64`. Canonical
[`#[bif]`](../../crates/dreamvm-bif-macro/src/lib.rs) accepts lexical signatures
only. An optional typed mode can infer argument arity and apply the existing
codec and destination transaction:

```rust
// Proposed mode of canonical #[bif], not a second registration system.
#[bif(module = "order_rules", typed)]
fn service_fee(net: u64) -> u64 {
    net / 10
}
```

Keep lexical `NativeCall` for purpose-specific projection and outcome control.
Typed async and explicit blocking/dirty adapters can consume owned arguments
through existing execution owners once their complete context/terminal joins
exist. DREAM-native dirty declarations are currently rejected outside generated
Rustler callbacks; that authoring restriction is not a semantic requirement to
use Rustler for every native blocking function. Rustler compatibility retains
its actual Env, normal/dirty, resource, and source-version contracts; do not
smuggle new same-pid async methods into that API.

Linked functions currently satisfy `function_exported`, but do not by
themselves create a module discoverable with `code:ensure_loaded` or
`module_info`. The scheduler's
[hidden native-entry catalog](../../crates/dreamvm-sched/src/beam.rs) serves
execution support, not complete public module discovery. An opt-in module
companion generated from one declared provider can supply real validated BEAM
bytes admitted by the code server, exports, and module metadata. Do not fake
loaded-module answers or synthesize replacements for every OTP module that
contains a BIF. The larger clean-sheet option is a native module provider
integrated with the same exact-generation admission; it needs real load,
on_load, upgrade, purge, and frame behavior before replacing the companion.
This module problem is related to, but distinct from, the private closure bridge.

### Embedding and lifecycle composition

Keep `Node::with_process` as the small external same-pid scope; it already
supports borrowed non-`Send` local state. Sharing it across calls must not turn
`Node::eval` into same-pid execution or make a retained Node own a process.
Compiler-facing glue also matters: public process
[examples](../../examples/process-homes/src/main.rs) and the external
[SDK consumer](../../tests/external-consumers/native-sdk/src/lib.rs) should not need to
raise rustc's recursion limit just to prove internal effect graphs `Send`.
Expose appropriate verified future bounds or one purposeful owned adapter at
the owning boundary, without blanket `unsafe Send` or banning borrowed modes.

Cancellation deserves a working idiom before a new abstraction. Current
[`AsyncCtx`](../../crates/dreamvm-host-runtime/src/process_tier.rs) drops a
received value if cancellation races after mailbox commit; use `recv_timeout`
for its owner-selected cutoff. Dropping dispatched apply terminates the
original process. To report a slow call while retaining it, existing Rust can
keep the same pinned future through selection:

```rust
let pending = rules::quote(&mut context, sku, quantity); // process import
tokio::pin!(pending);
tokio::select! {
    result = &mut pending => return result,
    _ = tokio::time::sleep(warning_after) => report_slow_call(),
}
pending.await
```

The context remains exclusively borrowed until the operation settles. A future
guard with `wait(&mut self)` can package this idiom if a real consumer needs
it; guard drop must keep the existing process-terminal policy. Abandoning an
arbitrary in-process BEAM call and continuing Rust requires a new unwind
contract. Alias-only abandonment of an independently addressed service request
is a narrower possible contract at its actual pending-reply boundary.

[`ProcessHandle::wait`](../../crates/dreamvm-host-runtime/src/node.rs) installs
a new monitor; it can see `noproc` after a fast child has retired. A proposed
`spawn_monitored` can return `(address, exit_receipt)` with monitor admission
before the body can run. Only that explicit receipt retains the exact exit;
dropping it unregisters the monitor without killing the child. Keep ordinary
address handles and later-monitor OTP semantics unchanged. Typed task results
are a separate consumer, not a reason for permanent process tombstones.

Rust-owned examples call `stop` after fallible work; an early `?` instead takes
[`Vm::drop`'s immediate teardown](../../crates/dreamvm-host-runtime/src/embed.rs).
An optional `Vm::run(config, body)` can always start bounded graceful stop after
body success or a returned error and expose both body and shutdown outcomes.
Cancellation before stop is polled still needs an explicit immediate-teardown
contract; this is not async Drop. Borrowed runtimes remain owned by the host.

For application assembly, keep `dreamvm build` as the manifest-driven path and
[`dreamvm-build`](../crates/dreamvm-build.md) as the packer for already-compiled
applications. The hand-written
[embedded-rules build script](../../examples/embedded-rules/build.rs) shows
where an explicit direct-erlc helper could help. Extract a broader shared
producer only when both CLI and Cargo consumers use it; do not add a second
dependency solver, toolchain discovery policy, or runtime compiler requirement.

## Shared implementation slices and migration

Typed heterogeneous calls on already-supported scalar, list, and map values
can ship first: migrate the checked `Enum.join/2` call and remove manual decode
loops using the existing codec driver. Qualify outer-cohort arity and single
tuple/list arguments, caught/uncaught behavior, retained results on decode
failure, and cooperative versus synchronous driving. This small adapter does
not depend on the larger nested-role change.

For compositional values, make one `Job` protocol round trip through a real
typed service and a dynamic BEAM function, retaining its opaque body and nested
resource. Extend
the exact-source role selector and derives together. Cover tuples, lists,
small and large maps, persistent-map backing edges, legal key positions,
duplicate aliases, and nested funs once those exist. Prove capacity refusal
returns original owners, retries do not duplicate roles, foreign-VM inputs are
qualified, and keeping one field has a defined backing/resource lifetime.
Include wrong resource types and drop behavior after the envelope retires.
Source-free documents remain their own explicit conversion; they are not the
mandatory intermediate for an owned opaque leaf.

Extend those same typed eval/apply and result helpers to the newly composable
values; the nested-value consumer must not open a second codec route. Preserve
non-`Send` borrowed inputs where already supported and typed decode failure
retaining the exact effect result without replay. Improve structured error
phase/path information in these consumers rather than inventing a new error
hierarchy for every API. Rust diagnostics can become richer without changing
OTP or Rustler exception reason shapes.

Qualify one serialized service handler across BEAM and service-request waits,
alongside a responsive deferred reply control. Prove original pid, state,
mailbox order, init readiness, cancellation, caller timeout, and VM shutdown.
For direct service-request convergence, compare native-only and BEAM Async,
Thread, and Fiber homes through the same monitored transaction and independent
OTP protocol controls. Include self-call refusal, registry versus reply timeout
phases, no late reply mail, caller exit, reply-wait abandonment, and accepted
server work continuing after requester timeout. Preserve explicit raw OTP-call behavior. A new async
adapter must demonstrate less application glue than the existing action form;
do not replace working synchronous handlers or consuming-state APIs merely to
make every signature look alike.

Typed native authoring should prove one small synchronous function, one
owned blocking/dirty consumer, and the callback reentry consumer described
below. Decode before invoking user code and retain the exact outcome through
post-body installation retries; never rerun the body or fall back to BEAM after
an encoding refusal. A module companion must pass actual OTP discovery,
reflection, badarg/badarity/undef, and generation/load-refusal cases, preserving
real wrapper frames rather than blanket synthetic-frame suppression. Use one
provider declaration and canonical BIF registration.

Select lifecycle additions by a checked consumer: default compiler recursion
budget in an external crate, a fast monitored child, a retained call surviving a
warning timer, or returned body error followed by graceful VM stop. No new
public type is needed when a clear example solves the problem. Every accepted
slice updates the matching imports, terms/codec, process-home, native-function,
or embedding public learning path and rustdoc. Break and simplify pre-1.0 APIs
where justified, migrate their real consumers in the same cut, and delete
retired adapters instead of retaining parallel execution or value authorities.

## Captured Rust funs: developer experience

Rust should be able to create a captured closure, pass it to an ordinary BEAM
higher-order function, and let BEAM retain it for later calls. Application
authors should not write a resource type, trampoline module, callback registry,
or message protocol to add an offset to every element of a list.

A BEAM fun is a value with an arity, an identity, and callable code. A Rust
closure adds typed captured state. It can therefore be exposed as a fun without
making its Rust environment inspectable or portable. Being represented by an
ordinary BEAM wrapper does not make the resulting value second-class.

All Rust APIs below are proposals, including the typed `apply` convenience.
They show desired composition, not compiling examples of today's SDK:

```rust
let offset = 7_i64;
let add = node.fun(move |x: i64| x + offset)?;

let result = node.with_process(async |process| {
    process.apply::<Vec<i64>>("lists", "map", (&add, vec![1_i64, 2, 3])).await
}).await??;
assert_eq!(result, vec![8, 9, 10]);
```

`node.fun` infers the callable arity from the Rust arguments and produces a
`Fun<(i64,), i64>`. That handle implements the ordinary selected codec traits
and can be cloned, sent locally, and kept in BEAM state. Existing typed process
imports should accept the same handle; the convenience method is not a second
application mechanism. Service requests retain the SDK's separate `call`
vocabulary. Incoming BEAM funs can also be decoded as `Fun<Args, Result>`:
arity can be checked immediately, but argument and result types remain checked
at invocation because BEAM funs have no Rust type signature.

For a BEAM-first caller, retained callbacks should look ordinary:

```erlang
%% pricing.erl, loaded into DREAM
install(Adjust) when is_function(Adjust, 1) ->
    persistent_term:put({?MODULE, adjust}, Adjust),
    true.

quote(Price) ->
    Adjust = persistent_term:get({?MODULE, adjust}),
    Adjust(Price).

clear() -> persistent_term:erase({?MODULE, adjust}).
```

```rust
let adjust = node.fun(move |price: i64| price - 5)?;
node.with_process(async |p| {
    p.apply::<bool>("pricing", "install", (&adjust,)).await
}).await??;
// The installing caller can finish. A later caller still uses this closure.
let quote = node.with_process(async |p| {
    p.apply::<i64>("pricing", "quote", (100_i64,)).await
}).await??;
assert_eq!(quote, 95);
```

A linked Rust factory should also be able to return these funs directly to
BEAM. Construction must be available through the canonical lexical `#[bif]`
call owner. An optional typed adapter can reduce the decoding and return glue:

```rust
// Proposed typed mode; it emits the existing BIF inventory registration.
#[bif(module = "rust_pricing", typed)]
fn adjuster(cx: &mut FunctionContext, delta: i64)
    -> CallbackResult<Fun<(i64,), i64>>
{
    cx.fun(move |price: i64| price + delta)
}
```

```erlang
Adjust = rust_pricing:adjuster(5),
[15, 25] = lists:map(Adjust, [10, 20]).
```

The context supplies the current VM's construction authority. The adapter does
not need a global `Node`, another native registration table, or a separate C
NIF ABI. A typed factory is useful independently of test doubles.

Async callbacks should support host I/O and repeated BEAM reentry naturally:

```rust
let lookup = node.fun_async(async move |cx, key: String| {
    let normalized: String = cx.apply("policy", "normalize", (&key,)).await?;
    let record = cache.get(&normalized).await
        .map_err(|err| CallbackError::host("cache_lookup", err.to_string()))?;
    cx.apply::<bool>("policy", "authorize", (record,)).await
})?;
```

When BEAM calls `Lookup(Key)`, all BEAM reentry uses that invoking process's
pid, dictionary, group leader, and mailbox. Each invocation gets an exclusive
context. Rust may borrow its owned arguments or captures inside the future;
the lexical process-heap argument views cannot enter it. This is a useful
target beyond today's one-child continuation API. A Rust compile proof must
establish the higher-ranked async closure bounds and future ownership before
these exact signatures become public. The context's `apply` returns a caught
BEAM exception as `CallbackError`; `?` re-raises its original class, reason,
and stack when this Rust callback completes. Rust can match and recover from
it instead. A process-terminal kill still closes the original caller and
suppresses completion. The host-side typed `apply` convenience must keep the
SDK's explicit caught versus uncaught choice, rather than silently changing
today's `AsyncCtx::apply` contract.

## What exists and what is missing

Current source, rather than the testing design's status notes, establishes the
starting point:

| Current owner | Available behavior | Missing behavior |
| --- | --- | --- |
| [ProcessBifContext](../../crates/dreamvm-process/src/process_bif.rs) | One owned MFA or fun application, caught result, and one `Send + 'static` completion after restoring the original caller | Minting captured funs; a general repeated-await callback context |
| [AsyncCtx and ThreadCtx](../../crates/dreamvm-host-runtime/src/process_tier.rs) | Same-pid application from native process homes with exclusive context and process-terminal cancellation | A general async invocation frame entered from an arbitrary BEAM fun call |
| [Node::with_process](../../crates/dreamvm-host-runtime/src/node.rs) | An external caller body and results may borrow local non-`Send` state | Exporting a borrowed callback for other BEAM callers |
| [NativeCallbackHandle](../../crates/dreamvm-node-substrate/src/native_callback.rs) | Separate VM evaluation and ETF-based callbacks | Same-pid reentry; its result-discard cancellation is a different contract |
| [Fun metadata and builders](../../crates/dreamvm-term/src/execution_word/region_set/storage.rs) | Local and external funs, captured BEAM values, equality, ownership, and invocation admission | A native closure constructor |
| [stub_server](../../crates/dreamvm-test/src/stub.rs) | A real registered typed gen_server with a `FnMut` handler | A fun callable by `lists:map/2` or arbitrary BEAM code |

[`dreamvm_test.rs`](../../crates/dreamvm-bif-erlang/src/dreamvm_test.rs) ends
at a Rust-double placeholder. Capability advertisement mentioning `rust/2`
and optimistic testing-design prose do not establish an implemented double
registry. Correct those claims when touching that surface; do not design on
the assumption that this registry already exists.

The existing [process contract](../design/process/rust-beam-process-convergence.md),
[resource scope](../crates/dreamvm-resources.md),
[codec scope](../crates/dreamvm-nif.md), and
[callable-generation owner](../crates/dreamvm-code-server.md#callable-authority)
remain the implementation boundaries. No change to pure-BEAM fun behavior is
needed to add this capability.

## Callable contracts independent of representation

Prefer separate constructors over a builder with interacting flags:

| Proposed mode | Useful captures and execution | Contract |
| --- | --- | --- |
| `fun` | `Fn`, owned `Send + Sync + 'static` captures; bounded synchronous body | Calls may run concurrently and recursively; each call owns its arguments |
| `fun_async` | Shared owned closure, one future per call, transferable future for an unpinned executor | Concurrent and recursive calls get separate frames; context operations are serialized within each invoking pid |
| `fun_mut` | `FnMut + Send + 'static`, including state that is not `Sync` | Exclusive state custody; concurrent callers park in an admitted bounded queue; recursive entry through the same callback ancestry raises `callback_busy` |
| `fun_once` | `FnOnce + Send + 'static`, unique consumable captures | One successful start consumes the body; later invocations raise `callback_consumed` |
| scoped executor callback | Borrowed or non-`Send` captures, executed on their owning executor | Escaped funs are revocable; the executor scope owns every borrowed invocation until cancellation or completion |

`fun_mut` takes the body out of its short custody lock before user code runs.
It returns state before serving the next waiter. It must never hold a standard
mutex across BEAM reentry or an await. An async mutable variant needs the same
owned busy frame and ancestry rejection; add it for a concrete consumer rather
than claiming an ordinary `Mutex<F>` supplies it. Cross-process wait cycles
remain possible, as with synchronous service calls; ancestry detection is not
a distributed deadlock detector.

`fun_once` is explicitly an additive one-shot callable, not ordinary Erlang
fun semantics. Wrong arity and failed argument decoding do not consume it.
Once admitted to start, panic, cancellation, or error consumes it; replaying
the body would duplicate effects. Clones of the fun share the same claim.

`fun` encodes its typed Rust result as an ordinary value. Fallible constructors
and `fun_async` explicitly accept `CallbackResult<T>` (a result with
`CallbackError`), separating callback exceptions from an application-level
result value. Host library errors require a conversion such as `host` above;
that proposed helper raises `error:{rust_callback, Operation, MessageBinary}`
with a fixed operation atom. There is no blanket conversion from every Rust
error into a BEAM exception. An owned caught BEAM exception retains its
original class, reason, and stack. Conversion failures raise `badarg` with
original arguments. Wrong arity and non-fun application use ordinary `badarity` and
`badfun`. Resource admission and queue exhaustion have a defined `system_limit`
terminal before executing user code. An unwind is caught at the native
boundary; mutable state is poisoned or closed and is never resumed partially
mutated. Aborts and arbitrary native side effects retain the existing
[native trust model](../stewardship/trust-model.md#native-rust-boundary).

Normal callbacks remain bounded cooperative work on a scheduler. Arbitrary
Rust instructions do not acquire preemption or a truthful BEAM reduction count
merely by becoming a fun. Long CPU work and blocking I/O use explicit dirty
CPU/I/O or bounded worker execution; ordinary async uses suspension. The
existing [`TrapFuture`](../../crates/dreamvm-error/src/lib.rs) is owned and
`Send + 'static`; it does not grant process context or same-pid reentry.
`block_on` inside a normal callback is not an async implementation.

Transferable captures do not make an active invocation freely migratable.
Existing home, RunLease, fiber pinning, and finalizer rules still determine
where its frame can run or retire.

An executor-bound or thread-affine callback can keep the original pid while
parking its BEAM caller and dispatching owned work to the declared executor.
That is a real execution-mode extension with admission, wake, shutdown, and
finalizer obligations. It need not impose `Send + Sync` on the captured body.
An actor proxy is a separate useful option: it calls a named Rust process that
owns mutable or thread-affine state. Its body observes the service pid, and its
call timeout and failure contract come from that service. Neither option may
silently substitute a helper process for a promised same-pid callback.

## Context, roots, and lifetime

Each invocation must have one owner joining the selected callback, original
BEAM caller, typed input owners, pending child, future or completion, and return
installation. The same pid may have nested BEAM and Rust frames; distinct pids
may invoke the same shared closure simultaneously. A context is an exclusive
borrow of one invocation, not a retained `ProcessBifContext` or a clonable
process authority.

Today's owned one-child BIF operation is sufficient for a continuation-shaped
callback. Repeated async reentry requires a new invocation attachment that can
poll to a selected effect, park under the existing caller ancestry inventory,
restore the original process, and poll again. It reuses resident execution,
mailbox, code admission, and terminal owners. A generic trap does not supply
this attachment, and changing the process home for each callback would create
another authority instead of extending the current one.

Before any heap loan ends, retained BEAM inputs become admitted `OwnedTerm`
roles or independent Rust values through existing bounded decoding. Parked
roots include the target fun, its term captures, arguments, child results, and
executing code generations. Arbitrary Rust captures are retained by their
native holder. A captured `OwnedTerm` already owns an immutable Fragment and
its manifests; retaining it needs neither ETF conversion nor a visitor over
arbitrary Rust fields. No raw execution word, borrowed argument, or source heap
pointer is hidden in that holder. Returning a recipe or running a destructor happens
outside resident and code-server locks and under panic containment.

Caller exit, abandoned enclosing application, or VM close selects the existing
process terminal, suppresses later continuations, and retires each invocation
once. A canceled native async body can stop only at cooperative poll points.
Already started dirty or blocking work may finish after caller death; it keeps
its invocation lease until completion, suppresses result publication, and does
not pretend external effects were rolled back. Closing a callback fences new
starts; accepted calls use their original lease until canceled or finished.

Ordinary fun lifetime follows its last retained value, including mailboxes,
ETS, persistent_term, detached terms, and active invocations. Creator death
does not revoke it by default. Offer explicit close/revocation through a
control handle when applications need that behavior. Close fences admission
and releases idle custody. Admission and close share one custody claim: a call
either acquires its accepted lease before close or observes `callback_closed`.
Accepted invocation leases retain their captures
until completion or cancellation retirement, including dirty work that outlives
its caller. After those leases retire, only a small callable tombstone remains
and raises `callback_closed`. Close is not a wait-for-quiescence guarantee.

Opaque captures make a mixed Rust/BEAM cycle possible:
`callback -> captured OwnedTerm -> callback`. An invocation capability retaining
a strong VM owner could also form a VM cycle; audit its actual fields rather
than assuming every `Node` capture creates one. Rust cannot discover
the fields of an arbitrary closure, and tracing BEAM's visible environment does
not discover these hidden edges. Preserve arbitrary owned captures, but state
the Arc-cycle contract: final-reference destruction alone cannot collect such
cycles. Provide explicit close, weak callback/VM capabilities, and VM teardown
revocation through the existing resource owner where applicable. A private
weak cleanup inventory may fence live callbacks at VM close; it must neither
keep them alive nor become a second callable or process registry. Strong
external lifecycle owners must close VM cycles explicitly. Structured BEAM
captures can later make edges visible to the collector; that does not make
arbitrary Rust graphs traceable.

Borrowed callbacks are possible with a stricter, explicit scope:

```rust
node.with_callback_scope(async |scope| {
    let borrowed = scope.fun(|x: i64| local_policy.adjust(x))?;
    // Other BEAM processes may call this fun while this executor scope lives.
    run_with_policy(&borrowed).await
}).await?;
```

A Rust lifetime on the handle cannot stop BEAM copying it into ETS or a
mailbox. Such copies remain legal terms; calls after scope exit raise
`callback_closed`. Only a source-free token and owned call requests cross to
the scheduler. The borrowed closure and all its futures stay inside the
scope's executor-owned future, with no detached borrowing task. Scope return,
drop, or unwind first closes admission, then synchronously retires every
borrowed invocation before releasing captured borrows. The scope polls its
body, admitted requests, and callback futures together on that executor,
including while the body awaits BEAM and during nested same-pid reentry.
Awaiting the body and servicing callbacks afterward would deadlock the example.

Revocation gives a still-live BEAM caller `error:callback_closed`, rather than
implicitly killing that process. If an owned BEAM child was already selected,
the invocation owner may continue it and discard its result or exception before
raising `callback_closed` at the restored callback frame. Only owned BEAM roots
and source-free terminal state remain there; no borrowed future, Rust resume
closure, or lexical context outlives scope retirement. A child that never
returns may keep its caller parked, but cannot keep borrowing the closed scope.
Process kill and VM closure still win. This requires a new invocation-driver
disposition: dropping today's `AsyncCtx::apply` future selects process kill and
does not implement callback revocation.

If an invoking pid dies while the scope executor is stalled, the process owner
fences completion immediately, but the borrowed future retires only when its
executor drives cancellation or drops the scope. The scope owns its borrows
until then; no hard cancellation deadline is claimed. An async `Drop` that
returns while another thread still uses the borrow is not a solution.
Off-thread work still borrowing the scope is excluded from this mode. This
executor protocol is additional work, not supplied automatically by
`Node::with_process`; require a safe Rust ownership proof before exposing it.

## Minimal architecture on current production owners

Use a private family of real BEAM wrappers, one per supported arity. Each
wrapper captures one identity-bearing native holder and tail-calls a linked
process-aware callback entry with that holder and its evaluated arguments. The typed factory
chooses the wrapper; callers never pass a duplicate arity or author glue.
No module, atom, or export is minted per closure. A dynamic raw constructor can
take an explicit arity and owned argument cohort; that is the exception.
One captured holder limits an ordinary validated wrapper to callable arity
254: OTP's function header admits at most 255 arguments, and `make_fun3`
subtracts free variables from that total to obtain callable arity. Reject a
larger constructor request with a typed `UnsupportedArity`. A packed bridge
cohort can avoid a bridge signature limit but cannot remove the wrapper's own
lambda limit. Existing BEAM funs keep their full supported range; a direct
native route for the remaining edge needs a complete consumer before adoption.
This is a limit of this representation, not of Rust closures in general.

The support module is admitted by the existing code server from committed,
validated bytes. Minimal embedded runtimes need this small module, not a
runtime Erlang compiler or the entire OTP installation. The current
[native apply support](../../crates/dreamvm-sched/src/controllers/fixtures.rs) provides precedent
for embedded executable support; choose the precise wrapper construction path
after tracing its validated catalog. Do not manufacture fun-table indices or
cache a raw `Arc` as callable authority.

The bridge validates VM, holder type, open state, and arity, acquires an owned
invocation capability, ends its lexical term/resource borrow, and dispatches
user code. `Resource::with_value` currently holds its mutex through the user
visitor, so calling a closure inside that visitor would be incorrect even for
a recursive shared `Fn`. Clone or claim the invocation before running it.

There are two existing resource routes worth distinguishing:

| Carrier | Fit and cost |
| --- | --- |
| [ResourceRef](../../crates/dreamvm-term/src/resource.rs) | Public DREAM-native carrier, allocation-identity equality and close machinery; the ETF visitor rejects it, including local encoding. Smallest constructor spike, narrower transport behavior |
| [NativeResourceAllocationLease and MagicPayload](../../crates/dreamvm-resources/src/native_resource.rs) | Existing immutable allocation and canonical reference identity, exact type/module lease, and weak same-VM reference recovery; currently wired for Rustler compatibility. A narrow DREAM callback consumer needs its own registration and close custody through these owners |

Prefer the latter owner model for the intended product, with explicit callback
state custody for mutable, once, and close. This needs a small safe Rust
resource-registration generalization for the private linked callback provider;
do not fake `load_nif`, expose the Rustler ABI, or invent another allocation
registry. A legacy-resource spike is useful only if it answers a construction
question cheaply; its ETF rejection should not become the public definition of
Rust funs.

The resulting value is an ordinary local fun. `is_function/1,2`, `apply`,
ordering, hashing, and equality use existing fun and environment semantics.
Clones retain one identity; independent constructions differ even with equal
captured integers because their holder references differ. `fun_info` reports
the actual private wrapper module, local type, callable arity, and opaque
environment holder. Rust labels can be separate diagnostics; do not forge a
user module, expose opaque Rust fields as an invented environment, or introduce
a third `fun_info(type)` into pure-BEAM behavior.
The reported local-fun pid and ETF creator follow pinned OTP's init-process
projection through DREAM's existing VM identity anchor. `node.fun` therefore
needs VM construction authority, not a fabricated constructor pid or helper
process for reflection.

Wrapper generation admission and purge remain real. Dormant funs do not
automatically retain executable code. Executing calls retain the selected
generation through the existing callable lease. Treat the private support
module as a VM runtime component with an explicit ordinary loading policy,
or support its upgrades and purge through the code-server contract. Do not
promise survival across arbitrary wrapper purge. Linked Rust implementation
lifetime is presently the executable's lifetime; a retained wrapper generation
does not load, replace, or keep an arbitrary dynamic Rust library alive.

This route can deliver excellent syntax and ordinary BEAM semantics. Its costs
are wrapper construction/frames, argument adaptation, and resource dispatch;
async invocation still requires the attachment described above. These are
attributable implementation costs, not proof that the design must be replaced.

## Clean-sheet architecture and the gap

If designing afresh, make a callable entry independent of its execution engine:
local bytecode, a named current export, or a native body. Give every call one
invocation frame containing explicit argument/result roots, code or native
implementation leases, suspension, and its exclusive process capability.
Typed `Fun` handles and typed imports then refer to the same callable value.

A native entry can live behind the existing fun category and ordinary local
metadata, with an explicit stable module/entry identity and environment. It
does not need a new raw term tag or a new unsafe exception. Represent structured
BEAM captures as visible environment roots; retain arbitrary Rust state as a
native resource. A directly dispatched native entry can remove the BEAM wrapper
and repeated adaptations while retaining these semantic choices.

Build shared, exclusive, one-shot, and scoped invocation as distinct custody
adapters over that frame. Model process effects as owned operations or
exclusive async methods, rather than exposing a heap and expecting user code
to arrange roots. Blocking and executor-bound bodies hand off the frame through
an explicit execution class. The callback frame, not a helper process or
callback-specific scheduler, remains the process continuation owner.

This would make typed arguments, async reentry, visible term captures, and
native execution composable from the start. It does not solve opaque capture
serialization, hidden Arc cycles, arbitrary native preemption, or remote
same-pid execution. It also requires coordinated changes to local fun
descriptor admission, reflection, equality/hash visitors, code purge, ETF,
interpreter call sites, native callouts, and root inventory. A new descriptor
without those consumers would be an inactive precursor, not a completed slice.

| Concern | Existing-owner bridge | Clean-sheet direct callable | Recommendation |
| --- | --- | --- | --- |
| Ordinary map/filter and retained callbacks | Typed factory hides complete glue | Same developer syntax | Deliver without waiting for a new fun representation |
| Repeated async same-pid reentry | Extend current parked ancestry with one invocation attachment | Uniform resumable frame from the outset | Specify the shared frame contract now; add a complete async consumer |
| Typed captures | Rust closure holder; term owners explicit when retained | Structured environment plus opaque host holder | Preserve arbitrary owned Rust capture ergonomics; avoid claiming invisible tracing |
| Mutable/once/executor state | Explicit custody adapters | Same semantic adapters | These limits are not caused by wrappers |
| Reflection and code lifecycle | Existing wrapper metadata and code admission | New native callable identity/lifecycle joined to all visitors | Prefer ordinary metadata initially; retain room for private direct dispatch |
| Common-call cost | Wrapper, argument adaptation, resource lookup | Can remove intermediates and retain lexical fast paths | Measure a real callback consumer before changing the representation |
| Implementation risk | Mostly additive producer plus existing complete consumers | Cross-cutting callable/continuation redesign and deletion | Adopt the useful frame model incrementally, not a parallel runtime |

Keep the typed API independent of the private carrier, but do not maintain both
dispatch authorities after a cutover. A direct callable should replace the
bridge only when a complete consumer demonstrates a useful capability or
attributed cost that justifies its larger correctness surface.

## Local transfer, encoding, and distribution

These are different capabilities, not one portable-closure boolean:

| Operation or representation | Meaning and useful guarantee |
| --- | --- |
| Local BEAM send, ETS, persistent_term | Share retained holder identity within its VM; owned fun survives creator death |
| Generic ETF of a wrapper capturing ResourceRef | Rejected by today's resource visitor, including `LOCAL_EXT`; this is an implementation restriction |
| Wrapper capturing a native MagicRef | Ordinary fun/code identity plus reference bytes; existing weak recovery can reattach payload in the originating VM while a live owner survives |
| Serialized bytes after last native owner retires | Bytes are not a strong resource lease. Decoding cannot resurrect a destroyed closure; invocation must fail with a defined closed/unavailable result |
| Ordinary distribution to another VM | A reference identifies originating state; it does not transfer that state. A generic wrapper cannot become a live local native closure on the destination by decoding it |
| Explicit callback address | A process/address plus protocol invokes the original service remotely; code and captures stay there, with monitor, timeout, cancellation, and connection failure semantics |
| Explicit registered recipe | A deployed named factory and versioned serializable data construct a new closure on the destination; identity, state sharing, and external dependencies are explicit |

Choose local invocation as the default guarantee. If a MagicRef wrapper can be
encoded by existing ETF, document the resulting token behavior rather than
adding a broad serializer ban. On another node the holder is an ordinary
reference with no local payload; invoking the bridge must fail explicitly.
Whether wrapper code is present there is a separate deployment requirement.
No network call occurs merely because a local fun was sent remotely.

Useful opt-in transport can be richer. A recipe such as
`{pricing_adjuster, Version, Delta}` can reconstruct a pure captured policy on
another VM with that registered factory. A callback address can expose a
long-lived Rust service through ordinary BEAM protocols, including stock OTP
peers. Neither ships an arbitrary Rust stack, file handle, `Arc`, trait object,
borrow, or future. Recipes need shape/version validation and destination
admission before construction; addresses need an explicit remote-call contract.
Do not build a generic reconstruction framework before either has a consumer.

OTP authority is the pinned OTP 29.0.5 source:
[`fun_info_2`](https://github.com/erlang/otp/blob/OTP-29.0.5/erts/emulator/beam/erl_bif_info.c),
[`NEW_FUN_EXT`, `LOCAL_EXT`, and environment encoding](https://github.com/erlang/otp/blob/OTP-29.0.5/erts/emulator/beam/external.c),
and [fun equality/order](https://github.com/erlang/otp/blob/OTP-29.0.5/erts/emulator/beam/utils.c).
Those encodings carry code identity and term environments; they do not contain
an arbitrary native implementation. Wrapper arity follows
[`extract_header` and `make_fun3`](https://github.com/erlang/otp/blob/OTP-29.0.5/lib/compiler/src/beam_validator.erl)
and [`MAX_FUNC_ARGS`](https://github.com/erlang/otp/blob/OTP-29.0.5/lib/compiler/src/beam_types.hrl);
DREAM's [local-fun admission](../../crates/dreamvm-ir/src/lower/context.rs)
also derives callable arity by subtracting captures. DREAM's
[selected encoder](../../crates/dreamvm-etf/src/selected_encode.rs) and
[native-resource weak recovery](../../crates/dreamvm-resources/src/native_registration.rs)
establish the narrower current behavior above. Validate actual round trips
before advertising any new callback transport guarantee.

## Captured fun implementation slices and acceptance

1. **Mint and use a shared owned fun.** Build on the compositional codec above,
   then add typed construction and codec
   composition through one private wrapper/provider and the chosen existing
   resource owner. Prove an external Rust consumer using real `lists:map/2`,
   filter, arbitrary local send, and retained callback after creator death.
   Prove independent/clone equality, arity/reflection, wrong input errors,
   collection, exact VM qualification, module retirement, final-owner drop,
   explicit close, and panic containment. Add the callback guide, checked
   Rust-first/BEAM-first example, `Fun` rustdoc, and reference contracts.
2. **A callback with process context.** First exercise owned one-child BEAM
   reentry and completion from a minted closure, including nested closure
   calls. Then add the invocation attachment for the async example's repeated
   awaits, without changing the original pid or its home. Prove dictionary,
   group leader, unread ordering, roots across GC, generation/purge behavior,
   concurrent distinct-pid calls, caller death, future drop, and VM close.
   Document exception/cancellation and the difference from isolated callbacks.
3. **Explicit state custody.** Add mutable and one-shot constructors when
   demanded by examples or real consumers. Prove queue admission, exclusive
   execution, ancestry rejection, no lock held during user code, failed decode
   before one-shot claim, cancellation after claim, poisoning, and destructor
   retirement. Use the existing typed service as the reference alternative.
4. **Borrowed or executor-bound callbacks.** Add a scoped executor consumer
   only with a safe Rust lifetime/drop proof and an external compile test using
   borrowed non-`Send` state. Prove escaped terms, drop during pending calls,
   admission races, nested reentry, owner-thread finalization, and bounded
   pending requests. Include the example's body awaiting BEAM while BEAM calls
   back through the scope, and revocation during a selected owned child. Public
   docs must explain scope closure and eventual failure at the call site.
5. **Select one actual transport consumer.** Qualify MagicRef same-VM recovery
   and stale/foreign failures, or add one recipe/address use case. Cover real
   distribution and restart outcomes; do not infer remote execution from an
   ETF round trip. Publish only the transport contract actually implemented.

Each slice updates owning crate scopes and uses focused semantic/resource
checks while iterating. Pure-BEAM observations retain independent pinned-OTP
oracles and real committed fixtures. Native-only semantics need real runtime
consumers and precise assertions; C BEAM cannot run arbitrary linked Rust
closures as an oracle. Integrated runtime changes retain gate, workspace
nextest, and final serialized preflight requirements from the working loop.

Per-VM test overrides can consume this substrate later. A named Rust double is
a name-to-callable mapping with explicit VM/scope lifetime. MFA interception is
a distinct dispatch policy: it must define local/external calls, fun captures,
code generations, restoration, and calls already in flight. Reuse invocation
custody; do not turn all callbacks into a global test registry or use the
unimplemented `rust/2` design as the foundation. `stub_server` remains the
simple answer when the code already calls a gen_server protocol.

## Recommendation and decisions to discuss

Ship small typed call adapters and result recovery on the existing supported
codec while completing nested value composition for the service, native
function, and fun consumers that need it. Generic opaque/resource/fun claims
depend on that complete composition, not on a top-level success. Use real multi-step service
logic to decide the lending async adapter and direct request convergence; do
not redesign every process home to make a shared signature possible. Native
typed authoring and real module presence can share the fun invocation work.
Keep lifecycle and assembly helpers conditional on the concrete examples above.

Deliver the typed owned shared fun on an ordinary BEAM wrapper, preferably
using the existing canonical native-allocation/MagicRef owner with a narrow
callback consumer. Specify the invocation-frame contract before asynchronous
reentry so the first simple constructor does not lock in a synchronous-only
ABI. Implement the complete shared and process-aware workflows before adding
the optional state, executor, or transport modes.

The cross-cutting choices are how a decoder admits nested source roles across
backings, how result errors return their exact source, and which serialized
async service consumer justifies the new context. Keep operational error enums
distinct while sharing exception data and useful context. Exact suffix or
descriptor spelling should follow the checked consumers, not lead the design.

The fun-specific decisions are the public error vocabulary for closed,
busy and consumed callbacks; the private wrapper loading/purge policy; the
minimal native resource-registration generalization; and whether the first
transport consumer needs weak local recovery, an address, or a recipe.
Exact constructor spelling and wrapper layout remain reversible.

Universal closure serialization, automatic collection of opaque Rust cycles,
preempting arbitrary Rust, transparent cross-node same-pid execution, dynamic
Rust-library hot swapping, C NIF ABI support, new unsafe exceptions, hostile
process sandboxing, and a universal callback/test framework are outside this
plan. They are not prerequisites for useful first-class Rust funs.
