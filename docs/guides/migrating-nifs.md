# Prepare a Rustler NIF for DREAM

DREAM has a bounded Rustler 0.37.4 compatibility shim and a typed
DREAM-native `#[bif]` surface. Linked Rustler declarations can bind to loaded
BEAM modules through DREAM's selected NIF loading boundary. This guide keeps
the stock OTP oracle separate from application assembly; the ported-NIF
directory is an oracle source, not a DREAM deployment example.

## Keep a stock OTP oracle

Run the unchanged Rustler source and Elixir wrapper on the `mise.toml` pinned
C BEAM. Record calls that cover ordinary terms, errors, dirty work, resource
ownership, and cancellation. The
[ported-NIF directory](../../examples/ported-nif/) retains this stock OTP
source and corpus. It no longer assembles a DREAM port.

## Plan the selected port

Choose the Rustler shim when one source crate must also run on standard
Erlang/OTP. Choose `dreamvm-native` when the code is DREAM-specific and needs
its typed codec, process context, or resource model. Preserve the public
module, function, arity, term shapes, and error behavior whichever path you
choose. Compare the selected runtime with the stock oracle; compiling the source
alone is not a behavioral proof.

See [Rustler or DREAM-native?](rustler-vs-native.md) for the API decision,
[Interactive development and hot reload](dev-workflow-and-hot-reload.md) for
zero-config `dreamvm dev` iteration on `native/*` Rustler crates and
`RustlerPrecompiled` `:force_build` settings,
[Native functions](native-functions.md) for the selected codec evidence, and
[Known limitations](../reference/known-limitations.md#native-extension-compatibility)
for deployment status.

## Use a Rustler module as a tracer

A loaded, registered tracer module must provide registered NIFs
`enabled/3` and `trace/5`. BEAM functions with the same names do not qualify.
Enable it with `{tracer, Module, State}` in the options to `erlang:trace/3`
or a trace session. State may be any term and is returned unchanged in the
custom module's tracer readback. The built-in `erl_tracer` module instead
returns its process or port destination directly.

DREAM invokes tracer NIFs without an associated BEAM caller, as OTP does.
Callbacks can use their State and send messages through the Rustler
environment, but cannot obtain a caller PID or consume a caller's timeslice.
Do not call `Env::pid()` from these callbacks.

Optional callback pairs specialize event families: `enabled_send/3` and
`trace_send/5`, and corresponding `receive`, `call`, `procs`,
`garbage_collection` and `running_procs` families.
An absent optional callback uses the mandatory callback; a declared callback
must be a valid NIF in the same loaded module generation.

`enabled/3` receives the event tag, State, and tracee. `trace/5` receives those
arguments plus the event term and options map. For association status,
`discard` still reports an enabled tracer: replacing that association while
its flags are active raises `badarg` and retains the old tracer. Disable the
flags before replacing it with a different tracer.

The stock ported-NIF oracle includes a shared-source custom tracer that sends
its event to a process stored in State. It checks callback selection, event
arguments, readback, and replacement against pinned OTP.
