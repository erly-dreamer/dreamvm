# Write BEAM-callable Rust functions

Declare `#[bif]` functions in a linked application crate and call them from
Erlang or Elixir with an ordinary module, function, and arity. Start with
[Call Rust from BEAM code](calling-rust-from-beam.md) for the smallest example
and assembly entry. The
[native function reference](../reference/rust-sdk/native-functions.md) covers
lexical `NativeCall` arguments, destination-owned results, costs, exceptions,
and supported Rustler normal/dirty callbacks.

Use a Rust process when Rust should own the receive loop and service state,
or when its body needs asynchronous or blocking work; see
[Process homes](process-homes.md). Synchronous native functions run on a
scheduler thread and must remain bounded. A process-aware declaration can
select an owned BEAM call and finish through a one-shot Rust continuation.
The runtime preserves the caller pid, mailbox, dictionary, and original BEAM
frames while the child runs. Those parked frames keep their executing module
generation live until the call returns or the process exits. Heap borrows stay
inside the lexical callback.

The external linked-Rustler consumer loads a committed wrapper through the
public VM builder and checks exceptions, dirty CPU/I/O resource identity,
reload rejection, and independent VM activation. See
[Rust boundary evidence](../reference/rust-sdk/acceptance.md#rust-boundary-evidence)
for the focused evidence. The source in
[ported-NIF example](../../examples/ported-nif/) also supplies an ordinary
assembly manifest and the stock OTP oracle. See the
[comparison workflow](../reference/rust-sdk/native-functions.md#current-examples-and-evidence)
to build it and run the same probes on both runtimes.

## Supply callbacks to an OTP behaviour

An OTP process can keep its event loop and BEAM state while calling Rust
functions for its behaviour callbacks. The
[native event handler example](../../examples/native-event-handler/) supplies
`gen_event` callbacks with `#[bif]` declarations. After linking that application,
BEAM callers use the ordinary OTP interface:

```erlang
{ok, Manager} = gen_event:start(),
ok = gen_event:add_handler(Manager, native_event_handler, 0),
ok = gen_event:sync_notify(Manager, increment),
{Manager, 1} = gen_event:call(Manager, native_event_handler, inspect),
{Manager, 1} = gen_event:delete_handler(Manager, native_event_handler, normal),
ok = gen_event:stop(Manager).
```

`gen_event` owns the counter as a BEAM term and passes it into each callback.
Rust returns ordinary callback tuples such as `{ok, NewState}`. The callbacks
run in the original event-manager process; the inspection and termination
results above contain its PID. The retained state lives in the BEAM heap;
each Rust callback borrows its arguments only for the call.

The example also raises `error:badarg` from an event callback. OTP removes
that handler, invokes its `terminate/2` callback with the caught failure and
original state, and keeps the manager alive. Synchronous Rust callbacks still
need bounded bodies and lexical heap borrows.

Linked public callbacks are visible to `erlang:function_exported/3`, including
the optional termination hook. Registration does not supply a complete loaded
BEAM module with `module_info/0,1` or `code:ensure_loaded/1` discovery. Check
those requirements when choosing another behaviour or library.

## Call BEAM from a process-aware function

Use `wants_process = true` when a native function needs an owned same-process
call. Return the result of `ProcessBifContext::apply` as the callback outcome;
its continuation receives a caught result after the original caller is restored.
The continuation returns a completion recipe, for example
`dreamvm_native::bif::resume::return_owned(value)` for a successful owned value.
Neither the lexical arguments nor either scoped context can escape into it.
Select one operation per callback and return its outcome immediately.

Use `ProcessBifContext::apply_fun` when Rust already owns the BEAM function
value, for example a policy closure cached in a Rust resource. Pass the owned
fun, owned argument vector and the same kind of one-shot completion. Local
funs use their defining code under ordinary BEAM purge rules and keep captured
values alive; external funs resolve the current export. The selected fun may
call another linked process-aware Rust function before returning. Every parked
caller retains its roots, and the original pid, dictionary and unread mail
remain shared.

A non-fun target or wrong argument count reaches the continuation as the
ordinary caught `badfun` or `badarity` exception. A cached owned fun is distinct
from a borrowed lexical argument; a term view must stay inside its callback.

Target loading and custom error handlers follow ordinary BEAM rules. The
selected call may yield, receive, or collect without blocking a scheduler
thread. Exit, enclosing-call abandonment, and VM shutdown retire the pending
continuation without invoking it. A refused second selection or return marker
also retains each owned source until the lexical callback loan ends; source
retirement cannot reenter the callback or resume the refused call. This owned
operation does not provide a blocking call from a synchronous Rust callback.
