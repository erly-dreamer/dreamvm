# Calling BEAM code from native runtime work

DREAM can apply an Erlang module/function pair or closure from native runtime
code and resume with its result. This is an internal runtime mechanism for
features such as custom EPMD modules, Erlang tracer modules, and TLS callbacks.
It is not the application-facing Rust process API.

The callback always runs as an ordinary scheduled BEAM process. Native work
does not call the interpreter directly and must not block a scheduler thread
while it waits.

## Interface

`Scheduler::native_callback_handle()` returns a cloneable
`NativeCallbackHandle`. The handle has two forms for each target type:

| Target | Dispatch now | Dispatch and await |
| --- | --- | --- |
| `Module:Function(Args)` | `request` | `apply` |
| `Fun(Args)` | `request_fun` | `apply_fun` |

Arguments and results use `erly_etf::Term`. ETF is heap-independent and can
cross the scheduler boundary safely. The request methods return
`NativeCallbackReceiver`, a feature-independent wrapper that preserves await,
nonblocking `try_recv`, blocking receive, and explicit close operations. Under
the selected runtime it projects the scheduler's bounded segmented result into
the ETF tree only on the native caller's thread.

Loaded and resolvable outcomes follow Erlang `catch` in both runtimes:

- a normal return produces the returned term;
- an exception produces `{'EXIT', Reason}`.

The default runtime also gives unresolved targets their OTP shape:

- an unresolved MFA produces the usual `undef` reason and stacktrace;
- an unresolved or invalid closure produces an `undef` exit.

Selected loaded and resolvable targets provide the same return and exception
shapes. Selected unresolved MFA and fun parity remains part of the later input
and target-lifecycle cut; those paths currently close the receiver rather than
fabricating a raw-term `undef` result.

`NativeCallbackError` separates argument conversion failure, a stopped
scheduler, cancellation after dispatch, and selected off-scheduler projection
or bounded encoding failure. A direct resource value cannot cross this result
boundary because ETF does not represent it. A MagicRef-backed resource crosses
as its ETF reference identity, with its weak recovery association published
during selected result consumption.

## Dispatch and result routing

The handle and scheduler share a pending map keyed by a scheduler-wide token.
The map keeps the move-only Tokio one-shot sender out of `HostOp`; the default
runtime additionally keeps its `HostOp` carrier `Clone + Eq`.

The request path is:

- For selected MFA requests, compile ETF arguments into rootless semantic
  recipes before queueing. The scheduler builds at most one argument per
  service pass and retains the exact source on refusal. The default runtime
  converts those arguments into inherited `OffHeapTerm` values.
- For selected fun requests, prepare rootless semantic recipes before queueing;
  the scheduler builds the owned fun and arguments after admission. The default
  runtime converts those ETF values directly into DREAM terms.
- Insert the result sender into `NativeApplyPending` before queueing the host
  operation.
- Queue `HostOp::ApplyMfaNative` or `HostOp::ApplyFunNative` with the token.
- At the scheduler boundary, remove the sender from the pending map. Dropping a
  receiver leaves a closed sender in the map until this drain observes and
  retires it; a missing sender instead means another terminal already consumed
  the token.
- Resolve the target and prepare a transient BEAM process. Selected MFA
  requests reserve route-map capacity before child admission, then install the
  exact `ApplyResultRoute::Native` under the private pid after every fallible
  seat preparation and before the resident or pid becomes visible. A rejected
  admission returns the untouched route to the FIFO head.
- Publish the prepared child only after its result route is installed.
- When the process exits, retain its return or caught reason in a bounded ETF
  encoder FIFO and send the completed result to the waiting native task.
- In the selected runtime, the receiver validates and projects the segmented
  body and complete catch shape off-scheduler, publishes deferred weak MagicRef
  recovery associations, retires the exact source, and only then returns the
  ETF value. Explicit contiguous body and catch-tuple reserves are fallible.
  The trusted ETF decoder's internal collections use ordinary Rust allocation;
  an allocation panic there is contained and reported as a projection incident.
  Persistent encoder work-capacity rejection terminalizes the FIFO head with a
  typed result error and advances the suffix; it does not spin or masquerade as
  callback cancellation.

The transient process may yield, receive messages, spawn processes, or run for
many scheduler slots. Its pid, rather than the current slot, owns the result
route.

The default trampoline also serves other result sinks. File-device callbacks
route results into a device mailbox. Off-VM eval uses a channel alias and keeps
exception class and stacktrace separate. Erlang module tracers use follow-up
routes for `enabled/3` and discard the return from `trace/5`. Selected
file-device and native MFA requests instead share the scheduler's private
semantic-source builder and fresh-child admission path.

## Closure calls

An ETF-decoded local fun contains its defining module and captured environment,
but may not yet contain the loaded module's resolved lambda label. The
`ApplyFunNative` drain resolves that wire form through the interpreter's normal
local-fun resolver, then enters the lambda with the explicit arguments followed
by the captured environment.

If the defining module is absent, non-embedded boot modes try normal module
autoload before resolution. Embedded mode preserves its explicit-loading
contract. In the default runtime, a stale, foreign, or non-fun target returns
an `undef` exit rather than leaving the native caller parked. Selected closes
the receiver until its later target-lifecycle cut supplies the same shape.

## Threading and ownership

An async caller waits on its own Tokio task. Sending the completed one-shot is
non-blocking, so the scheduler thread never waits for native work.

Cancellation before selected result consumption publishes no deferred
MagicRef recovery association. Publication is intentionally sequential: if a
later association fails, an earlier weak association may remain published, as
with selected distribution. The exact source is still retired under
containment, and no unique owner is leaked.

TLS certificate verification is the deliberate exception at the native call
site, not at the scheduler. Rustls exposes synchronous verifier traits, so a
multi-thread Tokio worker uses `block_in_place` while the separate scheduler
thread runs the BEAM callback. DREAM rejects dynamic `verify_fun` when that
safe topology is unavailable; it does not silently skip the callback. Dynamic
SNI uses rustls's async `LazyConfigAcceptor` path and awaits normally.

Each scheduler owns its pending map and token counter. Every handle cloned from
that scheduler shares both. The scheduler installs a handle in a slot-scoped
thread-local while it runs BEAM code so BIF crates can capture the correct VM's
handle without depending on `dreamvm-sched`. The slot guard clears the value
afterward, which is required when one OS thread can run slots for different
VMs.

The handle type lives in `dreamvm-node-substrate`. `dreamvm-sched` re-exports
it and owns construction. This placement lets lower runtime consumers such as
`dreamvm-bif-ssl` use the handle without introducing a dependency cycle back
to the scheduler.

## Current consumers

### Custom EPMD modules

`DreamNode::with_native_callback_handle` enables custom `epmd_module`
callbacks. Registration applies `register_node/3`; peer lookup applies
`port_please/2`. The default `erl_epmd` path does not need a handle. Selecting
a custom module without wiring the handle returns
`CustomEpmdModuleUnsupported` with the missing callback named in the error.

### Erlang tracer modules

Trace emission already runs on the scheduler. It uses the shared transient
apply trampoline directly: `enabled/3` decides whether to call `trace/5`, drop
the event, or remove the tracer. The return from `trace/5` is ignored, matching
OTP.

### TLS SNI callbacks

For server-side `{sni_fun, Fun}`, the listener retains the ETF-encoded closure.
During accept, `LazyConfigAcceptor` reads the ClientHello name, `apply_fun`
runs the closure on the VM, and the result selects the per-connection server
configuration. `undefined` retains the listener default and `unrecognized`
rejects the connection. Without a scheduler callback handle, DREAM returns an
option error instead of serving the wrong certificate.

### TLS certificate verification

The client and server verifier wrappers apply `{verify_fun, {Fun, State}}` for
each certificate event and thread the returned state. The three- and four-arity
forms receive the decoded OTP certificate; the four-arity form also receives
the raw DER. DREAM also implements the older arity-one boolean callback form.
The normal rustls chain, hostname, and signature checks still run underneath
the user callback.

Rustls limits the events DREAM can expose. The remaining differences, including
extension events and peer attribution for some failures, are maintained in
the [`dreamvm-bif-ssl` scope document](../../crates/dreamvm-bif-ssl.md).

## Verification

The focused tests use real `.beam` fixtures compiled by the pinned OTP toolchain
and real scheduler execution:

- `native_callback_into_beam` covers MFA and closure values, exceptions,
  captured environments, and default unresolved-target parity. The selected
  result terminal, semantic MFA input, and unresolved close branch have
  recursive source evidence and feature-aligned compilation. Executable
  selected unresolved-target parity still awaits its separate target-lifecycle
  cut.
- `custom_epmd_module_dispatch` covers `register_node/3` and `port_please/2`.
- `erl_tracer_module` covers the tracer callback sequence.
- `sni_fun_dynamic` proves certificate selection through a real TLS handshake.
- `verify_fun_dynamic` covers certificate shapes, state threading, acceptance,
  and rejection.

Run the relevant focused tests while changing a consumer, then run
`just gate`. Changes to result routing or scheduler ownership require the full
`just preflight` suite.
