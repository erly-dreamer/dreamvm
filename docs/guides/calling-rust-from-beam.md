# Call Rust from BEAM code

Link a Rust crate into your application and declare `#[bif]` functions to call
it from Erlang or Elixir. A BIF is a runtime-provided BEAM function; the caller
uses an ordinary module, function, and arity. For example:

```rust
use dreamvm::bif::{BifCtx, BifRet, BifVal, bif};

#[bif(module = "native_math", arity = 1)]
fn identity<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}
```

Add that crate to `dream.build.toml`:

```toml
[native]
crates = [{ name = "my_native", path = "native/my_native" }]
```

The assembled executable collects its linked registrations. BEAM code can then
call `native_math:identity(Value)` and receives that same value. The function
runs inside the calling process: its arguments are valid only for the call, and
its result is written onto the caller's heap. Keep the body bounded because it
runs on a scheduler thread. See [Native functions](native-functions.md) for
reading arguments, building results, exceptions, costs, and NIF wrapper
registration.

`#[bif(capability = "...")]` records introspection metadata (for `dreamvm mcp`
and surface catalogs) and does **not** block calls on an ordinary `Vm`; runtime
BIF restriction uses `SandboxSurface` and `BifVisibilityMask` inside
[`ScriptSandbox`](script-sandbox.md) and `SandboxedIsolate`.

## Discoverable companion `.beam` stubs and static spec checks

Pure-Rust `#[bif]` modules can expose synthesized companion `.beam` stubs so
`code:which/1`, `erlang:function_exported/3`, Mix, Gleam, and rebar3 discover
them like ordinary BEAM modules. Declare the module names in `dream.toml`:

```toml
[rust]
companion_modules = ["native_math"]
```

During `dreamvm build` and `dreamvm dev`, DREAM scans linked Rust crates for
matching `#[bif]` exports and writes validated `.beam` stubs without runtime
wrapper boilerplate. You can also verify cross-module `-spec` and `-behaviour`
contracts across compiled BEAM modules and stamp verified bytecode with:

```console
$ dreamvm check --specs --stamp
```

## Choose a function or process

Use a function for a short operation with a direct return value. Use a Rust
process when Rust should own the receive loop and service state, wait for
another process, or do asynchronous or blocking work.
An OTP behaviour can instead retain its state as BEAM terms and call Rust
functions; see the
[event handler example](native-functions.md#supply-callbacks-to-an-otp-behaviour).
A Rust service registered with `dreamvm::register_service!` starts from
BEAM code with `dreamvm:spawn_native(Type, Arguments)` or
`dreamvm:spawn_native(Type, Arguments, Name)`, which returns `{ok, Pid}`; see
[Use Erlang and Rust](erlang-with-rust.md).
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
