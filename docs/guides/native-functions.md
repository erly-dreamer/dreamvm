# Write BEAM-callable Rust functions

Declare `#[bif]` functions in a linked application crate and call them from
Erlang or Elixir with an ordinary module, function, and arity. Start with
[Call Rust from BEAM code](calling-rust-from-beam.md) for the smallest example
and assembly entry. The
[native function reference](../reference/rust-sdk/native-functions.md) covers
the callback signatures, results and exceptions, costs, and supported Rustler
normal and dirty callbacks.

A native function runs inside the calling BEAM process, on its scheduler
thread, and must finish promptly. Its arguments are valid only for the call. Use
a Rust process when Rust should own a receive loop and state, wait for another
process, call back into BEAM code, or do asynchronous or blocking work; see
[Process homes](process-homes.md). Note that `#[bif(capability = "...")]`
records introspection metadata (for `dreamvm mcp` and surface catalogs) and does
**not** block calls on an ordinary `Vm`; runtime BIF restriction uses
`SandboxSurface` and `BifVisibilityMask` inside
[`ScriptSandbox`](script-sandbox.md) and `SandboxedIsolate`.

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
original state, and keeps the manager alive. The Rust callbacks still need
bounded bodies, and they borrow their arguments only for the call.

Linked public callbacks are visible to `erlang:function_exported/3`, including
the optional termination hook. Registration does not supply a complete loaded
BEAM module with `module_info/0,1` or `code:ensure_loaded/1` discovery. Check
those requirements when choosing another behaviour or library.
