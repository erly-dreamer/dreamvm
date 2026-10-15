# Call Rust from BEAM code

Link a Rust crate into your application and declare `#[bif]` functions to call
it from Erlang or Elixir. A BIF is a runtime-provided BEAM function; the caller
uses an ordinary module, function, and arity. For example:

```rust
use dreamvm_native::bif::{bif, BifArgs, NativeCall, NativeOutcome};

#[bif(module = "native_math", arity = 1)]
fn identity<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_argument(args, 0).expect("declared argument exists")
}
```

Add that crate to `dream.build.toml`:

```toml
[native]
crates = [{ name = "my_native", path = "native/my_native" }]
```

The assembled executable collects its linked registrations. BEAM code can then
call `native_math:identity(Value)` and receives that same value. The Rust call
context lends arguments only for the callback and stages results in the calling
process. Keep synchronous bodies bounded because they run on a scheduler thread.
See [Native functions](native-functions.md) for projection, result construction,
exceptions, costs, and NIF wrapper registration. Process-aware callbacks can
select an owned same-pid MFA or fun application through `ProcessBifContext`,
then finish in a one-shot Rust continuation after the caller is restored.
The scoped lexical call boundary handles synchronous lexical work.

## Choose a function or process

Use a function for a short operation with a direct return value. Use a Rust
process when Rust should own the receive loop and service state, or when its
body needs asynchronous or blocking work.
An OTP behaviour can instead retain its state as BEAM terms and call Rust
functions; see the
[event handler example](native-functions.md#supply-callbacks-to-an-otp-behaviour).
Runtime-installed compiled Rust service factories can be started through
`dreamvm:spawn_native/2,3`; see [Use Erlang and Rust](erlang-with-rust.md).
Rust can call BEAM functions through typed imports or eval; see
[Call BEAM code from Rust](calling-beam-from-rust.md).

## Keep supported Rustler source

When the same native source must also run on standard Erlang/OTP, use the
supported Rustler 0.37.4 shim and mark its native crate entry with
`rustler_shim = true`. Keep the ordinary BEAM wrapper: its direct
`erlang:load_nif/2` call activates linked callbacks for that exact module
version. Linking alone does not activate a NIF. An uninitialized local call
executes the wrapper's original fallback, commonly `error:nif_not_loaded`.
Normal and dirty CPU/I/O callbacks can use supported resources and codecs.
See [Rustler or DREAM-native?](rustler-vs-native.md) and
[Native functions](native-functions.md) for the supported subset and load rules.

Preserve the public module, function, arity, arguments, returns, and exceptions
when moving an existing implementation to Rust. Record a corpus on the pinned
C BEAM and compare the same calls on DREAM. The external linked-Rustler consumer
loads a committed wrapper through the public VM builder and exercises normal
and dirty calls, exceptions, resource identity, and VM isolation. The
[ported-NIF directory](../../examples/ported-nif/) retains a broader stock OTP
oracle. See [Test from BEAM](testing-from-beam.md) for the oracle workflow.
