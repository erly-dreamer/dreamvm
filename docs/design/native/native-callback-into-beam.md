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
cross the scheduler boundary safely. The async methods are conveniences over
the request methods and their Tokio one-shot receivers.

The outcome follows Erlang `catch`:

- a normal return produces the returned term;
- an exception produces `{'EXIT', Reason}`;
- an unresolved MFA produces the usual `undef` reason and stacktrace;
- an unresolved or invalid closure produces an `undef` exit.

`NativeCallbackError` separates argument conversion failure, a stopped
scheduler, and cancellation after dispatch. A result that ETF cannot encode
also closes the result channel and is reported as cancellation. Native
resources therefore cannot cross this particular result boundary.

## Dispatch and result routing

The handle and scheduler share a pending map keyed by a scheduler-wide token.
The map is needed because `HostOp` is `Clone + Eq`, while a Tokio one-shot
sender is neither.

The request path is:

- Convert the ETF arguments into DREAM terms.
- Insert the result sender into `NativeApplyPending` before queueing the host
  operation.
- Queue `HostOp::ApplyMfaNative` or `HostOp::ApplyFunNative` with the token.
- At the scheduler boundary, remove the sender from the pending map. A missing
  sender means the request was cancelled before it was drained.
- Resolve the target and spawn a transient BEAM process.
- Store an `ApplyResultRoute::Native` entry keyed by that process pid.
- When the process exits, convert its return or catch-shaped exception to ETF
  and send it to the waiting native task.

The transient process may yield, receive messages, spawn processes, or run for
many scheduler slots. Its pid, rather than the current slot, owns the result
route.

The same trampoline also serves other result sinks. File-device callbacks
route results into a device mailbox. Off-VM eval uses a channel alias and keeps
exception class and stacktrace separate. Erlang module tracers use follow-up
routes for `enabled/3` and discard the return from `trace/5`.

## Closure calls

An ETF-decoded local fun contains its defining module and captured environment,
but may not yet contain the loaded module's resolved lambda label. The
`ApplyFunNative` drain resolves that wire form through the interpreter's normal
local-fun resolver, then enters the lambda with the explicit arguments followed
by the captured environment.

If the defining module is absent, non-embedded boot modes try normal module
autoload before resolution. Embedded mode preserves its explicit-loading
contract. A stale, foreign, or non-fun target returns an `undef` exit rather
than leaving the native caller parked.

## Threading and ownership

An async caller waits on its own Tokio task. Sending the completed one-shot is
non-blocking, so the scheduler thread never waits for native work.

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
  unresolved targets, and captured environments.
- `custom_epmd_module_dispatch` covers `register_node/3` and `port_please/2`.
- `erl_tracer_module` covers the tracer callback sequence.
- `sni_fun_dynamic` proves certificate selection through a real TLS handshake.
- `verify_fun_dynamic` covers certificate shapes, state threading, acceptance,
  and rejection.

Run the relevant focused tests while changing a consumer, then run
`just gate`. Changes to result routing or scheduler ownership require the full
`just preflight` suite.
