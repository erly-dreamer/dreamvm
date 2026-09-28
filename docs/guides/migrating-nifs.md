# Prepare a Rustler NIF for DREAM

DREAM has a bounded Rustler 0.37.4 compatibility shim and a typed
DREAM-native `#[bif]` surface. The selected C1 runtime retains codec and
resource ownership tests, but generated BEAM-callable native registration
awaits a selected resident binding. An existing Rustler crate cannot yet be
deployed as a linked DREAM NIF on this runtime.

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
choose. Compare the selected runtime with the stock oracle when native
registration becomes available; compiling the source alone is not a
behavioral proof.

See [Rustler or DREAM-native?](rustler-vs-native.md) for the API decision,
[Native functions](native-functions.md) for the selected codec evidence, and
[Known limitations](../reference/known-limitations.md#native-extension-compatibility)
for deployment status.
